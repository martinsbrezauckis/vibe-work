//! Revert must keep files that were ignored when the review started.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use vw_changes::{Baseline, SessionDir, Target};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    dir: PathBuf,
    repo: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "vw-ignored-start-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = dir.join("repo");
        if let Err(error) = std::fs::create_dir_all(&repo) {
            panic!("create fixture repository: {error}");
        }
        if let Err(error) = vw_changes::prepare_root(&dir.join("data")) {
            panic!("prepare fixture data: {error}");
        }
        let f = Self { dir, repo };
        f.git(&["init", "-q"]);
        f.git(&["config", "user.name", "Example"]);
        f.git(&["config", "user.email", "example@example.test"]);
        f.write(".gitignore", "secret.log\n");
        f.git(&["add", ".gitignore"]);
        f.git(&["commit", "-qm", "Initial"]);
        f
    }
    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("run fixture git: {error}"));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn write(&self, path: &str, text: &str) {
        let path = self.repo.join(path);
        let Some(parent) = path.parent() else {
            panic!("fixture path has no parent")
        };
        if let Err(error) = std::fs::create_dir_all(parent) {
            panic!("create fixture folder: {error}");
        }
        if let Err(error) = std::fs::write(path, text) {
            panic!("write fixture file: {error}");
        }
    }
    fn baseline(&self) -> Baseline {
        let dir = SessionDir::open(&self.dir.join("data"), "chat")
            .unwrap_or_else(|error| panic!("open fixture session: {error}"));
        let repo = vw_changes::discover(&self.repo)
            .unwrap_or_else(|error| panic!("discover fixture repository: {error}"))
            .unwrap_or_else(|| panic!("fixture repository is missing"));
        Baseline::take(repo, dir).unwrap_or_else(|error| panic!("take fixture baseline: {error}"))
    }
    fn exists(&self, path: &str) -> bool {
        Path::new(&self.repo).join(path).exists()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[path = "ignored_start/checkout_tests.rs"]
mod checkout_tests;

#[test]
fn ignored_at_start_removed_rule_revert_one_keeps_file() {
    let f = Fixture::new();
    f.write("secret.log", "person");
    let baseline = f.baseline();
    f.write(".gitignore", "");
    let diff = vw_changes::refresh(&baseline).unwrap();
    let file = diff.file("secret.log").expect("unignored file is visible");
    let result = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(
        result.is_err(),
        "protected file cannot be reverted individually"
    );
    assert!(f.exists("secret.log"));
}

#[test]
fn ignored_at_start_removed_rule_revert_all_keeps_file() {
    let f = Fixture::new();
    f.write("secret.log", "person");
    let baseline = f.baseline();
    f.write(".gitignore", "");
    f.write("agent.txt", "agent");
    let diff = vw_changes::refresh(&baseline).unwrap();
    let result = vw_changes::revert(
        &baseline,
        &Target::All {
            fingerprint: diff.fingerprint,
        },
        &["agent.txt".into()],
    );
    assert!(
        result.is_ok(),
        "only known new files should need confirmation: {result:?}"
    );
    assert!(f.exists("secret.log"));
    assert!(!f.exists("agent.txt"));
}

#[test]
fn self_ignored_files_stay_out_of_review() {
    let f = Fixture::new();
    f.write("cache/.gitignore", "*\n");
    f.write("cache/person.dat", "person");
    let baseline = f.baseline();
    let diff = vw_changes::refresh(&baseline).unwrap();
    assert!(
        diff.file("cache/person.dat").is_none(),
        "still ignored files must not be listed: {:?}",
        diff.files.iter().map(|f| &f.path).collect::<Vec<_>>()
    );
}

#[test]
fn newly_created_and_staged_file_is_kept() {
    let f = Fixture::new();
    let baseline = f.baseline();
    f.write("agent.txt", "new\n");
    f.git(&["add", "agent.txt"]);
    let diff = vw_changes::refresh(&baseline).unwrap();
    let file = diff.file("agent.txt").unwrap();
    let result = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(result.is_err(), "git currently tracks this file");
    assert!(f.exists("agent.txt"));
    f.git(&["ls-files", "--error-unmatch", "agent.txt"]);
}

#[test]
fn newly_created_but_currently_ignored_file_is_kept() {
    let f = Fixture::new();
    let baseline = f.baseline();
    f.write(".gitignore", "secret.log\nagent.log\n");
    f.write("agent.log", "new\n");
    let diff = vw_changes::refresh(&baseline).unwrap();
    let file = diff
        .file("agent.log")
        .expect("newly ignored file is visible");
    let result = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(result.is_err(), "git currently ignores this file");
    assert!(f.exists("agent.log"));
}

#[test]
fn ignored_single_file_moved_to_new_name_is_kept() {
    let f = Fixture::new();
    f.write("secret.log", "person");
    let baseline = f.baseline();
    std::fs::rename(f.repo.join("secret.log"), f.repo.join("moved.txt")).unwrap();
    let diff = vw_changes::refresh(&baseline).unwrap();
    let file = diff.file("moved.txt").unwrap();
    let _ = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(f.exists("moved.txt"));
}

#[test]
fn revert_does_not_remove_an_existing_temporary_name() {
    let f = Fixture::new();
    let baseline = f.baseline();
    let name = format!(".vw-revert-{}.tmp", std::process::id());
    f.write(&name, "person's file");
    f.write(".gitignore", "changed\n");
    let diff = vw_changes::refresh(&baseline).unwrap();
    let file = diff.file(".gitignore").unwrap();
    vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        &[],
    )
    .unwrap();
    assert_eq!(std::fs::read(f.repo.join(name)).unwrap(), b"person's file");
}

