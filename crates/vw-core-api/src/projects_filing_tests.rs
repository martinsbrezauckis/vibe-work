//! Filing on a core without Vibe: the app's helper chats in Vibe's server working folder never make a project.
use serde_json::json;

fn projects(shared: &crate::core::Shared) -> Vec<(Option<String>, bool, usize)> {
    shared.projects.store.read(|s| {
        s.projects()
            .iter()
            .map(|p| (p.main_folder.clone(), p.auto, s.member_count(&p.id)))
            .collect()
    })
}

#[tokio::test]
async fn helper_chats_in_the_server_work_folder_are_never_filed() {
    let core = crate::offline_core::start("filing-work").await;
    let shared = &core.shared;
    let work = shared.supervisor.work_dir().to_string_lossy().into_owned();
    super::listed(
        shared,
        &[
            json!({"id":"helper-listed", "cwd": work}),
            json!({"id":"person", "cwd": "/code/app"}),
        ],
    )
    .await;
    let start = json!({"agentConfig": {"cwd": work}});
    let state = json!({"session": {"id": "helper-started", "cwd": work}});
    super::loaded(shared, &start, &state, true).await;
    let resumed = json!({"session": {"id": "helper-resumed", "cwd": format!("{work}/")}});
    super::loaded(shared, &json!({}), &resumed, false).await;
    let all = projects(shared);
    assert_eq!(
        all,
        vec![(Some("/code/app".to_owned()), true, 1)],
        "only the person's folder is a project: {all:?}"
    );
    for helper in ["helper-listed", "helper-started", "helper-resumed"] {
        assert!(
            shared
                .projects
                .store
                .read(|s| s.filing_of(helper).is_none()),
            "{helper} is not filed"
        );
    }
}

