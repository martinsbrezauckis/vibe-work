//! Shared locations of the person's Vibe tool rules, for the reader and the ordinary-tool guard.
use std::io;
use std::path::{Path, PathBuf};

use super::resolve;

impl super::Layout {
    /// Include every workspace root that supplies person-set tool rules.
    ///
    /// # Errors
    /// A session root is not an absolute folder.
    pub fn with_rule_roots(mut self, roots: &[PathBuf]) -> io::Result<Self> {
        if roots.iter().any(|root| !root.is_absolute()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "tool-rule workspace root is not absolute",
            ));
        }
        self.rule_roots.extend_from_slice(roots);
        self.rule_roots.sort();
        self.rule_roots.dedup();
        Ok(self)
    }
}

/// Vibe configuration folders searched for this chat's project roots.
#[must_use]
pub fn directories(home: &Path, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = vec![home.to_path_buf()];
    for root in roots {
        let root = super::normalize_separators(root);
        for ancestor in root.ancestors().take(64) {
            dirs.push(ancestor.join(".vibe"));
            if Some(ancestor) == home.parent() {
                break;
            }
        }
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn rule_source_walk_accepts_plain_and_mixed_verbatim_roots() {
        let home = Path::new(r"C:\app\vibe-home");
        for (root, expected) in [
            (r"C:\plain\work", r"C:\plain\work\.vibe"),
            (r"\\?\C:/mixed/work", r"\\?\C:\mixed\work\.vibe"),
            (
                r"\\?\UNC/server/share/project",
                r"\\?\UNC\server\share\project\.vibe",
            ),
        ] {
            let dirs = directories(home, &[PathBuf::from(root)]);
            assert!(
                dirs.contains(&PathBuf::from(expected)),
                "{root}: missing {expected} in {dirs:?}"
            );
        }
    }

    #[test]
    fn mixed_root_with_unreadable_rule_directory_refuses_writes() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("vibe-home");
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(root.join(".vibe"))?;
        // A file at the directory name forces read_dir to fail without changing ACLs.
        std::fs::write(root.join(".vibe/agents"), "not a directory")?;
        let canonical = std::fs::canonicalize(&root)?;
        let canonical_text = canonical.to_string_lossy();
        let tail = canonical_text
            .strip_prefix(r"\\?\")
            .expect("Windows canonical root has a verbatim prefix");
        let mixed = PathBuf::from(format!(r"\\?\{}", tail.replace('\\', "/")));
        let target = root.join("scratch.txt");
        let error = protected(&home, std::slice::from_ref(&mixed), &target, &target)
            .expect_err("an unreadable rule directory must not be treated as absent");
        assert_ne!(
            error.raw_os_error(),
            Some(123),
            "mixed path was not normalized"
        );
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        let layout = super::super::Layout::new(&home, &root)?.with_rule_roots(&[mixed])?;
        let refusal = refusal(&layout, super::super::Access::Write, &target, &target, "")
            .expect("an uncertain rule directory must refuse the ordinary write");
        assert!(refusal.contains("could not check the user's tool-rule files"));
        Ok(())
    }
}

fn resolved_directories(home: &Path, roots: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut dirs = directories(home, roots)
        .into_iter()
        .map(|dir| resolve(&dir))
        .collect::<io::Result<Vec<_>>>()?;
    dirs.sort();
    dirs.dedup();
    Ok(dirs)
}

fn source_pair(named: PathBuf) -> io::Result<(PathBuf, PathBuf)> {
    let real = resolve(&named)?;
    Ok((named, real))
}

// The guard takes the union of profile names from the reader's directories: the active
// policy/agent is known to Core but can change before the next tool call.
fn guard_sources(home: &Path, roots: &[PathBuf]) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut sources = vec![source_pair(home.join("managed_config_cache.json"))?];
    for dir in directories(home, roots) {
        sources.push(source_pair(dir.join("config.toml"))?);
        let agents = dir.join("agents");
        match std::fs::read_dir(&agents) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if profile(&path, &agents) {
                        sources.push(source_pair(path)?);
                        if sources.len() > 512 {
                            return Err(io::Error::other("too many tool-rule source files"));
                        }
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(sources)
}

/// The exact files the core's person-rule reader loads or stamps.
///
/// # Errors
/// A rule directory or file path cannot be resolved safely.
pub fn config_paths(
    home: &Path,
    roots: &[PathBuf],
    mode: &str,
    agent: Option<&str>,
    unknown_policy: &str,
) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for dir in resolved_directories(home, roots)? {
        paths.push(source_pair(dir.join("config.toml"))?.1);
        if mode == unknown_policy {
            for policy in ["accept-edits", "auto-approve"] {
                paths.push(source_pair(dir.join("agents").join(format!("{policy}.toml")))?.1);
            }
        } else {
            paths.push(source_pair(dir.join("agents").join(format!("{mode}.toml")))?.1);
        }
        if let Some(agent) = agent.filter(|agent| *agent != mode) {
            paths.push(source_pair(dir.join("agents").join(format!("{agent}.toml")))?.1);
        }
    }
    paths.sort();
    paths.dedup();
    // Keep the cache last so the reader handles its JSON separately from TOML layers.
    paths.push(source_pair(home.join("managed_config_cache.json"))?.1);
    Ok(paths)
}

// Compare components so separators and component boundaries retain Path semantics.
#[cfg(any(windows, target_os = "macos", test))]
fn case_insensitive_path_eq(a: &Path, b: &Path) -> bool {
    a.components()
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .eq(b
            .components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase()))
}

