//! Verifies preview retry deletes only its profile, beside an immutable Vibe store.
//! Depends on the real retry path and std filesystem fixtures; no window.

use crate::readonly_fixture as fixture;

#[test]
fn readonly_vibe_packages_survive_preview_retry() {
    let root = std::env::temp_dir().join(format!("vw-ro1-preview-{}", std::process::id()));
    let checkout = root.join("vibe-home/logs/session/plugins/packages/ab/hash");
    fixture::readonly_package(&checkout);
    let profile = root.join("preview/0123456789abcdef0123456789abcdef");
    std::fs::create_dir_all(&profile).unwrap();
    let list = root.join("preview/wipe-pending.json");
    super::record_wipes(&list, std::slice::from_ref(&profile)).unwrap();
    super::retry_wipes(&list);
    assert!(!profile.exists());
    assert!(!list.exists());
    assert!(checkout.join("skills/example/SKILL.md").exists());
    vw_platform::remove_owned_tree(root.parent().unwrap(), &root).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn selected_external_vibe_environment_cannot_receive_agent_preview_downloads() {
    let f = crate::feature_test_core::Fixture::with_selected_vibe().await;
    let runtime = f.root.join("external/vibe-env");
    f.load("inside", &runtime, &[], false);
    let error = super::preview_downloads_dir(&f.core.shared, "inside", true)
        .expect_err("agent preview accepted the selected Vibe environment as a download folder");
    assert!(
        error.message.contains("selected Vibe installation"),
        "{error:?}"
    );
    f.load("broad", &f.root, &[], false);
    std::os::unix::fs::symlink(&runtime, f.root.join("downloads")).unwrap();
    let error = super::preview_downloads_dir(&f.core.shared, "broad", true)
        .expect_err("agent preview accepted downloads linked into the selected Vibe environment");
    assert!(
        error.message.contains("selected Vibe installation"),
        "{error:?}"
    );
    f.finish().await;
}
