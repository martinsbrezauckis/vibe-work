//! A finished private install whose earlier saved Vibe choice cannot be removed ends as a failed install, not as an
//! installed one: the next start would otherwise pick the earlier Vibe.
//! Depends on the real install run over a disposable root (the finished install is reused, so nothing is downloaded).

use super::*;
use crate::manager::{InstallerConfig, VibeInstaller};

fn installer(root: &std::path::Path, sources: &Sources) -> VibeInstaller {
    VibeInstaller::new(InstallerConfig {
        root: root.to_path_buf(),
        sources: Ok(sources.clone()),
        parent_env: Vec::new(),
        extra_env: Vec::new(),
        discovery: vw_supervisor::Discovery {
            explicit: None,
            path_var: None,
            home: None,
        },
        limits: Limits::default(),
    })
}

/// A root with a finished private install of the pinned Vibe, and `choice.json` as a folder with a file in it: removing
/// it as a file fails whatever the user is.
fn finished_install_with_stuck_choice(name: &str) -> (std::path::PathBuf, Sources, Layout) {
    let sources = Sources::pinned(&crate::pin::this_target()).unwrap();
    let root = std::env::temp_dir().join(format!("vw-choice-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let layout = Layout::new(root.clone(), &sources.vibe_version).unwrap();
    let server = layout.server();
    std::fs::create_dir_all(server.parent().unwrap()).unwrap();
    std::fs::write(&server, "#!/bin/sh\n").unwrap();
    layout
        .save_installed(&Installed {
            version: sources.vibe_version.clone(),
            server,
            uv: sources.uv_version.clone(),
            requirements_sha256: sources.requirements_sha256.clone(),
            disk_bytes: 1,
            install_ms: 1,
            finished_at: 1,
        })
        .unwrap();
    std::fs::create_dir_all(layout.choice_file().join("keep")).unwrap();
    (root, sources, layout)
}

#[test]
fn clearing_a_choice_that_cannot_be_removed_is_an_error_and_an_absent_one_is_fine() {
    let (root, _, layout) = finished_install_with_stuck_choice("clear");
    assert!(
        layout.clear_choice().is_err(),
        "a stuck choice was reported as cleared"
    );
    std::fs::remove_dir_all(layout.choice_file()).unwrap();
    assert!(layout.clear_choice().is_ok(), "an absent choice is fine");
    std::fs::write(layout.choice_file(), b"{}").unwrap();
    assert!(layout.clear_choice().is_ok());
    assert!(!layout.choice_file().exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn an_install_that_cannot_clear_the_earlier_choice_fails_instead_of_finishing() {
    let (root, sources, layout) = finished_install_with_stuck_choice("install");
    let installer = installer(&root, &sources);
    let (_cancel, receiver) = watch::channel(false);
    let job = Job {
        sources,
        layout,
        slot: Slot::Setup,
        requirements: None,
    };
    install(installer.inner.clone(), job, receiver).await;
    match installer.view().phase {
        InstallPhase::Failed { step, kind, .. } => {
            assert_eq!(step, "Check the install");
            assert_eq!(kind, FailKind::Disk);
        }
        other => panic!(
            "the install was reported as finished although the earlier choice stays: {other:?}"
        ),
    }
    std::fs::remove_dir_all(root).unwrap();
}
