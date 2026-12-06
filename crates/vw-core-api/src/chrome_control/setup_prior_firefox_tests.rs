//! Firefox prior-registration checks: host-folder manifests and Windows registry links naming this setup's
//! helper with only `browser-control@vibework.app` in `allowed_extensions`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test fixtures and manifest checks panic on setup failure"
)]
use super::*;

struct Tmp(PathBuf);
impl Tmp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("vw-prior-ff-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const KEY: &str = r"HKCU\Software\Mozilla\NativeMessagingHosts\com.vibework.chrome_control";

struct Rig {
    _tmp: Tmp,
    own: PathBuf,
    ours: PathBuf,
    other: PathBuf,
    value: String,
}

fn rig(name: &str, allowed: &serde_json::Value) -> Rig {
    let t = Tmp::new(name);
    let state = t.0.join("state");
    let ours = state.join("bin/chrome-control");
    std::fs::create_dir_all(ours.parent().unwrap()).unwrap();
    std::fs::write(&ours, b"helper").unwrap();
    let own = state.join("firefox-host").join(format!("{HOST_NAME}.json"));
    let other = t.0.join("earlier/firefox-host.json");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(
        &other,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME,
            "path": ours,
            "type": "stdio",
            "allowed_extensions": allowed
        }))
        .unwrap(),
    )
    .unwrap();
    let value = other.to_string_lossy().into_owned();
    Rig {
        _tmp: t,
        own,
        ours,
        other,
        value,
    }
}

fn judge(r: &Rig, pressed: bool) -> Result<Option<Stale>, String> {
    let extensions = [super::super::FIREFOX_EXTENSION_ID.to_owned()];
    registry(
        "Mozilla Firefox",
        KEY,
        Some(&r.value),
        &r.own,
        &r.ours,
        read_foreign,
        &Linking {
            origins: &extensions,
            pressed: &|| pressed,
            reconnect_possible: true,
        },
    )
}

#[test]
fn firefox_without_a_press_keeps_value_and_names_firefox() {
    let r = rig(
        "ff-linked-unpressed",
        &serde_json::json!([super::super::FIREFOX_EXTENSION_ID]),
    );
    assert_eq!(
        judge(&r, false).unwrap_err(),
        "Firefox is still linked to an earlier Vibe Work installation."
    );
}

#[test]
fn firefox_press_replaces_exactly_that_value_and_says_so_once() {
    let r = rig(
        "ff-linked-pressed",
        &serde_json::json!([super::super::FIREFOX_EXTENSION_ID]),
    );
    let stale = judge(&r, true)
        .unwrap()
        .expect("the person pressed Reconnect");
    assert_eq!(stale.registry_value.as_deref(), Some(r.value.as_str()));
    assert_eq!(stale.manifest_bytes, None);
    assert_eq!(
        stale.notice,
        format!(
            "Connected. An old Firefox connection pointed to this setup through another file ({}); \
             Vibe Work replaced it.",
            r.value
        )
    );
}

#[test]
fn firefox_refuses_wrong_or_extra_allowed_extensions_and_chromium_allowed_origins() {
    let refused = |r: &Rig| {
        let error = judge(r, true).unwrap_err();
        assert!(
            error.starts_with(&format!(
                "Firefox is connected to another Vibe Work setup ({})",
                r.value
            )),
            "{error}"
        );
    };
    for allowed in [
        serde_json::json!([super::super::FIREFOX_EXTENSION_ID, "other@example.com"]),
        serde_json::json!(["other@example.com"]),
        serde_json::json!([]),
        serde_json::json!(super::super::FIREFOX_EXTENSION_ID),
        serde_json::json!([7]),
    ] {
        refused(&rig("ff-bad-ext", &allowed));
    }
    // A manifest carrying Chromium's allowed_origins instead of Firefox's allowed_extensions must be refused.
    let r = rig(
        "ff-origins-only",
        &serde_json::json!([super::super::FIREFOX_EXTENSION_ID]),
    );
    std::fs::write(
        &r.other,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME,
            "path": r.ours,
            "type": "stdio",
            "allowed_origins": [format!("chrome-extension://{}/", super::super::EXTENSION_ID)]
        }))
        .unwrap(),
    )
    .unwrap();
    refused(&r);
}

#[test]
fn firefox_reconnect_refuses_differently_cased_own_or_helper_files() {
    let r = rig(
        "ff-case-helper",
        &serde_json::json!([super::super::FIREFOX_EXTENSION_ID]),
    );
    let bin = r.ours.parent().unwrap();
    std::fs::remove_file(&r.ours).unwrap();
    #[cfg(windows)]
    {
        let status = std::process::Command::new("fsutil.exe")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(bin)
            .arg("enable")
            .status()
            .unwrap();
        assert!(status.success(), "the folder must be case-sensitive");
    }
    // Case-insensitive volumes (macOS default) read the upper-case name as the same file: no premise to test.
    if !super::tests::linked_earlier::folder_tells_case_apart(bin) {
        return;
    }
    let live = bin.join(r.ours.file_name().unwrap().to_string_lossy().to_uppercase());
    std::fs::write(&live, b"helper").unwrap();
    std::fs::write(
        &r.other,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME,
            "path": live,
            "allowed_extensions": [super::super::FIREFOX_EXTENSION_ID]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = judge(&r, true).unwrap_err();
    assert!(
        error.starts_with("Firefox is connected to another Vibe Work setup"),
        "{error}"
    );
}

#[test]
fn firefox_linked_earlier_slot_is_independent_of_chrome_and_edge() {
    let linked = LinkedEarlier::default();
    linked.refresh("Mozilla Firefox", true);
    assert!(linked.offered("Mozilla Firefox"));
    assert!(!linked.offered("Google Chrome"));
    assert!(!linked.offered("Microsoft Edge"));
    linked.press("Google Chrome");
    assert!(!linked.take_press("Google Chrome"));
    assert!(!linked.take_press("Mozilla Firefox"));
    linked.press("Mozilla Firefox");
    assert!(linked.take_press("Mozilla Firefox"));
    assert!(!linked.take_press("Mozilla Firefox"));
    linked.refresh("Mozilla Firefox", false);
    assert!(!linked.offered("Mozilla Firefox"));
}

#[cfg(windows)]
#[test]
fn firefox_refuses_missing_manifest_leaf_and_helper_alias_under_junction_ancestors() {
    let mut r = rig(
        "ff-junction-ancestors",
        &serde_json::json!([super::super::FIREFOX_EXTENSION_ID]),
    );
    let real_dir = r.other.parent().unwrap().to_path_buf();
    let junction = real_dir.with_file_name("ff-junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&real_dir)
        .status()
        .unwrap();
    assert!(status.success());
    r.value = junction.join("missing.json").to_string_lossy().into_owned();
    assert!(
        judge(&r, true)
            .unwrap_err()
            .contains("another Vibe Work setup")
    );

    let bin = r.ours.parent().unwrap();
    let bin_junction = real_dir.with_file_name("ff-bin-junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&bin_junction)
        .arg(bin)
        .status()
        .unwrap();
    assert!(status.success());
    let aliased_helper = bin_junction.join(r.ours.file_name().unwrap());
    std::fs::write(
        &r.other,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME,
            "path": aliased_helper,
            "allowed_extensions": [super::super::FIREFOX_EXTENSION_ID]
        }))
        .unwrap(),
    )
    .unwrap();
    r.value = r.other.to_string_lossy().into_owned();
    assert!(
        judge(&r, true)
            .unwrap_err()
            .contains("another Vibe Work setup")
    );
}
