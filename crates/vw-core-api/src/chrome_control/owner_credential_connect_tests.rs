//! Direct person Connect recovers an absent owner credential after another browser registered the shared helper.
use std::sync::Arc;

use super::{ChromeControlRequest, owner_credential_tests::memory_keys, setup};

#[cfg(feature = "your-edge")]
#[tokio::test]
async fn edge_connect_with_existing_registration_restores_missing_owner_credential() {
    let name = "edge-connect-missing-owner";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    keys.create_chrome_owner().await.unwrap();
    let registration = super::registry_native_tests::TestRoot::new(name);
    let core = crate::offline_core::start_with(name, |config, dir| {
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        config.keys = Some(Arc::clone(&keys));
        config.chrome_control.package = Some(package);
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
        config.chrome_control.launcher = Some(Arc::new(|_| Ok(())));
        config.chrome_control.edge_launcher = Some(Arc::new(|_| Ok(())));
        config.chrome_control.windows_registry_root = format!(r"{}\Chrome", registration.key());
        config.chrome_control.edge_registry_root = format!(r"{}\Edge", registration.key());
    })
    .await;
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    setup::install_for(
        &chrome.config,
        state,
        &core.shared.instructions.own_home,
        "Google Chrome",
    )
    .unwrap();
    setup::register_edge(&chrome.config, state).unwrap();
    assert!(setup::registered(
        &chrome.config,
        Some(state),
        "Microsoft Edge"
    ));
    keys.delete_chrome_owner().await.unwrap();
    assert!(keys.chrome_owner().await.unwrap().is_none());
    let _ = core
        .chrome_control(crate::Origin::Ui, ChromeControlRequest::OpenEdgeStore {})
        .await;
    assert!(
        keys.chrome_owner().await.unwrap().is_some(),
        "the person's direct Edge Connect restores a deleted credential with registration intact"
    );
    core.shutdown().await;
    keys.shutdown().await;
}