fn rule_path_eq(a: &Path, b: &Path) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        case_insensitive_path_eq(a, b)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        a == b
    }
}

fn profile(path: &Path, agents: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| rule_path_eq(parent, agents))
        && path
            .extension()
            .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("toml"))
}

#[cfg(unix)]
pub(super) type FileIdentity = (u64, u64);
#[cfg(windows)]
pub(super) type FileIdentity = vw_platform::final_path::FileIdentity;
#[cfg(not(any(unix, windows)))]
pub(super) type FileIdentity = ();

pub(super) fn identity(path: &Path) -> io::Result<Option<(FileIdentity, u64)>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => Ok(Some(((meta.dev(), meta.ino()), meta.nlink()))),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    #[cfg(windows)]
    {
        match vw_platform::final_path::open_metadata(path) {
            Ok(file) if file.metadata()?.is_file() => {
                vw_platform::final_path::identity(&file).map(Some)
            }
            Ok(_) => Ok(None),
            Err(error) if missing_windows_identity(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(None)
    }
}

pub(super) fn same_link(target: FileIdentity, candidate: &Path) -> io::Result<bool> {
    Ok(identity(candidate)?.is_some_and(|(candidate, _)| candidate == target))
}

/// Whether an ordinary non-read tool names a rule source, its containing Vibe configuration folder,
/// or an existing hard link to a source. A missing source name is reserved too.
///
/// # Errors
/// A filesystem error while establishing a rule source's identity; callers refuse the tool.
pub fn protected(home: &Path, roots: &[PathBuf], named: &Path, real: &Path) -> io::Result<bool> {
    let sources = guard_sources(home, roots)?;
    if sources.iter().any(|(source_named, source_real)| {
        rule_path_eq(named, source_named) || rule_path_eq(real, source_real)
    }) {
        return Ok(true);
    }
    let in_vibe = [named, real].iter().any(|path| {
        path.components().any(|part| {
            part.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(".vibe")
        })
    });
    let in_home = real
        .ancestors()
        .any(|ancestor| rule_path_eq(ancestor, home));
    let target_identity = identity(real)?;
    let linked = target_identity
        .as_ref()
        .is_some_and(|(_, links)| *links > 1);
    if !in_vibe && !in_home && !linked {
        return Ok(false);
    }
    let mut all_roots = roots.to_vec();
    all_roots.push(real.parent().unwrap_or(real).to_path_buf());
    let dirs = resolved_directories(home, &all_roots)?;
    for dir in dirs {
        let root = resolve(&dir)?;
        let config = resolve(&dir.join("config.toml"))?;
        let agents = resolve(&dir.join("agents"))?;
        if (!rule_path_eq(&dir, home) && rule_path_eq(real, &root))
            || rule_path_eq(real, &config)
            || (rule_path_eq(real, &agents) || profile(real, &agents))
        {
            return Ok(true);
        }
    }
    if let Some((target, links)) = target_identity
        && links > 1
    {
        for (_, candidate) in &sources {
            if same_link(target, candidate)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The broad protection walk also reserves candidates outside the chat's roots. A positive
/// explanation needs a real file matching a config or cache on those roots, including links.
fn verified_config(home: &Path, roots: &[PathBuf], real: &Path) -> io::Result<bool> {
    let Some((target, _)) = identity(real)? else {
        return Ok(false);
    };
    let dirs = directories(home, roots);
    for (named_path, source_real) in guard_sources(home, roots)? {
        let config = named(named_path.file_name(), "config.toml")
            && named_path
                .parent()
                .is_some_and(|parent| dirs.iter().any(|dir| rule_path_eq(parent, dir)));
        let cache = rule_path_eq(&named_path, &home.join("managed_config_cache.json"));
        if !(config || cache) {
            continue;
        }
        if same_link(target, &source_real)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn tool_rules_reason(joined: &Path, own: &str) -> String {
    format!(
        "Not run: this file sets the user's tool rules ({}); only the user changes those rules. {own}",
        super::shown::shown(joined)
    )
}

fn reserved_settings_reason(joined: &Path, own: &str) -> String {
    format!(
        "Not run: this is a reserved Vibe settings location ({}). {own}",
        super::shown::shown(joined)
    )
}

fn named(path: Option<&std::ffi::OsStr>, wanted: &str) -> bool {
    path.is_some_and(|name| {
        if cfg!(any(windows, target_os = "macos")) {
            name.eq_ignore_ascii_case(wanted)
        } else {
            name == wanted
        }
    })
}

/// Names that could be rule sources. A name alone does not establish that the file supplies this chat's rules.
pub(super) fn names_rule_source(home: &Path, path: &Path) -> bool {
    let folder = path.parent();
    let in_rule_folder = |dir: Option<&Path>| {
        dir.is_some_and(|dir| named(dir.file_name(), ".vibe") || rule_path_eq(dir, home))
    };
    let direct = (named(path.file_name(), "config.toml") && in_rule_folder(folder))
        || (named(path.file_name(), "managed_config_cache.json")
            && folder.is_some_and(|dir| rule_path_eq(dir, home)));
    let profile = folder
        .is_some_and(|dir| named(dir.file_name(), "agents") && in_rule_folder(dir.parent()))
        && path
            .extension()
            .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("toml"));
    direct || profile
}

/// The refusal for an ordinary write that names one of the person's tool-rule files, or `None`.
pub(super) fn refusal(
    layout: &super::Layout,
    access: super::Access,
    joined: &Path,
    real: &Path,
    own: &str,
) -> Option<String> {
    if !matches!(access, super::Access::Write | super::Access::Unknown) {
        return None;
    }
    // A source-like name can be a fixture or an unlisted root. It is still refused, but its name alone
    // cannot establish that it supplies the user's rules.
    let by_name =
        names_rule_source(&layout.vibe_home, joined) || names_rule_source(&layout.vibe_home, real);
    match protected(&layout.vibe_home, &layout.rule_roots, joined, real) {
        Ok(true) => {
            if verified_config(&layout.vibe_home, &layout.rule_roots, real).unwrap_or(false) {
                Some(tool_rules_reason(joined, own))
            } else {
                Some(reserved_settings_reason(joined, own))
            }
        }
        Ok(false) => by_name.then(|| reserved_settings_reason(joined, own)),
        Err(error) => {
            eprintln!("tool-rule source identity {}: {error}", joined.display());
            if by_name {
                return Some(reserved_settings_reason(joined, own));
            }
            if let Some(refusal) = super::skill_write_refusal(
                layout,
                access,
                &super::normalize_prefix(&super::normalize_separators(joined)),
                real,
                joined,
                own,
            ) {
                return Some(refusal);
            }
            if layout.names_vibe_home(joined) || real.starts_with(&layout.vibe_home) {
                return Some(super::shown::own_home_refusal(joined, own));
            }
            Some(format!(
                "Not run: Vibe Work could not check the user's tool-rule files ({}). {own}",
                super::shown::shown(joined)
            ))
        }
    }
}

#[cfg(test)]
mod case_tests {
    use super::*;

    #[test]
    fn rule_source_case_insensitive_comparison() {
        for (a, b) in [
            ("/work/.vibe/config.toml", "/work/.vibe/CONFIG.TOML"),
            ("/work/.vibe/config.toml", "/work/.VIBE/Config.Toml"),
            (
                "/home/vibe/managed_config_cache.json",
                "/HOME/vibe/MANAGED_CONFIG_CACHE.JSON",
            ),
            (
                "/work/.vibe/agents/accept-edits.toml",
                "/work/.VIBE/AGENTS/Accept-Edits.TOML",
            ),
        ] {
            assert!(
                case_insensitive_path_eq(Path::new(a), Path::new(b)),
                "{a} != {b}"
            );
        }
        assert!(!case_insensitive_path_eq(
            Path::new("/work/.vibe/config.toml"),
            Path::new("/work/.vibe/config.toml.bak")
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn distinct_case_alias_is_not_verified_as_the_config_file() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        let root = temp.path().join("project");
        let folder = root.join(".vibe");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&folder)?;
        let config = folder.join("config.toml");
        let alias = folder.join("CONFIG.TOML");
        std::fs::write(&config, "[tools.bash]\npermission='never'\n")?;
        std::fs::write(&alias, "different file")?;
        let config = resolve(&config)?;
        let alias = resolve(&alias)?;
        let (target, _) = identity(&alias)?.expect("alias is a file");
        assert!(!same_link(target, &config)?, "the files must be distinct");
        let roots = [root.clone()];
        assert!(verified_config(&home, &roots, &config)?);
        assert!(!verified_config(&home, &roots, &alias)?);
        let protected = protected(&home, &roots, &alias, &alias)?;
        assert_eq!(protected, rule_path_eq(&alias, &config));
        let layout = super::super::Layout::new(&home, &root)?;
        let permits = |_: &Path, _: bool| Ok(());
        let refusal = layout.check(&alias, &root, super::super::Access::Write, &permits);
        if protected {
            let reason = refusal.expect("the folded guard must still deny");
            assert!(
                reason.contains("this is a reserved Vibe settings location"),
                "{reason}"
            );
            assert!(
                !reason.contains("this file sets the user's tool rules"),
                "{reason}"
            );
        } else {
            let reason = refusal.expect("the separate skill guard still denies this location");
            assert!(reason.contains("this is a skill folder"), "{reason}");
            assert!(
                !reason.contains("this file sets the user's tool rules"),
                "{reason}"
            );
        }
        Ok(())
    }

    fn missing_project_rule_case_aliases(expected: bool) -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(root.join(".vibe"))?;
        let second_root = temp.path().join("second-project");
        std::fs::create_dir_all(second_root.join(".vibe/agents"))?;
        std::fs::write(second_root.join(".vibe/agents/custom.toml"), "")?;
        let roots = [root.clone(), second_root.clone()];
        let layout = super::super::Layout::new(&home, &root)?.with_rule_roots(&roots)?;
        let permits = |_: &Path, _: bool| Ok(());
        for relative in [
            ".vibe/CONFIG.TOML",
            ".vibe/Config.Toml",
            ".VIBE/config.toml",
        ] {
            let named = root.join(relative);
            let real = resolve(&named)?;
            assert_eq!(
                protected(&home, &roots, &named, &real)?,
                expected,
                "{relative}"
            );
            for access in [super::super::Access::Write, super::super::Access::Unknown] {
                let result = layout.check(&named, &root, access, &permits);
                if expected {
                    let reason = result.expect("protected missing alias must be denied");
                    assert!(
                        reason.contains("this is a reserved Vibe settings location"),
                        "{relative}: {reason}"
                    );
                    assert!(
                        !reason.contains("this file sets the user's tool rules"),
                        "{relative}: {reason}"
                    );
                } else if relative.starts_with(".vibe/") {
                    let reason =
                        result.expect("the separate skill guard still denies this location");
                    assert!(
                        reason.contains("this is a skill folder"),
                        "{relative}: {reason}"
                    );
                    assert!(
                        !reason.contains("this file sets the user's tool rules"),
                        "{relative}: {reason}"
                    );
                } else {
                    let reason = result.expect("the app-data guard still denies this location");
                    assert!(
                        reason.contains("Vibe Work's own app data"),
                        "{relative}: {reason}"
                    );
                    assert!(
                        !reason.contains("this file sets the user's tool rules"),
                        "{relative}: {reason}"
                    );
                }
            }
        }
        for named in [
            second_root.join(".VIBE/CONFIG.TOML"),
            second_root.join(".VIBE/AGENTS/CUSTOM.TOML"),
            second_root.join(".VIBE"),
            home.join("MANAGED_CONFIG_CACHE.JSON"),
        ] {
            let real = resolve(&named)?;
            assert_eq!(
                protected(&home, &roots, &named, &real)?,
                expected,
                "{named:?}"
            );
        }
        Ok(())
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn missing_project_rule_case_aliases_refused() -> io::Result<()> {
        missing_project_rule_case_aliases(true)
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn missing_project_rule_case_aliases_remain_distinct() -> io::Result<()> {
        missing_project_rule_case_aliases(false)
    }
}

#[cfg(test)]
#[path = "rule_identity_tests.rs"]
mod identity_tests;

#[cfg(any(windows, test))]
fn missing_windows_identity(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::InvalidFilename
    )
}