#[test]
fn oversized_file_present_at_start_is_not_deleted_after_it_shrinks() {
    let f = Fixture::new();
    std::fs::write(f.repo.join("large.dat"), vec![b'x'; 21 * 1024 * 1024]).unwrap();
    let baseline = f.baseline();
    f.write("large.dat", "changed");
    let diff = vw_changes::refresh(&baseline).unwrap();
    let file = diff.file("large.dat").unwrap();
    let _ = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(f.exists("large.dat"));
}

#[test]
fn older_chat_keeps_new_looking_files_and_says_why() {
    let f = Fixture::new();
    let baseline = f.baseline();
    let _ = std::fs::remove_file(baseline.dir().path().join("ignored-at-start.z"));
    f.write("new.txt", "unknown");
    let diff = vw_changes::refresh(&baseline).unwrap();
    assert!(
        diff.notes
            .iter()
            .any(|n| n.contains("older Vibe Work version")),
        "missing old chat notice: {:?}",
        diff.notes
    );
    let file = diff.file("new.txt").unwrap();
    let _ = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(f.exists("new.txt"));
}

#[test]
fn oversized_ignored_list_keeps_new_files_and_says_why() {
    let f = Fixture::new();
    f.write(".gitignore", "*.log\n");
    let long_dir = (0..3)
        .map(|i| format!("{i:02}{}", "x".repeat(228)))
        .collect::<Vec<_>>()
        .join("/");
    for i in 0..12_500 {
        f.write(&format!("{long_dir}/{i}.log"), "");
    }
    let baseline = f.baseline();
    f.write("new.txt", "unknown");
    let diff = vw_changes::refresh(&baseline).unwrap();
    assert!(
        diff.notes.iter().any(|n| n.contains("Revert keeps")),
        "missing limit notice: {:?}",
        diff.notes
    );
    let file = diff.file("new.txt").unwrap();
    let _ = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(f.exists("new.txt"));
}

#[cfg(unix)]
#[test]
fn unreadable_start_rules_keep_new_files_and_say_why() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.write("secret.log", "person");
    let exclude = f.repo.join(".git/info/exclude");
    std::fs::write(&exclude, "secret.log\n").unwrap();
    std::fs::set_permissions(&exclude, std::fs::Permissions::from_mode(0o0)).unwrap();
    let baseline = f.baseline();
    std::fs::set_permissions(&exclude, std::fs::Permissions::from_mode(0o600)).unwrap();
    f.write("new.txt", "unknown");
    let diff = vw_changes::refresh(&baseline).unwrap();
    assert!(
        diff.notes.iter().any(|n| n.contains("Revert keeps")),
        "missing unreadable rules notice: {:?}",
        diff.notes
    );
    let file = diff.file("new.txt").unwrap();
    let _ = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(f.exists("new.txt"));
}

#[test]
fn changed_saved_rules_keep_new_looking_files_and_say_why() {
    let f = Fixture::new();
    let baseline = f.baseline();
    std::fs::write(baseline.dir().path().join("ignore/.gitignore"), "changed\n").unwrap();
    f.write("new.txt", "unknown");
    let diff = vw_changes::refresh(&baseline).unwrap();
    assert!(
        diff.notes.iter().any(|n| n.contains("Revert keeps")),
        "missing notice: {:?}",
        diff.notes
    );
    let file = diff.file("new.txt").unwrap();
    let _ = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(f.exists("new.txt"));
}

