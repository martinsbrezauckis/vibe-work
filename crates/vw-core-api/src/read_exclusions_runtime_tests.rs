//! Selected-runtime size must not consume the vault/app-state identity budget for ordinary project links.
//! Uses the read-policy fixture and a fixed clock to isolate entry-count exhaustion from elapsed time.
use super::*;

#[cfg(any(unix, windows))]
#[tokio::test]
async fn selected_runtime_size_does_not_refuse_an_ordinary_hard_link() {
    let f = crate::feature_test_core::Fixture::with_selected_vibe().await;
    let root = &f.root;
    let runtime = root.join("external/vibe-env");
    assert!(
        f.core
            .shared
            .supervisor
            .selected_vibe_environment()
            .is_some()
    );
    let mut policy = ReadExclusions::for_chat(&f.core.shared, root).unwrap();
    let frozen = Instant::now();
    policy.clock = Some(std::sync::Arc::new(move || frozen));
    policy.entry_limit = Some(4096);
    let ordinary = root.join("ordinary.txt");
    let alias = root.join("ordinary-alias.txt");
    std::fs::write(&ordinary, "safe project bytes").unwrap();
    std::fs::hard_link(&ordinary, &alias).unwrap();
    assert_eq!(policy.check_native_alias(&alias), Ok(()));
    println!("WINVIBEGUARD small selected runtime: ordinary hard link allowed");
    for index in 0..4096 {
        std::fs::create_dir(runtime.join(index.to_string())).unwrap();
    }
    let result = policy.check_native_alias(&alias);
    println!(
        "WINVIBEGUARD 4096 selected-runtime entries; clock frozen; ordinary hard link: {result:?}"
    );
    f.finish().await;
    assert_eq!(result, Ok(()));
}