/// An older version made an automatic project for the work folder; once empty it is removed, never one a person
/// made or one with a chat.
#[tokio::test]
async fn the_empty_automatic_work_project_is_removed() {
    let core = crate::offline_core::start("filing-work-retire").await;
    let shared = &core.shared;
    let work = shared.supervisor.work_dir().to_string_lossy().into_owned();
    let seen = vec![vw_projects::Seen {
        id: "old-helper".into(),
        folder: Some(work.clone()),
    }];
    super::update(shared, move |s| {
        s.file_seen(&seen, 1);
        s.forget("old-helper");
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(projects(shared).len(), 1);
    super::retire_work_project(shared).await;
    assert_eq!(projects(shared), Vec::new());
}

/// PREDICT (before the change): a Temporary chat started without a folder shows in the sidebar under a project
/// named after its own random folder (`chat-<16 hex>`). After it the project reads "Temporary chat" (no folder name),
/// whether the start or a later listing filed the chat first; a chat in a person's folder keeps its folder name.
/// PREDICT (one group): each Temporary chat's folder got a project of its own, "Temporary chat", "Temporary chat (2)",
/// ... After it every Temporary chat sits in one project, "Temporary chats".
#[tokio::test]
async fn a_temporary_chats_own_folder_shows_as_temporary_chat() {
    let core = crate::offline_core::start("filing-temporary").await;
    let shared = &core.shared;
    let names = || -> Vec<String> {
        shared
            .projects
            .store
            .read(|s| s.projects().iter().map(|p| p.name.clone()).collect())
    };
    let started = shared.temporary.new_scratch().unwrap();
    let started = started.to_string_lossy().into_owned();
    let start = json!({"agentConfig": {"cwd": started}});
    let state = json!({"session": {"id": "temporary-started", "cwd": started}});
    super::loaded(shared, &start, &state, true).await;
    let listed = shared.temporary.new_scratch().unwrap();
    super::listed(shared, &[json!({"id":"temporary-listed", "cwd": listed})]).await;
    super::loaded(
        shared,
        &json!({}),
        &json!({"session": {"id": "person", "cwd": "/code/app"}}),
        false,
    )
    .await;
    let all = names();
    assert_eq!(all, vec!["Temporary chats", "app"], "{all:?}");
    for dir in [std::path::PathBuf::from(started), listed] {
        shared.temporary.remove_scratch(&dir);
    }
    core.shutdown().await;
}

/// PREDICT (before the change): a "Temporary chat" project outlives its chat. When the chat is gone but still filed
/// in the project (its delete ended without the project being told, for example Vibe answered "not found" at the
/// next start) and its folder is gone too, the cleanup sweep at quit or start leaves the empty project in the
/// sidebar forever: the sweep retires only projects of folders it still finds on disk, and retiring refuses a
/// project that has a member. After it, once no temporary chat is left, every Temporary chat project goes with its
/// stale members, while a person's project and its chat stay.
#[tokio::test]
async fn a_temporary_chats_project_goes_once_no_temporary_chat_is_left() {
    let core = crate::offline_core::start("filing-temporary-leftover").await;
    let shared = &core.shared;
    let names = || -> Vec<String> {
        shared
            .projects
            .store
            .read(|s| s.projects().iter().map(|p| p.name.clone()).collect())
    };
    let gone = shared.temporary.new_scratch().unwrap();
    let gone_folder = gone.to_string_lossy().into_owned();
    super::loaded(
        shared,
        &json!({"agentConfig": {"cwd": gone_folder}}),
        &json!({"session": {"id": "gone-temporary", "cwd": gone_folder}}),
        true,
    )
    .await;
    // Its folder is already gone (removed with the chat at an earlier quit).
    shared.temporary.remove_scratch(&gone);
    assert!(!gone.exists());
    // A folder of a temporary chat that is still on disk goes with the sweep as before.
    let kept = shared.temporary.new_scratch().unwrap();
    super::listed(
        shared,
        &[json!({"id": "left-temporary", "cwd": kept.to_string_lossy()})],
    )
    .await;
    super::loaded(
        shared,
        &json!({}),
        &json!({"session": {"id": "person", "cwd": "/code/app"}}),
        false,
    )
    .await;
    assert_eq!(names(), vec!["Temporary chats", "app"], "{:?}", names());
    core.delete_temporary_all(true).await;
    assert_eq!(names(), vec!["app"]);
    assert!(!kept.exists());
    let filed = |id: &str| shared.projects.store.read(|s| s.filing_of(id).is_some());
    assert!(filed("person"), "a person's chat stays filed");
    assert!(!filed("gone-temporary") && !filed("left-temporary"));
    core.shutdown().await;
}

/// PREDICT (before the change): every Temporary chat's own folder gets its own project, so three Temporary chats show as
/// "Temporary chat", "Temporary chat (2)" and "Temporary chat (3)". After it they share one project, "Temporary chats",
/// which stays while any of them is left (also when the chat whose folder it was made for ends first) and goes with
/// the last one.
#[tokio::test]
async fn every_temporary_chat_sits_in_one_temporary_chats_project() {
    let core = crate::offline_core::start("filing-temporary-one").await;
    let shared = &core.shared;
    let names = || -> Vec<String> {
        shared
            .projects
            .store
            .read(|s| s.projects().iter().map(|p| p.name.clone()).collect())
    };
    let project_of = |id: &str| {
        shared
            .projects
            .store
            .read(|s| s.filing_of(id).flatten().map(str::to_owned))
    };
    let mut ids = Vec::new();
    for n in 0..3 {
        let dir = shared.temporary.new_scratch().unwrap();
        let cwd = dir.to_string_lossy().into_owned();
        let id = format!("temporary-{n}");
        if n == 1 {
            // One filed by a listing, the others by their start.
            super::listed(shared, &[json!({"id": id, "cwd": cwd})]).await;
        } else {
            super::loaded(
                shared,
                &json!({"agentConfig": {"cwd": cwd}}),
                &json!({"session": {"id": id, "cwd": cwd}}),
                true,
            )
            .await;
        }
        shared.temporary.bind_scratch(&id, dir);
        ids.push(id);
    }
    super::loaded(
        shared,
        &json!({}),
        &json!({"session": {"id": "person", "cwd": "/code/app"}}),
        false,
    )
    .await;
    assert_eq!(names(), vec!["Temporary chats", "app"], "{:?}", names());
    let shared_project = project_of("temporary-0");
    assert!(shared_project.is_some());
    for id in &ids {
        assert_eq!(project_of(id), shared_project, "{id}");
    }
    // The chat whose folder the project was made for ends first: the others keep the project.
    for (at, id) in ids.iter().enumerate() {
        super::deleted(shared, id).await;
        crate::temporary::chat_ended(shared, id).await;
        let left = if at + 1 < ids.len() {
            vec!["Temporary chats", "app"]
        } else {
            vec!["app"]
        };
        assert_eq!(names(), left, "after {id} ended: {:?}", names());
    }
    core.shutdown().await;
}

/// PREDICT (red before the change): the reconcile sweep filed every chat of Vibe's full session list, so a chat made
/// in Vibe Desktop (hidden from the chat list) still made an automatic project for its folder (Projects card and an
/// empty sidebar group "No chats here"). After it the sweep reads a page as the listing does: Desktop-made chats are
/// left out before filing, and a chat with no stamp is filed as before.
#[tokio::test]
async fn the_sweep_files_no_chat_made_in_vibe_desktop() {
    const DESKTOP: &str = "9c9660d5-07c5-63f1-8e5a-966f77f09519";
    const OURS: &str = "6532e742-0000-4000-8000-000000000001";
    let core = crate::offline_core::start("filing-desktop").await;
    let shared = &core.shared;
    let save = shared.deletes.save_dir().to_path_buf();
    for (id, stamp) in [(DESKTOP, "session_api"), (OURS, "direct")] {
        let chat = save.join("unified").join(id);
        std::fs::create_dir_all(&chat).unwrap();
        std::fs::write(
            chat.join("meta.json"),
            json!({ "runtime_path": stamp }).to_string(),
        )
        .unwrap();
    }
    let seen = super::page_seen(
        shared,
        vec![
            json!({"id": DESKTOP, "cwd": "/owner/VibeWork"}),
            json!({"id": OURS, "cwd": "/code/app"}),
        ],
    )
    .await;
    let ids: Vec<&str> = seen.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec![OURS], "only the chat Vibe Work can open is filed");
}

/// A project folder with a link to it, made under one real temporary folder (the canonical spelling, so the test
/// reads the same on a system whose temp folder is itself behind a link).
#[cfg(unix)]
struct LinkedFolder {
    _root: tempfile::TempDir,
    real: String,
    link: String,
}

#[cfg(unix)]
fn linked_folder() -> LinkedFolder {
    let root = tempfile::tempdir().unwrap();
    let base = vw_platform::canonical_plain(root.path()).unwrap();
    let real = base.join("linkproj");
    std::fs::create_dir(&real).unwrap();
    let link = base.join("alias");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    LinkedFolder {
        real: real.to_string_lossy().into_owned(),
        link: link.to_string_lossy().into_owned(),
        _root: root,
    }
}

/// Files chats through the real folder and its link, in the given order, by a start, a listing and a resume.
#[cfg(unix)]
async fn link_and_real_file_in_one_project(name: &str, link_first: bool) {
    let core = crate::offline_core::start(name).await;
    let shared = &core.shared;
    let fixture = linked_folder();
    let (first, second) = if link_first {
        (&fixture.link, &fixture.real)
    } else {
        (&fixture.real, &fixture.link)
    };
    super::loaded(
        shared,
        &json!({"agentConfig": {"cwd": first}}),
        &json!({"session": {"id": "first", "cwd": first}}),
        true,
    )
    .await;
    super::loaded(
        shared,
        &json!({"agentConfig": {"cwd": second}}),
        &json!({"session": {"id": "second", "cwd": second}}),
        true,
    )
    .await;
    super::listed(
        shared,
        &[
            json!({"id": "listed", "cwd": fixture.link}),
            json!({"id": "listed-real", "cwd": fixture.real}),
        ],
    )
    .await;
    super::loaded(
        shared,
        &json!({}),
        &json!({"session": {"id": "resumed", "cwd": format!("{}/", fixture.link)}}),
        false,
    )
    .await;
    let all = projects(shared);
    assert_eq!(
        all,
        vec![(Some(fixture.real.clone()), true, 5)],
        "one project for the folder, its link opened first or second: {all:?}"
    );
    core.shutdown().await;
}

/// PREDICT (red before the change): a folder opened through a link is listed twice. The chat that started in the real
/// folder makes a project named after it; the chat that started through the link makes a second project, named from
/// the link's spelling, though both chats work in one folder. After it both chats are filed in one project, whichever
/// came first and whether the start, a resume or a listing filed them, and its main folder is the real folder.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_opened_through_a_link_files_in_the_real_folders_project() {
    link_and_real_file_in_one_project("filing-link-real-first", false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_opened_through_a_link_first_files_in_the_real_folders_project() {
    link_and_real_file_in_one_project("filing-link-link-first", true).await;
}

/// The reconcile sweep reads a page the same way: a chat whose folder is a link to a project's folder is filed with it.
#[cfg(unix)]
#[tokio::test]
async fn the_sweep_files_a_chat_in_a_linked_folder_with_the_real_folders_chats() {
    let core = crate::offline_core::start("filing-link-sweep").await;
    let shared = &core.shared;
    let fixture = linked_folder();
    let seen = super::page_seen(
        shared,
        vec![
            json!({"id": "by-link", "cwd": fixture.link}),
            json!({"id": "by-real", "cwd": fixture.real}),
        ],
    )
    .await;
    let folders: Vec<_> = seen.iter().map(|s| s.folder.clone()).collect();
    assert_eq!(
        folders,
        vec![Some(fixture.real.clone()), Some(fixture.real.clone())],
        "both chats are filed by the real folder"
    );
    core.shutdown().await;
}

/// A folder that does not resolve keeps today's behaviour: it files by its own spelling. A missing folder, a link
/// that points nowhere and a path that is a file (not a folder) each make their own project, and the link to a
/// real folder does not pull them in.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_that_does_not_resolve_is_filed_by_its_own_spelling() {
    let core = crate::offline_core::start("filing-link-unresolved").await;
    let shared = &core.shared;
    let fixture = linked_folder();
    let base = std::path::Path::new(&fixture.real).parent().unwrap();
    let missing = base.join("missing").to_string_lossy().into_owned();
    let dead = base.join("dead");
    std::os::unix::fs::symlink(base.join("nowhere"), &dead).unwrap();
    let dead = dead.to_string_lossy().into_owned();
    let file = base.join("plain-file");
    std::fs::write(&file, b"not a folder").unwrap();
    let file = file.to_string_lossy().into_owned();
    for (n, folder) in [&missing, &dead, &file].into_iter().enumerate() {
        super::loaded(
            shared,
            &json!({"agentConfig": {"cwd": folder}}),
            &json!({"session": {"id": format!("start-{n}"), "cwd": folder}}),
            true,
        )
        .await;
        super::listed(
            shared,
            &[json!({"id": format!("listed-{n}"), "cwd": format!("{folder}/")})],
        )
        .await;
    }
    let mut all = projects(shared);
    all.sort();
    let mut want = vec![
        (Some(missing), true, 2),
        (Some(dead), true, 2),
        (Some(file), true, 2),
    ];
    want.sort();
    assert_eq!(all, want, "each unresolved spelling is its own project");
    core.shutdown().await;
}

/// The app's helper chats are still never filed when they run behind a link to the server working folder (the check
/// that keeps them out reads the folder a chat is filed by, so it must read the real folder too).
#[cfg(unix)]
#[tokio::test]
async fn a_link_to_the_server_work_folder_is_still_no_project() {
    let core = crate::offline_core::start("filing-link-work").await;
    let shared = &core.shared;
    let fixture = linked_folder();
    let work = shared.supervisor.work_dir().clone();
    let work_link = std::path::Path::new(&fixture.real)
        .parent()
        .unwrap()
        .join("work-link");
    std::fs::create_dir_all(&work).unwrap();
    std::os::unix::fs::symlink(&work, &work_link).unwrap();
    let work_link = work_link.to_string_lossy().into_owned();
    super::listed(shared, &[json!({"id": "helper-listed", "cwd": work_link})]).await;
    super::loaded(
        shared,
        &json!({"agentConfig": {"cwd": work_link}}),
        &json!({"session": {"id": "helper-started", "cwd": work_link}}),
        true,
    )
    .await;
    let all = projects(shared);
    assert_eq!(
        all,
        Vec::new(),
        "no project for the working folder: {all:?}"
    );
    core.shutdown().await;
}