#[test]
fn damaged_saved_rules_stay_fail_closed_after_reopening() {
    let f = Fixture::new();
    let baseline = f.baseline();
    let dir = baseline.dir().clone();
    let repo = baseline.repo().clone();
    drop(baseline);
    std::fs::remove_dir_all(dir.path().join("ignore/.git")).unwrap();
    let vw_changes::Loaded::Ready(baseline) = Baseline::open(repo, dir) else {
        panic!("baseline should remain readable")
    };
    f.write("new.txt", "unknown");
    let diff = vw_changes::refresh(&baseline).unwrap();
    assert!(
        diff.notes.iter().any(|n| n.contains("Revert keeps")),
        "missing notice: {:?}",
        diff.notes
    );
    let file = diff.file("new.txt").unwrap();
    let _ = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(f.exists("new.txt"));
}

#[test]
fn unreadable_saved_rules_keep_new_looking_files() {
    let f = Fixture::new();
    f.write("secret.log", "person");
    let baseline = f.baseline();
    std::fs::remove_dir_all(baseline.dir().path().join("ignore/.git")).unwrap();
    f.write("new.txt", "unknown");
    let diff = vw_changes::refresh(&baseline).unwrap();
    assert!(
        diff.notes.iter().any(|n| n.contains("Revert keeps")),
        "missing notice: {:?}",
        diff.notes
    );
    let file = diff.file("new.txt").unwrap();
    let _ = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        std::slice::from_ref(&file.path),
    );
    assert!(f.exists("new.txt"));
}

/// Revert all after the chat moved files that were here before it: each moved copy must be kept (marked and
/// still on disk), while a file the chat really created is still removed after its confirmation.
fn assert_moved_files_survive_revert_all(f: &Fixture, baseline: &Baseline, moved: &[&str]) {
    f.write("agent.txt", "agent");
    let diff = vw_changes::refresh(baseline).unwrap_or_else(|error| panic!("refresh: {error}"));
    for path in moved {
        let file = diff
            .file(path)
            .unwrap_or_else(|| panic!("{path} should be listed"));
        assert!(file.kept_on_revert, "{path} must be marked as kept");
    }
    let agent = diff
        .file("agent.txt")
        .unwrap_or_else(|| panic!("agent.txt should be listed"));
    assert!(!agent.kept_on_revert);
    let result = vw_changes::revert(
        baseline,
        &Target::All {
            fingerprint: diff.fingerprint,
        },
        &["agent.txt".into()],
    );
    assert!(result.is_ok(), "revert all: {result:?}");
    for path in moved {
        assert!(f.exists(path), "{path} was deleted");
    }
    assert!(!f.exists("agent.txt"));
}

#[test]
fn ignored_folder_moved_to_a_new_name_is_kept_by_revert_all() {
    let f = Fixture::new();
    f.write(".gitignore", "build/\nsecret.log\n");
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "Ignore build"]);
    f.write("build/out/a.o", "object a");
    f.write("build/b.o", "object b");
    let baseline = f.baseline();
    std::fs::rename(f.repo.join("build"), f.repo.join("build_old")).unwrap();
    assert_moved_files_survive_revert_all(&f, &baseline, &["build_old/out/a.o", "build_old/b.o"]);
}

#[test]
fn large_untracked_file_moved_to_a_new_name_is_kept_by_revert_all() {
    let f = Fixture::new();
    std::fs::write(f.repo.join("big.mov"), vec![b'x'; 21 * 1024 * 1024]).unwrap();
    let baseline = f.baseline();
    std::fs::rename(f.repo.join("big.mov"), f.repo.join("clip.mov")).unwrap();
    assert_moved_files_survive_revert_all(&f, &baseline, &["clip.mov"]);
}

#[test]
fn large_ignored_file_moved_to_a_new_name_is_kept_by_revert_all() {
    let f = Fixture::new();
    std::fs::write(f.repo.join("secret.log"), vec![b'x'; 2 * 1024 * 1024]).unwrap();
    let baseline = f.baseline();
    std::fs::rename(f.repo.join("secret.log"), f.repo.join("kept.dat")).unwrap();
    assert_moved_files_survive_revert_all(&f, &baseline, &["kept.dat"]);
}

#[test]
fn ignored_file_past_the_hash_limit_moved_to_a_new_name_is_kept_by_revert_all() {
    let f = Fixture::new();
    f.write(".gitignore", "cache-*.tmp\n");
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "Ignore cache"]);
    for n in 0..1100 {
        f.write(&format!("cache-{n:04}.tmp"), &format!("entry {n}"));
    }
    let baseline = f.baseline();
    std::fs::rename(f.repo.join("cache-1099.tmp"), f.repo.join("keep-1099.dat")).unwrap();
    assert_moved_files_survive_revert_all(&f, &baseline, &["keep-1099.dat"]);
}

