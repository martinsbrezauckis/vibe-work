//! Vibe Work recognises its own server under every Python layout it can launch, and still refuses another server.
//!
//! Each layout is built on disk the way the tool that makes it builds it (a uv-managed standalone Python reached
//! through a symlink chain, a venv of copies, a pyenv version folder with its shims, a framework Python as Homebrew and
//! python.org lay it out, Windows launchers). On Unix the server is a real process whose image the operating system
//! reports; on every host the Windows launcher shapes are replayed from real `pyvenv.cfg` files. The checks that
//! matter: the image order the app computes equals the image the OS reports, the server and the chain of launchers
//! above it are ours, and everything below the server or beside it is foreign.
use super::*;
use std::{collections::BTreeMap, time::Duration};
use vw_procmon::{SelfInfo, StartToken};

fn adapter_path() -> PathBuf {
    vw_supervisor::adapter_path(Path::new("/app/vibe-home"))
}

#[cfg(unix)]
mod real_processes {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::{Child, Command, Stdio};

    /// A layout on disk: the entry script, the interpreter as the venv spells it, and the real file the OS runs.
    struct Layout {
        name: &'static str,
        dir: tempfile::TempDir,
        program: PathBuf,
        python: PathBuf,
        image: PathBuf,
        shell: PathBuf,
    }

