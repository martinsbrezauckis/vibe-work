//! Native cross-platform, Windows, and macOS tests for linked project main folders.
//!
//! Depends on: `offline_core`, `projects`, `project_instructions`, `vw_projects`, `vw_platform`.
//! Called by: `projects::linked_folder_tests` (`cargo test -p vw-core-api --lib linked_main_folder_`).

use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use vw_projects::{ProjectStore, now_ms};
use vw_session::LoadKind;

use crate::Core;
use crate::command::{Command, CommandResult, Origin};
use crate::error::{CoreError, ErrorCode};
use crate::offline_core;
use crate::project_instructions_view::{ProjectInstructionsRequest, ProjectInstructionsResult};
use crate::projects_view::{ProjectsRequest, ProjectsResult};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn checked<T, E: Display>(result: Result<T, E>, label: &str) -> T {
    result.unwrap_or_else(|error| panic!("{label}: {error}"))
}

fn checked_dbg<T, E: std::fmt::Debug>(result: Result<T, E>, label: &str) -> T {
    result.unwrap_or_else(|error| panic!("{label}: {error:?}"))
}

fn path_str(path: &Path) -> &str {
    path.to_str()
        .unwrap_or_else(|| panic!("non-UTF-8 path {}", path.display()))
}

fn create_dirs(dirs: &[&Path]) {
    for dir in dirs {
        checked(std::fs::create_dir_all(dir), "create fixture folder");
    }
}

fn temp_case_root(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("vw-linked-{tag}-{}-{n}", std::process::id()));
    checked(std::fs::create_dir_all(&root), "create test root");
    checked(vw_platform::canonical_plain(&root), "canonical test root")
}

struct DirCleanup {
    links: Vec<PathBuf>,
    root: PathBuf,
}

impl DirCleanup {
    fn new(root: PathBuf) -> Self {
        Self {
            links: Vec::new(),
            root,
        }
    }

    fn track_link(&mut self, link: PathBuf) {
        self.links.push(link);
    }
}