fn damage_large(f: &Fixture, how: impl FnOnce(&Path)) -> vw_changes::Loaded {
    let baseline = f.baseline();
    let session = baseline.dir().clone();
    drop(baseline);
    how(&session.path().join("large.json"));
    let repo = vw_changes::discover(&f.repo)
        .unwrap_or_else(|e| panic!("fixture: {e}"))
        .unwrap_or_else(|| panic!("fixture repository is missing"));
    Baseline::open(repo, session)
}

#[test]
fn damaged_large_list_opens_lost() {
    let f = Fixture::new();
    let loaded = damage_large(&f, |path| std::fs::write(path, b"{not json").unwrap());
    assert!(matches!(loaded, vw_changes::Loaded::Lost(_)));
}

#[test]
fn missing_large_list_opens_lost() {
    let f = Fixture::new();
    let loaded = damage_large(&f, |path| std::fs::remove_file(path).unwrap());
    assert!(matches!(loaded, vw_changes::Loaded::Lost(_)));
}

#[test]
fn intact_large_list_still_opens() {
    let f = Fixture::new();
    std::fs::write(f.repo.join("big.mov"), vec![b'x'; 21 * 1024 * 1024]).unwrap();
    let loaded = damage_large(&f, |_| {});
    assert!(matches!(loaded, vw_changes::Loaded::Ready(_)));
}

fn age(f: &Fixture, path: &str) {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(f.repo.join(path))
        .unwrap_or_else(|e| panic!("open {path}: {e}"));
    file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap_or_else(|e| panic!("age {path}: {e}"));
}

#[test]
fn ignored_folder_moved_aside_and_recreated_keeps_the_moved_files() {
    let f = Fixture::new();
    f.write(".gitignore", "node_modules/\nsecret.log\n");
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "Ignore node_modules"]);
    f.write("node_modules/pkg/index.js", "module");
    f.write("node_modules/top.js", "top");
    let baseline = f.baseline();
    std::fs::rename(f.repo.join("node_modules"), f.repo.join("node_modules.old"))
        .unwrap_or_else(|e| panic!("move folder: {e}"));
    std::fs::create_dir(f.repo.join("node_modules")).unwrap_or_else(|e| panic!("mkdir: {e}"));
    f.write("node_modules/fresh.js", "fresh");
    assert_moved_files_survive_revert_all(
        &f,
        &baseline,
        &["node_modules.old/pkg/index.js", "node_modules.old/top.js"],
    );
}

#[test]
fn large_file_moved_aside_and_recreated_keeps_the_moved_file() {
    let f = Fixture::new();
    std::fs::write(f.repo.join("big.mov"), vec![b'x'; 21 * 1024 * 1024]).unwrap();
    let baseline = f.baseline();
    std::fs::rename(f.repo.join("big.mov"), f.repo.join("big.mov.bak"))
        .unwrap_or_else(|e| panic!("move file: {e}"));
    f.write("big.mov", "a new, small file");
    assert_moved_files_survive_revert_all(&f, &baseline, &["big.mov.bak"]);
}

#[test]
fn file_moved_out_of_a_collapsed_ignored_folder_is_kept_by_revert_all() {
    let f = Fixture::new();
    f.write(".gitignore", "dist/\nsecret.log\n");
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "Ignore dist"]);
    f.write("dist/report.txt", "made before the chat");
    age(&f, "dist/report.txt");
    let baseline = f.baseline();
    std::fs::rename(f.repo.join("dist/report.txt"), f.repo.join("report.txt"))
        .unwrap_or_else(|e| panic!("move file: {e}"));
    assert_moved_files_survive_revert_all(&f, &baseline, &["report.txt"]);
}

#[test]
fn file_the_chat_writes_now_is_still_removable_after_it_is_named() {
    let f = Fixture::new();
    f.write("old.txt", "before");
    age(&f, "old.txt");
    let baseline = f.baseline();
    f.write("agent.txt", "agent");
    let diff = vw_changes::refresh(&baseline).unwrap_or_else(|e| panic!("refresh: {e}"));
    let agent = diff
        .file("agent.txt")
        .unwrap_or_else(|| panic!("agent.txt should be listed"));
    assert!(!agent.kept_on_revert);
    let result = vw_changes::revert(
        &baseline,
        &Target::File {
            path: agent.path.clone(),
            blob: agent.blob.clone(),
        },
        std::slice::from_ref(&agent.path),
    );
    assert!(result.is_ok(), "{result:?}");
    assert!(!f.exists("agent.txt"));
}
