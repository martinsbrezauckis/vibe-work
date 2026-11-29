//! Fault-injected key status reads around a successful unlock and saved-default recovery.
//! Uses the pinned runtime fixture; each fault belongs to one Core instance.
use super::*;

use crate::default_recovery::barrier::{StatusFault, install_status_fault};

async fn run_fault(
    tag: &str,
    before: Option<StatusFault>,
    after: Option<StatusFault>,
    saved_alias: bool,
) {
    let api = LocalModelApi::start_with_catalog(false).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join(tag);
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    let config = glm_config(root.path(), true, "accept-edits");
    if !saved_alias {
        let before = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            before.replace(&format!("active_model = '{GLM}'\n"), ""),
        )
        .unwrap();
    }
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    keys.lock();
    assert!(matches!(
        keys.status().await.unwrap().vault,
        vw_vault::VaultStatus::Locked { .. }
    ));
    install_status_fault(&core.shared, before, after);
    let result = unlock(&core).await;
    let notice = matches!(result, crate::CommandResult::RecoveryNotice { .. });
    if !saved_alias {
        assert!(
            !notice,
            "an absent saved alias needs no recovery notice: {result:?}"
        );
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(
            generation(&core),
            Some(1),
            "no recovery retry without a saved alias"
        );
    } else if after.is_some() {
        assert!(
            notice,
            "uncertain post-unlock status must tell the person: {result:?}"
        );
        assert!(
            serde_json::to_value(&result)
                .unwrap()
                .to_string()
                .contains("retry when chats are quiet"),
            "{result:?}"
        );
        assert_eq!(
            generation(&core),
            Some(1),
            "uncertainty must not restart now"
        );
        let retried = tokio::time::timeout(Duration::from_secs(25), async {
            while generation(&core) != Some(2) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(
            retried.is_ok(),
            "bounded recovery retry must reach the new server"
        );
    } else {
        assert_eq!(
            generation(&core),
            Some(2),
            "uncertain pre-status must still recover"
        );
    }
    crate::default_recovery::barrier::clear_status_fault(&core.shared);
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn pre_unlock_status_error_keeps_successful_unlock_eligible() {
    run_fault("pre-error", Some(StatusFault::Error), None, true).await;
}

#[tokio::test]
async fn pre_unlock_unknown_status_keeps_successful_unlock_eligible() {
    run_fault("pre-unknown", Some(StatusFault::Unknown), None, true).await;
}

#[tokio::test]
async fn post_unlock_status_error_gives_notice_and_bounded_retry() {
    run_fault("post-error", None, Some(StatusFault::Error), true).await;
}

#[tokio::test]
async fn post_unlock_unknown_status_gives_notice_and_bounded_retry() {
    run_fault("post-unknown", None, Some(StatusFault::Unknown), true).await;
}

#[tokio::test]
async fn no_saved_alias_gives_no_notice_or_retry_after_status_error() {
    run_fault("no-alias", None, Some(StatusFault::Error), false).await;
}