impl Drop for DirCleanup {
    fn drop(&mut self) {
        for link in self.links.iter().rev() {
            let _ = remove_link_entry(link);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn remove_link_entry(link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::remove_file(link)
    }
    #[cfg(windows)]
    {
        std::fs::remove_dir(link)
    }
}

fn create_portable_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    checked(std::os::unix::fs::symlink(target, link), "create symlink");
    #[cfg(windows)]
    create_windows_junction(target, link);
}

#[cfg(windows)]
fn create_windows_junction(target: &Path, link: &Path) {
    let strip_verbatim = |path: &Path| {
        let text = path.to_string_lossy().replace('/', "\\");
        text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
    };
    let output = checked(
        std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(strip_verbatim(link))
            .arg(strip_verbatim(target))
            .output(),
        "run mklink /J",
    );
    assert!(
        output.status.success(),
        "mklink /J failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn seed_projects(projects_dir: &Path, entries: &[(&str, &Path)]) -> Vec<(String, String)> {
    let store = ProjectStore::open(Some(projects_dir.to_path_buf()));
    checked_dbg(
        store.update(|state| {
            let mut created = Vec::with_capacity(entries.len());
            for (name, folder) in entries {
                let project = state.create(name, folder.to_str(), now_ms())?;
                created.push(((*name).to_owned(), project.id));
            }
            Ok(created)
        }),
        "seed project store",
    )
    .0
}

async fn start_with_projects_dir(name: &str, projects_dir: PathBuf) -> Core {
    offline_core::start_with(name, move |config, _dir| {
        config.projects_dir = Some(projects_dir);
    })
    .await
}

fn pick(core: &Core, path: &Path) {
    checked_dbg(core.register_picked_folder(path), "pick folder");
}

async fn create_project(
    core: &Core,
    origin: Origin,
    name: &str,
    folder: &str,
) -> Result<String, CoreError> {
    let request = ProjectsRequest::Create {
        name: name.to_owned(),
        main_folder: Some(folder.to_owned()),
    };
    match core.execute(origin, Command::Projects { request }).await? {
        CommandResult::Projects {
            result: ProjectsResult::Created { project },
        } => Ok(project.id),
        other => panic!("unexpected create project result: {other:?}"),
    }
}

async fn create_ok(core: &Core, origin: Origin, name: &str, folder: &str) -> String {
    checked_dbg(
        create_project(core, origin, name, folder).await,
        "create project",
    )
}

async fn assert_create_denied(core: &Core, origin: Origin, name: &str, folder: &str) {
    let Err(error) = create_project(core, origin, name, folder).await else {
        panic!("expected create refusal for {name} ({folder}) via {origin:?}");
    };
    assert_eq!(error.code, ErrorCode::Denied);
}

async fn set_project_folder(
    core: &Core,
    origin: Origin,
    project_id: &str,
    folder: &str,
) -> Result<(), CoreError> {
    let request = ProjectsRequest::SetFolder {
        project_id: project_id.to_owned(),
        folder: Some(folder.to_owned()),
    };
    match core.execute(origin, Command::Projects { request }).await? {
        CommandResult::Projects {
            result: ProjectsResult::Done {},
        } => Ok(()),
        other => panic!("unexpected setFolder result: {other:?}"),
    }
}

async fn list_instruction_folder(core: &Core, project_id: &str) -> Result<String, CoreError> {
    let request = ProjectInstructionsRequest::List {
        project_id: project_id.to_owned(),
    };
    match core
        .execute(Origin::Ui, Command::ProjectInstructions { request })
        .await?
    {
        CommandResult::ProjectInstructions {
            result: ProjectInstructionsResult::List { folder, .. },
        } => Ok(folder),
        other => panic!("unexpected projectInstructions list result: {other:?}"),
    }
}

fn saved_main_folder(projects_dir: &Path, project_id: &str) -> Option<String> {
    let store = ProjectStore::open(Some(projects_dir.to_path_buf()));
    store.read(|state| {
        state
            .project(project_id)
            .and_then(|project| project.main_folder.clone())
    })
}

async fn assert_saved_and_opened(
    core: &Core,
    projects_dir: &Path,
    project_id: &str,
    expected: &Path,
) {
    let expected_str = path_str(expected);
    assert_eq!(
        saved_main_folder(projects_dir, project_id).as_deref(),
        Some(expected_str),
        "saved main_folder mismatch for project {project_id}"
    );
    let listed = checked_dbg(
        list_instruction_folder(core, project_id).await,
        "open instruction folder",
    );
    assert_eq!(listed, expected_str);
}

async fn assert_folder_unavailable(core: &Core, project_id: &str) {
    let Err(error) = list_instruction_folder(core, project_id).await else {
        panic!("expected folderUnavailable for {project_id}");
    };
    assert_eq!(error.server_code.as_deref(), Some("folderUnavailable"));
}

async fn load_session_and_retry(core: &Core, id: &str, cwd: &Path) {
    let _ = checked_dbg(
        core.shared.store.load(
            json!({
                "session": {
                    "id": id,
                    "cwd": cwd,
                    "workspaceRoots": [],
                    "status": { "type": "idle" }
                },
                "entries": [],
                "turns": []
            }),
            LoadKind::New,
        ),
        "load session for retry",
    );
    crate::projects::retry_linked_folders(&core.shared).await;
}

#[tokio::test]
async fn linked_main_folder_native_create_migrate_and_escape_refusal() {
    let root = temp_case_root("portable");
    let mut cleanup = DirCleanup::new(root.clone());

    let real = root.join("real");
    let other = root.join("other");
    let chat_later = root.join("chat-later");
    let outside = root.join("outside");
    let admitted = root.join("admitted");
    let projects_dir = root.join("projects");
    create_dirs(&[&real, &other, &chat_later, &outside, &admitted]);

    let alias = root.join("alias");
    let other_alias = root.join("other-alias");
    let chat_alias = root.join("chat-alias");
    let escape = admitted.join("escape");
    for (target, link) in [
        (&real, &alias),
        (&other, &other_alias),
        (&chat_later, &chat_alias),
        (&outside, &escape),
    ] {
        create_portable_link(target, link);
        cleanup.track_link(link.clone());
    }

    let seeded = seed_projects(&projects_dir, &[("ChatLater", &chat_alias)]);
    let chat_later_id = seeded[0].1.clone();

    let core = start_with_projects_dir("linked-portable-1", projects_dir.clone()).await;
    assert_folder_unavailable(&core, &chat_later_id).await;
    load_session_and_retry(&core, "portable-known-chat", &chat_later).await;
    assert_saved_and_opened(&core, &projects_dir, &chat_later_id, &chat_later).await;

    pick(&core, &alias);
    let id = create_ok(&core, Origin::Ui, "AliasPick", path_str(&alias)).await;
    assert_saved_and_opened(&core, &projects_dir, &id, &real).await;

    pick(&core, &other_alias);
    checked_dbg(
        set_project_folder(&core, Origin::DebugApi, &id, path_str(&other_alias)).await,
        "setFolder via alias",
    );
    assert_saved_and_opened(&core, &projects_dir, &id, &other).await;

    pick(&core, &admitted);
    let escape_str = path_str(&escape);
    assert_create_denied(&core, Origin::Ui, "Escape", escape_str).await;
    assert_create_denied(&core, Origin::DebugApi, "Escape", escape_str).await;

    core.shared
        .names
        .note_listing(&[json!({"id": "escape-chat", "cwd": escape_str})]);
    assert_create_denied(&core, Origin::Ui, "EscapeChat", escape_str).await;
    core.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn linked_main_folder_windows_junction_create_and_set_save_real_path() {
    let root = temp_case_root("win-junc");
    let mut cleanup = DirCleanup::new(root.clone());

    let real_junc = root.join("real-junc");
    let real_set = root.join("real-set");
    let projects_dir = root.join("projects");
    create_dirs(&[&real_junc, &real_set]);

    let junc = root.join("junction");
    let junc_set = root.join("junction-set");
    create_windows_junction(&real_junc, &junc);
    cleanup.track_link(junc.clone());
    create_windows_junction(&real_set, &junc_set);
    cleanup.track_link(junc_set.clone());

    let core = start_with_projects_dir("linked-win-junc", projects_dir.clone()).await;

    pick(&core, &junc);
    let id = create_ok(&core, Origin::Ui, "Junction", path_str(&junc)).await;
    assert_saved_and_opened(&core, &projects_dir, &id, &real_junc).await;

    pick(&core, &junc_set);
    checked_dbg(
        set_project_folder(&core, Origin::DebugApi, &id, path_str(&junc_set)).await,
        "setFolder via junction",
    );
    assert_saved_and_opened(&core, &projects_dir, &id, &real_set).await;

    core.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn linked_main_folder_windows_dir_symlink_opens_and_saves_real_path() {
    let root = temp_case_root("win-dir-sym");
    let mut cleanup = DirCleanup::new(root.clone());

    let real_sym = root.join("real-sym");
    let admitted = root.join("admitted");
    let outside = root.join("outside");
    let projects_dir = root.join("projects");
    create_dirs(&[&real_sym, &admitted, &outside]);

    let sym = root.join("dir-symlink");
    if !crate::read_exclusions::tests::test_link_created(
        std::os::windows::fs::symlink_dir(&real_sym, &sym),
        "projects::linked_folder_tests::linked_main_folder_windows_dir_symlink_opens_and_saves_real_path",
    ) {
        return;
    }
    cleanup.track_link(sym.clone());

    let escape = admitted.join("escape-sym");
    checked(
        std::os::windows::fs::symlink_dir(&outside, &escape),
        "create escape directory symlink",
    );
    cleanup.track_link(escape.clone());

    let core = start_with_projects_dir("linked-win-sym", projects_dir.clone()).await;

    pick(&core, &sym);
    let sym_id = create_ok(&core, Origin::Ui, "DirSymlink", path_str(&sym)).await;
    assert_saved_and_opened(&core, &projects_dir, &sym_id, &real_sym).await;

    pick(&core, &admitted);
    assert_create_denied(&core, Origin::Ui, "EscapeSym", path_str(&escape)).await;

    core.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn linked_main_folder_windows_old_saved_junction_migrates() {
    let root = temp_case_root("win-migrate");
    let mut cleanup = DirCleanup::new(root.clone());

    let real_startup = root.join("real-startup");
    let real_pick_later = root.join("real-pick-later");
    let real_chat_later = root.join("real-chat-later");
    let outside = root.join("outside");
    let projects_dir = root.join("projects");
    create_dirs(&[&real_startup, &real_pick_later, &real_chat_later, &outside]);

    let junc_startup = root.join("junc-startup");
    let junc_pick = root.join("junc-pick");
    let junc_chat = root.join("junc-chat");
    let junc_outside = root.join("junc-outside");
    for (target, link) in [
        (&real_startup, &junc_startup),
        (&real_pick_later, &junc_pick),
        (&real_chat_later, &junc_chat),
        (&outside, &junc_outside),
    ] {
        create_windows_junction(target, link);
        cleanup.track_link(link.clone());
    }

    let seeded = seed_projects(
        &projects_dir,
        &[
            ("Direct", &real_startup),
            ("StartupMigrate", &junc_startup),
            ("PickLater", &junc_pick),
            ("ChatLater", &junc_chat),
            ("Unadmitted", &junc_outside),
        ],
    );
    let id_of = |name: &str| {
        seeded
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("missing seeded project {name}"))
            .1
            .clone()
    };

    let core = start_with_projects_dir("linked-win-migrate", projects_dir.clone()).await;

    assert_saved_and_opened(
        &core,
        &projects_dir,
        &id_of("StartupMigrate"),
        &real_startup,
    )
    .await;
    assert_eq!(
        saved_main_folder(&projects_dir, &id_of("Unadmitted")).as_deref(),
        junc_outside.to_str()
    );
    assert_folder_unavailable(&core, &id_of("Unadmitted")).await;
    assert_folder_unavailable(&core, &id_of("PickLater")).await;
    assert_folder_unavailable(&core, &id_of("ChatLater")).await;

    pick(&core, &real_pick_later);
    assert_saved_and_opened(&core, &projects_dir, &id_of("PickLater"), &real_pick_later).await;

    load_session_and_retry(&core, "win-known-chat", &real_chat_later).await;
    assert_saved_and_opened(&core, &projects_dir, &id_of("ChatLater"), &real_chat_later).await;

    assert_folder_unavailable(&core, &id_of("Unadmitted")).await;
    core.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn linked_main_folder_windows_junction_escaping_admitted_folder_is_refused() {
    let root = temp_case_root("win-escape");
    let mut cleanup = DirCleanup::new(root.clone());

    let admitted = root.join("admitted");
    let outside = root.join("outside");
    let projects_dir = root.join("projects");
    create_dirs(&[&admitted, &outside]);

    let escape = admitted.join("escape-junction");
    create_windows_junction(&outside, &escape);
    cleanup.track_link(escape.clone());

    let seeded = seed_projects(&projects_dir, &[("LegacyEscape", &escape)]);
    let legacy_id = seeded[0].1.clone();

    let core = start_with_projects_dir("linked-win-escape", projects_dir.clone()).await;
    pick(&core, &admitted);
    let admitted_id = create_ok(&core, Origin::Ui, "Admitted", path_str(&admitted)).await;

    let escape_str = path_str(&escape);
    assert_create_denied(&core, Origin::Ui, "Escape", escape_str).await;
    assert_create_denied(&core, Origin::DebugApi, "Escape", escape_str).await;

    let Err(error) = set_project_folder(&core, Origin::DebugApi, &admitted_id, escape_str).await
    else {
        panic!("setFolder to escape junction must be refused");
    };
    assert_eq!(error.code, ErrorCode::Denied);

    core.shared
        .names
        .note_listing(&[json!({"id": "junc-chat", "cwd": escape_str})]);
    assert_create_denied(&core, Origin::Ui, "EscapeChat", escape_str).await;

    assert_eq!(
        saved_main_folder(&projects_dir, &legacy_id).as_deref(),
        Some(escape_str)
    );
    assert_folder_unavailable(&core, &legacy_id).await;
    core.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn linked_main_folder_windows_verbatim_and_case_spellings() {
    let root = temp_case_root("win-spellings");
    let mut cleanup = DirCleanup::new(root.clone());

    let real = root.join("RealCaseFolder");
    let other = root.join("OtherFolder");
    let chat_only = root.join("ChatOnlyCase");
    let projects_dir = root.join("projects");
    create_dirs(&[&real, &other, &chat_only]);

    let alias = root.join("AliasJunc");
    create_windows_junction(&real, &alias);
    cleanup.track_link(alias.clone());

    let to_plain_lower = |path: &Path| {
        let plain = path.to_string_lossy().replace('/', "\\");
        plain
            .strip_prefix(r"\\?\")
            .unwrap_or(&plain)
            .to_ascii_lowercase()
    };
    let verbatim_lower_alias = format!(r"\\?\{}", to_plain_lower(&alias));
    let verbatim_lower_real = format!(r"\\?\{}", to_plain_lower(&real));

    let seeded = seed_projects(
        &projects_dir,
        &[
            ("Direct", &real),
            ("LegacyVerbatimAlias", Path::new(&verbatim_lower_alias)),
        ],
    );
    let legacy_id = seeded[1].1.clone();

    let core = start_with_projects_dir("linked-win-spellings", projects_dir.clone()).await;
    assert_saved_and_opened(&core, &projects_dir, &legacy_id, &real).await;

    pick(&core, &alias);
    let id = create_ok(&core, Origin::Ui, "VerbatimAlias", &verbatim_lower_alias).await;
    assert_saved_and_opened(&core, &projects_dir, &id, &real).await;

    pick(&core, &other);
    checked_dbg(
        set_project_folder(&core, Origin::DebugApi, &id, path_str(&other)).await,
        "setFolder to other",
    );
    checked_dbg(
        set_project_folder(&core, Origin::DebugApi, &id, &verbatim_lower_real).await,
        "setFolder with verbatim lowercase real",
    );
    assert_saved_and_opened(&core, &projects_dir, &id, &real).await;

    let chat_only_str = path_str(&chat_only);
    let chat_only_lower = to_plain_lower(&chat_only);
    let chat_only_verbatim = format!(r"\\?\{chat_only_str}");
    core.shared
        .names
        .note_listing(&[json!({"id": "exact-case-chat", "cwd": chat_only_str})]);
    for variant in [&chat_only_lower, &chat_only_verbatim] {
        assert_create_denied(&core, Origin::Ui, "CaseVariant", variant).await;
    }

    core.shutdown().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn linked_main_folder_macos_var_to_private_var_path() {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let var_base = PathBuf::from(format!("/var/tmp/vw-linked-{}-{n}", std::process::id()));
    checked(
        std::fs::create_dir_all(&var_base),
        "create /var/tmp fixture",
    );
    let mut cleanup = DirCleanup::new(var_base.clone());

    let private_base = checked(
        vw_platform::canonical_plain(&var_base),
        "canonicalize /var/tmp fixture",
    );
    assert!(
        var_base.starts_with("/var/tmp") && private_base.starts_with("/private/var/tmp"),
        "expected /var -> /private/var resolution: {} -> {}",
        var_base.display(),
        private_base.display()
    );

    let var_proj = var_base.join("proj");
    let private_proj = private_base.join("proj");
    let var_legacy = var_base.join("legacy");
    let private_legacy = private_base.join("legacy");
    let var_admitted = var_base.join("admitted");
    let private_outside = private_base.join("outside");
    let projects_dir = private_base.join("projects");
    create_dirs(&[&var_proj, &var_legacy, &var_admitted, &private_outside]);

    let var_escape = var_admitted.join("escape");
    checked(
        std::os::unix::fs::symlink(&private_outside, &var_escape),
        "create escape symlink under /var",
    );
    cleanup.track_link(var_escape.clone());

    let seeded = seed_projects(&projects_dir, &[("VarLegacy", &var_legacy)]);
    let legacy_id = seeded[0].1.clone();

    let core = start_with_projects_dir("linked-mac-var", projects_dir.clone()).await;

    pick(&core, &var_proj);
    let id = create_ok(&core, Origin::Ui, "VarPick", path_str(&var_proj)).await;
    assert_saved_and_opened(&core, &projects_dir, &id, &private_proj).await;

    assert_folder_unavailable(&core, &legacy_id).await;
    pick(&core, &var_legacy);
    assert_saved_and_opened(&core, &projects_dir, &legacy_id, &private_legacy).await;

    pick(&core, &var_admitted);
    assert_create_denied(&core, Origin::Ui, "VarEscape", path_str(&var_escape)).await;

    core.shutdown().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn linked_main_folder_macos_symlink_and_apfs_case_insensitive_spelling() {
    let root = temp_case_root("mac-apfs");
    let mut cleanup = DirCleanup::new(root.clone());

    let real = root.join("RealCaseFolder");
    let chat_only = root.join("ChatOnlyCase");
    let outside = root.join("OutsideFolder");
    let projects_dir = root.join("projects");
    create_dirs(&[&real, &chat_only, &outside]);

    let real_lower = root.join("realcasefolder");
    assert!(
        real_lower.is_dir(),
        "expected case-insensitive APFS at {}",
        root.display()
    );

    let alias = root.join("AliasLink");
    checked(
        std::os::unix::fs::symlink(&real, &alias),
        "create APFS alias symlink",
    );
    cleanup.track_link(alias.clone());
    let alias_lower = root.join("aliaslink");

    let core = start_with_projects_dir("linked-mac-apfs", projects_dir.clone()).await;

    pick(&core, &alias);
    let id = create_ok(&core, Origin::Ui, "ApfsCaseAlias", path_str(&alias_lower)).await;
    assert_saved_and_opened(&core, &projects_dir, &id, &real).await;

    checked_dbg(
        set_project_folder(&core, Origin::DebugApi, &id, path_str(&real_lower)).await,
        "setFolder with lowercase APFS real",
    );
    assert_saved_and_opened(&core, &projects_dir, &id, &real).await;

    let chat_only_lower = root.join("chatonlycase");
    core.shared
        .names
        .note_listing(&[json!({"id": "apfs-case-chat", "cwd": path_str(&chat_only)})]);
    assert_create_denied(
        &core,
        Origin::Ui,
        "ApfsChatWrongCase",
        path_str(&chat_only_lower),
    )
    .await;

    core.shutdown().await;
}