    /// A stand-in interpreter: a real executable file, so the process image is a real file.
    ///
    /// Linux copies the system shell. macOS cannot: its system shells are arm64e platform binaries, and a
    /// copy outside the system volume is a third-party arm64e image, which macOS 15 and older refuse to run
    /// (macOS 26 and newer allow it). On the GitHub macOS 15 runner the copied shell never ran, so every
    /// process the tests needed below it never existed. macOS therefore compiles a tiny arm64 program with the
    /// system C compiler (the Xcode command line tools every Mac build host has) that does what these tests ask
    /// of a shell, and then proves the file runs here before any test relies on it.
    fn interpreter_at(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        #[cfg(not(target_os = "macos"))]
        {
            std::fs::copy("/bin/sh", path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(target_os = "macos")]
        {
            use std::io::Write;
            let mut compiler = Command::new("/usr/bin/cc")
                .args(["-x", "c", "-", "-o"])
                .arg(path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("the macOS layout tests need /usr/bin/cc (Xcode command line tools)");
            compiler
                .stdin
                .take()
                .unwrap()
                .write_all(STAND_IN_SOURCE.as_bytes())
                .unwrap();
            let built = compiler.wait_with_output().unwrap();
            assert!(
                built.status.success(),
                "could not build the stand-in interpreter: {}",
                String::from_utf8_lossy(&built.stderr)
            );
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Fail loudly, never pass silently, where this macOS will not run the stand-in.
            let ran = Command::new(path)
                .args(["-c", "unused", "/usr/bin/true", "unused"])
                .stdin(Stdio::null())
                .output()
                .unwrap_or_else(|error| panic!("the stand-in interpreter cannot start: {error}"));
            assert!(
                ran.status.success(),
                "the stand-in interpreter did not run on this macOS: {:?}",
                ran.status
            );
        }
    }

    /// What the tests use a shell for, on macOS. `<self> -c <script> <program> <arg>` runs `<program> <arg>` as a
    /// child and waits for it (the launcher shape: `"$0" "$1"; true`). `<self> <script>` is the server: it
    /// starts one `sleep 30` child and waits for it.
    #[cfg(target_os = "macos")]
    const STAND_IN_SOURCE: &str = r#"
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>
int main(int argc, char **argv) {
    pid_t child = fork();
    if (child < 0) return 1;
    if (child == 0) {
        if (argc >= 5 && strcmp(argv[1], "-c") == 0) {
            execl(argv[3], argv[3], argv[4], (char *)0);
        } else {
            execl("/bin/sleep", "sleep", "30", (char *)0);
        }
        _exit(127);
    }
    int status = 0;
    waitpid(child, &status, 0);
    return 0;
}
"#;

    fn entry(bin: &Path) -> PathBuf {
        let program = bin.join("vibe-app-server");
        // Run as `<python> <program>`, a shell reads this as a script: the "server" starts one child and waits
        // (the macOS stand-in does the same without reading it).
        std::fs::write(
            &program,
            format!("#!{}/python\nsleep 30 & wait\n", bin.display()),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(bin.parent().unwrap().join("pyvenv.cfg"), "home = /unused\n").unwrap();
        program
    }

    fn finish(name: &'static str, root: tempfile::TempDir, bin: &Path, image: PathBuf) -> Layout {
        let program = entry(bin);
        let shell = root.path().join("tools/sh");
        interpreter_at(&shell);
        Layout {
            name,
            python: bin.join("python"),
            program,
            image: std::fs::canonicalize(image).unwrap(),
            shell,
            dir: root,
        }
    }

    /// `uv venv` over a uv-managed standalone Python: the venv's `python` links to `python3.14`, which links to the
    /// real `python3.14.8` in uv's install folder.
    fn uv() -> Layout {
        let root = tempfile::tempdir().unwrap();
        let managed = root
            .path()
            .join("data/python/cpython-3.14.8-linux-x86_64-gnu/bin");
        interpreter_at(&managed.join("python3.14.8"));
        symlink("python3.14.8", managed.join("python3.14")).unwrap();
        let bin = root.path().join("data/venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        symlink(managed.join("python3.14"), bin.join("python")).unwrap();
        symlink("python", bin.join("python3")).unwrap();
        let image = managed.join("python3.14.8");
        finish("uv", root, &bin, image)
    }

    /// `python -m venv --copies`: the venv's `python` is a real file of its own.
    fn copies() -> Layout {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("venv/bin");
        interpreter_at(&bin.join("python"));
        let image = bin.join("python");
        finish("venv --copies", root, &bin, image)
    }

    /// pyenv: the venv links to the real `versions/<v>/bin/python3.14`; the shim folder holds the shell shims on PATH.
    fn pyenv() -> Layout {
        let root = tempfile::tempdir().unwrap();
        let versions = root.path().join(".pyenv/versions/3.14.8/bin");
        interpreter_at(&versions.join("python3.14"));
        let shims = root.path().join(".pyenv/shims");
        std::fs::create_dir_all(&shims).unwrap();
        for shim in ["python", "python3", "vibe-app-server"] {
            std::fs::write(
                shims.join(shim),
                "#!/usr/bin/env bash\nexec pyenv exec \"${0##*/}\" \"$@\"\n",
            )
            .unwrap();
        }
        let bin = root.path().join("app/venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        symlink(versions.join("python3.14"), bin.join("python")).unwrap();
        let image = versions.join("python3.14");
        finish("pyenv", root, &bin, image)
    }

    /// A path with spaces, reached through a symlinked folder, with the entry script linked into a `bin` folder
    /// on PATH (`uv tool install` and `pipx` publish a link, never the script itself).
    fn spaced_and_linked() -> Layout {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("My Tools/uv tools/mistral vibe");
        let managed = root.path().join("My Tools/python 3.14/bin");
        interpreter_at(&managed.join("python3.14"));
        std::fs::create_dir_all(real.join("bin")).unwrap();
        symlink(managed.join("python3.14"), real.join("bin/python")).unwrap();
        let linked = root.path().join("link");
        symlink(root.path().join("My Tools"), &linked).unwrap();
        let bin = real.join("bin");
        let image = managed.join("python3.14");
        let mut layout = finish("spaces and symlinks", root, &bin, image);
        let published = layout.dir.path().join("local/bin");
        std::fs::create_dir_all(&published).unwrap();
        symlink(&layout.program, published.join("vibe-app-server")).unwrap();
        // The supervisor is given the link the person's PATH names, spelled through the symlinked folder.
        layout.program = linked.join("uv tools/mistral vibe/bin/vibe-app-server");
        layout.python = linked.join("uv tools/mistral vibe/bin/python");
        layout
    }

    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            // The process group started below dies with its leader: one kill by the recorded pid.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn start(interpreter: &Path, args: &[&std::ffi::OsStr]) -> Running {
        let mut command = Command::new(interpreter);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Running(
            command
                .spawn()
                .unwrap_or_else(|error| panic!("start {}: {error}", interpreter.display())),
        )
    }

    /// The first process below `parent` once the OS lists it.
    fn child_of(parent: u32) -> u32 {
        for _ in 0..200 {
            if let Ok(snapshot) = vw_procmon::snapshot()
                && let Some(child) = snapshot
                    .processes
                    .values()
                    .find(|process| process.alive && process.ppid == Some(parent))
            {
                return child.pid;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("no child of {parent} appeared");
    }

    fn exe_of(pid: u32) -> PathBuf {
        vw_procmon::snapshot()
            .unwrap()
            .alive(pid)
            .and_then(|process| process.exe.clone())
            .unwrap_or_else(|| panic!("the OS reports no image for {pid}"))
    }

    fn arg(path: &Path) -> &std::ffi::OsStr {
        path.as_os_str()
    }

    fn layouts() -> Vec<Layout> {
        vec![uv(), copies(), pyenv(), spaced_and_linked()]
    }

    #[test]
    fn the_image_the_app_expects_is_the_image_the_os_reports_in_every_layout() {
        for layout in layouts() {
            // The supervisor hands the server its canonical program path.
            let program = std::fs::canonicalize(&layout.program).unwrap();
            let server = start(&layout.python, &[arg(&program)]);
            let pid = server.0.id();
            let child = child_of(pid);
            let reported = exe_of(pid);
            assert_eq!(
                std::fs::canonicalize(&reported).unwrap(),
                layout.image,
                "{}",
                layout.name
            );
            // Both ways the app can name the image (with and without the launcher guard) give the one the OS runs.
            for guarded in [true, false] {
                let images = launcher_images_for_guard(&layout.program, guarded);
                assert_eq!(images.len(), 1, "{}: {images:?}", layout.name);
                assert!(
                    same_file(&reported, &images[0]),
                    "{}: the OS runs {reported:?}, the app expects {images:?} (guarded {guarded})",
                    layout.name
                );
            }
            for guarded in [true, false] {
                assert!(
                    is_server(pid, pid, &program, &[], &adapter_path(), guarded),
                    "{}: the server itself (guarded {guarded})",
                    layout.name
                );
                assert!(
                    !is_server(child, pid, &program, &[], &adapter_path(), guarded),
                    "{}: a process the server started is not the server (guarded {guarded})",
                    layout.name
                );
            }
            drop(server);
        }
    }

    #[test]
    fn another_server_with_the_same_python_stays_foreign() {
        for layout in layouts() {
            let program = std::fs::canonicalize(&layout.program).unwrap();
            let ours = start(&layout.python, &[arg(&program)]);
            // Another app's server: same interpreter image, its own script, started beside ours.
            let other_script = program.with_file_name("another-app-server");
            std::fs::copy(&program, &other_script).unwrap();
            let theirs = start(&layout.python, &[arg(&other_script)]);
            assert!(
                !is_server(
                    theirs.0.id(),
                    ours.0.id(),
                    &program,
                    &[],
                    &adapter_path(),
                    true
                ),
                "{}",
                layout.name
            );
            assert!(
                is_server(
                    ours.0.id(),
                    ours.0.id(),
                    &program,
                    &[],
                    &adapter_path(),
                    true
                ),
                "{}",
                layout.name
            );
        }
    }

    #[test]
    fn a_launcher_above_the_server_is_ours_and_what_the_server_starts_is_not() {
        for layout in layouts() {
            let tap = layout.shell.clone();
            let script = "\"$0\" \"$1\"; true";
            let program = std::fs::canonicalize(&layout.program).unwrap();
            let launcher = start(
                &tap,
                &[
                    "-c".as_ref(),
                    script.as_ref(),
                    arg(&layout.python),
                    arg(&program),
                ],
            );
            let tap_pid = launcher.0.id();
            let server = child_of(tap_pid);
            let below = child_of(server);
            let launchers = [tap.clone()];
            let ours = |pid| is_server(pid, tap_pid, &program, &launchers, &adapter_path(), true);
            assert!(
                ours(server),
                "{}: the server below its launcher",
                layout.name
            );
            assert!(!ours(below), "{}: its child", layout.name);
            assert!(
                !is_server(server, tap_pid, &program, &[], &adapter_path(), true),
                "{}: without that launcher the chain is not ours",
                layout.name
            );
        }
    }

    #[test]
    fn a_python_that_is_not_the_one_running_is_refused_below_a_launcher() {
        let layout = uv();
        // The venv now names another interpreter than the one the process runs: its image no longer matches.
        let other = layout.python.parent().unwrap().join("other-python");
        interpreter_at(&other);
        std::fs::remove_file(&layout.python).unwrap();
        symlink(&other, &layout.python).unwrap();
        let tap = layout.shell.clone();
        // The process still runs the shell copy the venv linked before.
        let script = "\"$0\" \"$1\"; true";
        let program = std::fs::canonicalize(&layout.program).unwrap();
        let launcher = start(
            &tap,
            &[
                "-c".as_ref(),
                script.as_ref(),
                arg(&layout.shell),
                arg(&program),
            ],
        );
        let tap_pid = launcher.0.id();
        let server = child_of(tap_pid);
        assert!(!is_server(
            server,
            tap_pid,
            &program,
            &[tap],
            &adapter_path(),
            true
        ));
    }

    /// Homebrew and python.org lay a framework Python out as links into `Frameworks/Python.framework/Versions/<v>`.
    /// The venv links to the stub in `bin`, which on macOS runs `Resources/Python.app`: that app is the image the OS
    /// reports, so the expected image must follow the link chain to it (and stay the stub on other hosts).
    ///
    /// Measured on macOS 27.2.1 arm64 (2026-12-07): a venv of
    /// Homebrew's Python 3.15 framework build runs as `.../Versions/3.15/Resources/Python.app/Contents/MacOS/Python`;
    /// a venv of uv's managed standalone Python and the managed venv Vibe Work installed run as the real
    /// `.../cpython-3.14.8-macos-aarch64-none/bin/python3.14` (the venv link resolved).
    #[test]
    fn a_framework_python_reached_through_homebrew_style_links_has_the_image_the_os_reports() {
        let root = tempfile::tempdir().unwrap();
        let version = root
            .path()
            .join("Cellar/python@3.14/3.14.8/Frameworks/Python.framework/Versions/3.14");
        let stub = version.join("bin/python3.14");
        let app = version.join("Resources/Python.app/Contents/MacOS/Python");
        interpreter_at(&stub);
        interpreter_at(&app);
        let opt = root.path().join("opt/python@3.14/bin");
        std::fs::create_dir_all(&opt).unwrap();
        symlink(&stub, opt.join("python3.14")).unwrap();
        let bin = root.path().join("app/venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        symlink(opt.join("python3.14"), bin.join("python")).unwrap();
        let program = entry(&bin);
        let expected = if cfg!(target_os = "macos") {
            std::fs::canonicalize(&app).unwrap()
        } else {
            std::fs::canonicalize(&stub).unwrap()
        };
        assert_eq!(launcher_images_for_guard(&program, true), [expected]);
    }
}

/// Windows: the venv's `Scripts\python.exe` is a launcher that starts the base Python as a child with the same command
/// line, and the base Python's pid is what Vibe reports as a child session's lease holder. The launcher shapes below
/// are replayed from real `pyvenv.cfg` files on disk (the app reads the base interpreter from `home`).
///
/// Measured on a real Windows 11 host (2026-12-07): for a
/// `py -3.13 -m venv`, a python.org `-m venv`, a `CPython` venv over uv's managed 3.14.8, a fresh `uv venv` and the
/// managed venv Vibe Work 0.1.x itself installed, `Scripts\python.exe` starts exactly one Python child whose image is
/// `home\python.exe`; `py.exe -3.13` starts one child `python.exe`.
mod windows_shapes {
    use super::*;

    struct Shape {
        name: &'static str,
        /// The `home` value tools write, relative to the temp folder.
        home: &'static str,
    }

    const SHAPES: [Shape; 4] = [
        // CPython's own `python -m venv` over a python.org install.
        Shape {
            name: "venv over python.org",
            home: "Programs/Python/Python314",
        },
        // uv's venv over its managed standalone Python.
        Shape {
            name: "uv managed",
            home: "uv/python/cpython-3.14.8-windows-x86_64-none",
        },
        // The Python install manager (`py install`) folder.
        Shape {
            name: "install manager",
            home: "Python/pythoncore-3.14-64",
        },
        // A folder with spaces, as a profile name with spaces gives.
        Shape {
            name: "spaces in the path",
            home: "Documents And Settings/My Python/3.14",
        },
    ];

    fn row(pid: u32, parent: u32, exe: &Path, cmdline: Vec<String>) -> (u32, ProcessInfo) {
        (
            pid,
            ProcessInfo {
                pid,
                ppid: Some(parent),
                pgid: None,
                sid: None,
                start: Some(StartToken(u64::from(pid))),
                same_user: Some(true),
                name: String::new(),
                exe: Some(exe.to_owned()),
                cmdline,
                cwd: None,
                alive: true,
            },
        )
    }

    fn adapter_cmdline(python: &Path, program: &Path) -> Vec<String> {
        vec![
            python.display().to_string(),
            "-I".into(),
            "-u".into(),
            "-c".into(),
            vw_supervisor::ADAPTER_BOOTSTRAP.into(),
            adapter_path().display().to_string(),
            vw_supervisor::adapter_digest().into(),
            program.display().to_string(),
            "--multiplex".into(),
        ]
    }

    #[test]
    fn the_environment_python_and_the_base_python_it_starts_are_ours_in_every_windows_shape() {
        for shape in SHAPES {
            let root = tempfile::tempdir().unwrap();
            let base = root.path().join(shape.home);
            std::fs::create_dir_all(&base).unwrap();
            std::fs::write(base.join("python.exe"), b"MZ").unwrap();
            let scripts = root.path().join("app/venv/Scripts");
            std::fs::create_dir_all(&scripts).unwrap();
            let python = scripts.join("python.exe");
            std::fs::write(&python, b"MZ").unwrap();
            std::fs::write(
                scripts.parent().unwrap().join("pyvenv.cfg"),
                format!(
                    "home = {}\nimplementation = CPython\nversion_info = 3.14.8\n",
                    base.display()
                ),
            )
            .unwrap();
            let program = scripts.join("vibe-app-server.exe");
            std::fs::write(&program, b"MZ").unwrap();
            let python = std::fs::canonicalize(python).unwrap();
            let program = std::fs::canonicalize(program).unwrap();
            let base_python = std::fs::canonicalize(base.join("python.exe")).unwrap();
            assert_eq!(
                super::super::base_python(&python),
                Some(base_python.clone())
            );
            let images = image_order(
                &program,
                Some(python.clone()),
                Some(python.clone()),
                super::super::base_python(&python),
            );
            assert_eq!(
                images,
                [python.clone(), base_python.clone()],
                "{}",
                shape.name
            );
            let snapshot = Snapshot {
                listeners: vec![],
                me: SelfInfo { pid: 1, pgid: None },
                took: Duration::ZERO,
                processes: BTreeMap::from([
                    row(10, 1, &python, adapter_cmdline(&python, &program)),
                    row(20, 10, &base_python, adapter_cmdline(&python, &program)),
                    row(30, 20, &base_python, adapter_cmdline(&python, &program)),
                    // Another app's server on the same base Python, beside ours.
                    row(
                        40,
                        1,
                        &base_python,
                        adapter_cmdline(&python, Path::new("/other/vibe-app-server.exe")),
                    ),
                ]),
            };
            let owned = |snapshot: &Snapshot, pid, leader| {
                ancestors(snapshot, pid, leader).is_some_and(|chain| {
                    owns(
                        snapshot,
                        chain,
                        leader,
                        &program,
                        &[],
                        &images,
                        &adapter_path(),
                    )
                })
            };
            assert!(
                owned(&snapshot, 10, 10),
                "{}: the spawned launcher",
                shape.name
            );
            assert!(
                owned(&snapshot, 20, 10),
                "{}: the base Python it starts",
                shape.name
            );
            assert!(
                !owned(&snapshot, 30, 10),
                "{}: a Python below ours",
                shape.name
            );
            assert!(
                !owned(&snapshot, 40, 10),
                "{}: another app's server",
                shape.name
            );
        }
    }

    /// The Windows `py.exe` launcher in front of a server: `py.exe` starts the environment's `python.exe`, which
    /// starts the base Python (three processes, the first one the supervisor's spawned process).
    #[test]
    fn the_py_launcher_in_front_of_the_environment_python_is_ours_only_as_a_configured_launcher() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("Programs/Python/Python314");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("python.exe"), b"MZ").unwrap();
        let scripts = root.path().join("app/venv/Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("python.exe"), b"MZ").unwrap();
        std::fs::write(
            scripts.parent().unwrap().join("pyvenv.cfg"),
            format!("home = {}\n", base.display()),
        )
        .unwrap();
        let py = root.path().join("Windows/py.exe");
        std::fs::create_dir_all(py.parent().unwrap()).unwrap();
        std::fs::write(&py, b"MZ").unwrap();
        let program = scripts.join("vibe-app-server.exe");
        std::fs::write(&program, b"MZ").unwrap();
        let python = std::fs::canonicalize(scripts.join("python.exe")).unwrap();
        let program = std::fs::canonicalize(program).unwrap();
        let py = std::fs::canonicalize(py).unwrap();
        let base_python = std::fs::canonicalize(base.join("python.exe")).unwrap();
        let images = image_order(
            &program,
            Some(python.clone()),
            Some(python.clone()),
            super::super::base_python(&python),
        );
        let snapshot = Snapshot {
            listeners: vec![],
            me: SelfInfo { pid: 1, pgid: None },
            took: Duration::ZERO,
            processes: BTreeMap::from([
                row(10, 1, &py, vec!["py.exe".into(), "-3.14".into()]),
                row(20, 10, &python, adapter_cmdline(&python, &program)),
                row(30, 20, &base_python, adapter_cmdline(&python, &program)),
            ]),
        };
        let launchers: Vec<PathBuf> = vec![py];
        let owned = |launchers: &[PathBuf], pid| {
            ancestors(&snapshot, pid, 10).is_some_and(|chain| {
                owns(
                    &snapshot,
                    chain,
                    10,
                    &program,
                    launchers,
                    &images,
                    &adapter_path(),
                )
            })
        };
        assert!(owned(&launchers, 20), "the environment Python under py.exe");
        assert!(owned(&launchers, 30), "the base Python under it");
        assert!(
            !owned(&[], 20),
            "py.exe is not ours unless it is the configured launcher"
        );
    }

    /// A fresh `uv venv` names the base Python through uv's minor-version link (`cpython-3.14-...` is a link to
    /// `cpython-3.14.8-...`), and the OS lists the child's image through the spelling it was started with. Both
    /// spellings are one file (measured on Windows 11, uv 0.13.1, 2026-12-07: `home` and the child's image both
    /// read `...\cpython-3.14-windows-x86_64-none\python.exe`).
    #[cfg(unix)]
    #[test]
    fn a_base_python_named_through_a_minor_version_link_is_the_same_image() {
        let root = tempfile::tempdir().unwrap();
        let versions = root.path().join("uv/python");
        let real = versions.join("cpython-3.14.8-windows-x86_64-none");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("python.exe"), b"MZ").unwrap();
        let link = versions.join("cpython-3.14-windows-x86_64-none");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let scripts = root.path().join("app/venv/Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("python.exe"), b"MZ").unwrap();
        std::fs::write(
            scripts.parent().unwrap().join("pyvenv.cfg"),
            format!("home = {}\nuv = 0.13.1\n", link.display()),
        )
        .unwrap();
        let program = scripts.join("vibe-app-server.exe");
        std::fs::write(&program, b"MZ").unwrap();
        let python = std::fs::canonicalize(scripts.join("python.exe")).unwrap();
        let program = std::fs::canonicalize(program).unwrap();
        let base_python = super::super::base_python(&python).unwrap();
        assert_eq!(
            base_python,
            std::fs::canonicalize(real.join("python.exe")).unwrap()
        );
        let images = image_order(
            &program,
            Some(python.clone()),
            Some(python.clone()),
            Some(base_python),
        );
        let snapshot = Snapshot {
            listeners: vec![],
            me: SelfInfo { pid: 1, pgid: None },
            took: Duration::ZERO,
            processes: BTreeMap::from([
                row(10, 1, &python, adapter_cmdline(&python, &program)),
                // The child's image as spelled through the link.
                row(
                    20,
                    10,
                    &link.join("python.exe"),
                    adapter_cmdline(&link.join("python.exe"), &program),
                ),
            ]),
        };
        let chain = ancestors(&snapshot, 20, 10).unwrap();
        assert!(owns(
            &snapshot,
            chain,
            10,
            &program,
            &[],
            &images,
            &adapter_path()
        ));
    }

    /// A venv whose `home` does not exist (a moved or removed base Python) cannot name the base image: only the
    /// environment's own Python is ours, and the base Python's pid stays foreign instead of guessed.
    #[test]
    fn a_missing_base_python_leaves_only_the_environment_python_ours() {
        let root = tempfile::tempdir().unwrap();
        let scripts = root.path().join("app/venv/Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("python.exe"), b"MZ").unwrap();
        std::fs::write(
            scripts.parent().unwrap().join("pyvenv.cfg"),
            "home = /does/not/exist\n",
        )
        .unwrap();
        let python = std::fs::canonicalize(scripts.join("python.exe")).unwrap();
        assert_eq!(super::super::base_python(&python), None);
        let program = scripts.join("vibe-app-server.exe");
        assert_eq!(
            image_order(&program, Some(python.clone()), Some(python.clone()), None),
            [python]
        );
    }
}
