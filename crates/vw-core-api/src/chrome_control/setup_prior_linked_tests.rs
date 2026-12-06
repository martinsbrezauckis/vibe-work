//! A reinstall can leave the registry pointing at another manifest file that names THIS installation's helper.
//! Connect alone says so and keeps the value; only the person's Reconnect replaces it, and only when that file is a
//! plain small file naming this helper and allowing nothing but this setup's extension.
//!
//! Split out of `setup_prior_tests.rs` (declared there as `linked_earlier`) for the size limit: the module path,
//! the test names and the bodies are unchanged.
use super::*;

const ORIGIN: &str = "chrome-extension://gnlamocfdabihichplpepjpehlbafhng/";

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
    let own = state.join("host").join(format!("{HOST_NAME}.json"));
    let other = t.0.join("earlier/host.json");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(
        &other,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME, "path": ours, "type": "stdio", "allowed_origins": allowed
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

/// The case tests need a folder that tells "A" from "a". macOS volumes are case-insensitive by default, where
/// the differently spelled name is the same file and the premise of the test does not exist there.
#[cfg(not(windows))]
pub(in super::super) fn folder_tells_case_apart(dir: &Path) -> bool {
    std::fs::create_dir_all(dir).unwrap();
    let probe = dir.join("case-probe");
    std::fs::write(&probe, b"x").unwrap();
    let apart = !dir.join("CASE-PROBE").exists();
    std::fs::remove_file(&probe).unwrap();
    apart
}

#[cfg(windows)]
pub(in super::super) fn folder_tells_case_apart(_dir: &Path) -> bool {
    true
}

fn judge(r: &Rig, pressed: bool) -> Result<Option<Stale>, String> {
    let origins = [ORIGIN.to_owned()];
    registry(
        "Google Chrome",
        KEY,
        Some(&r.value),
        &r.own,
        &r.ours,
        read,
        &Linking {
            origins: &origins,
            pressed: &|| pressed,
            reconnect_possible: true,
        },
    )
}

#[test]
fn without_a_press_the_value_is_kept_and_the_card_is_told() {
    let r = rig("linked-unpressed", &serde_json::json!([ORIGIN]));
    assert_eq!(
        judge(&r, false).unwrap_err(),
        "Chrome is still linked to an earlier Vibe Work installation."
    );
}

/// The same link is only offered for Reconnect when a press of it could succeed; otherwise it is refused like
/// any other setup's registration, in the words that name the way to clear it (no button without an action).
#[test]
fn a_link_whose_press_would_be_refused_is_not_offered() {
    let r = rig("linked-not-possible", &serde_json::json!([ORIGIN]));
    let origins = [ORIGIN.to_owned()];
    let error = registry(
        "Google Chrome",
        KEY,
        Some(&r.value),
        &r.own,
        &r.ours,
        read,
        &Linking {
            origins: &origins,
            pressed: &|| false,
            reconnect_possible: false,
        },
    )
    .unwrap_err();
    assert_ne!(
        error,
        "Chrome is still linked to an earlier Vibe Work installation."
    );
    assert!(error.contains("Open that setup and use Remove"), "{error}");
    assert!(error.ends_with("then retry Connect"), "{error}");
}

/// A value naming a network share is refused without touching it: the card never waits on a slow server and never
/// offers Reconnect for a link it cannot verify.
#[test]
fn a_network_share_value_is_refused_without_inspection() {
    for value in [
        r"\\10.255.255.1\share\host.json",
        "//10.255.255.1/share/host.json",
        r"\\?\UNC\10.255.255.1\share\host.json",
    ] {
        let mut r = rig("linked-unc", &serde_json::json!([ORIGIN]));
        r.value = value.to_owned();
        let error = judge(&r, true).unwrap_err();
        assert!(
            error.contains("Open that setup and use Remove"),
            "{value}: {error}"
        );
    }
}

/// Either slash counts as a separator in both leading positions, so mixed spellings are network paths too; local
/// paths (drive, rooted, verbatim drive) are not.
#[test]
fn nonlocal_treats_either_slash_as_a_separator_in_both_leading_positions() {
    for path in [
        r"\\server\share",
        "//server/share",
        r"\/server/share/host.json",
        r"/\server\share\host.json",
        r"\\?\UNC\server\share",
        r"\\?\unc\server\share",
        r"\\.\pipe\x",
    ] {
        assert!(nonlocal(path), "{path}");
    }
    for path in [
        r"C:\Users\x\host.json",
        "C:/Users/x/host.json",
        r"\\?\C:\Users\x",
        r"\Users\x",
        "/home/x/host.json",
        "x",
        "",
    ] {
        assert!(!nonlocal(path), "{path}");
    }
}

/// Mixed-separator network values are refused before the manifest is read or any file is looked at.
#[test]
fn a_mixed_separator_network_value_is_refused_before_any_file_call() {
    for value in [
        r"\/10.255.255.1/share/host.json",
        r"/\10.255.255.1\share\host.json",
    ] {
        let r = rig("linked-unc-mixed", &serde_json::json!([ORIGIN]));
        let read_calls = std::cell::Cell::new(0);
        let origins = [ORIGIN.to_owned()];
        let error = registry(
            "Google Chrome",
            KEY,
            Some(value),
            &r.own,
            &r.ours,
            |path| {
                read_calls.set(read_calls.get() + 1);
                read(path)
            },
            &Linking {
                origins: &origins,
                pressed: &|| true,
                reconnect_possible: true,
            },
        )
        .unwrap_err();
        assert!(
            error.contains("Open that setup and use Remove"),
            "{value}: {error}"
        );
        assert_eq!(read_calls.get(), 0, "{value}: no file was opened");
    }
}

/// The same for a helper path the other manifest names: refused before its identity is looked at.
#[cfg(windows)]
#[test]
fn a_manifest_naming_a_mixed_separator_helper_is_refused_without_waiting() {
    for helper in [
        r"\/10.255.255.1/share/bin/chrome-control.exe",
        r"/\10.255.255.1\share\bin\chrome-control.exe",
    ] {
        let r = rig("linked-unc-helper", &serde_json::json!([ORIGIN]));
        std::fs::write(
            &r.other,
            serde_json::to_vec(&serde_json::json!({
                "name": HOST_NAME, "path": helper, "type": "stdio", "allowed_origins": [ORIGIN]
            }))
            .unwrap(),
        )
        .unwrap();
        let started = std::time::Instant::now();
        let error = judge(&r, true).unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{helper}"
        );
        assert!(
            error.contains("Open that setup and use Remove"),
            "{helper}: {error}"
        );
    }
}

/// The offer is recomputed by every check (nothing sticks), and a press already waiting survives a read.
#[test]
fn the_offer_is_recomputed_and_keeps_a_waiting_press() {
    let links = LinkedEarlier::default();
    links.refresh("Google Chrome", true);
    assert!(links.offered("Google Chrome"));
    links.press("Google Chrome");
    links.refresh("Google Chrome", true);
    assert!(
        links.take_press("Google Chrome"),
        "a status read must not eat the press"
    );
    links.press("Google Chrome");
    links.refresh("Google Chrome", false);
    assert!(!links.offered("Google Chrome"));
    assert!(!links.take_press("Google Chrome"));
    assert!(!links.offered("Microsoft Edge"));
}

#[test]
fn a_press_replaces_exactly_that_value_and_says_so_once() {
    let r = rig("linked-pressed", &serde_json::json!([ORIGIN]));
    let stale = judge(&r, true)
        .unwrap()
        .expect("the person pressed Reconnect");
    assert_eq!(stale.registry_value.as_deref(), Some(r.value.as_str()));
    assert_eq!(stale.manifest_bytes, None);
    assert_eq!(
        stale.notice,
        format!(
            "Connected. An old Chrome connection pointed to this setup through another file ({}); \
             Vibe Work replaced it.",
            r.value
        )
    );
}

#[cfg(windows)]
#[test]
fn reconnect_refuses_when_the_foreign_manifest_cannot_be_held() {
    let r = rig("linked-writing", &serde_json::json!([ORIGIN]));
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&r.other)
        .unwrap();
    assert!(judge(&r, true).is_err());
    drop(writer);
}

#[cfg(windows)]
#[test]
fn reconnect_refuses_a_junction_ancestor() {
    let mut r = rig("linked-junction", &serde_json::json!([ORIGIN]));
    let target = r.other.parent().unwrap();
    let junction = target.with_file_name("junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&junction)
        .arg(target)
        .status()
        .unwrap();
    assert!(status.success());
    r.value = junction.join("host.json").to_string_lossy().into_owned();
    assert!(judge(&r, true).is_err());
}

#[cfg(windows)]
#[test]
fn missing_manifest_leaf_and_live_helper_alias_under_junction_ancestors_are_refused() {
    let mut r = rig("linked-junction-leaf-helper", &serde_json::json!([ORIGIN]));
    let real_dir = r.other.parent().unwrap().to_path_buf();
    let junction = real_dir.with_file_name("junction-leaf");
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&real_dir)
        .status()
        .unwrap();
    assert!(status.success());
    // Missing manifest leaf under a junction ancestor (direct and nested missing folder) must be refused, not NotFound.
    r.value = junction.join("missing.json").to_string_lossy().into_owned();
    let err = judge(&r, true).unwrap_err();
    assert!(err.contains("another Vibe Work setup"), "{err}");
    r.value = junction
        .join("missing-sub/missing.json")
        .to_string_lossy()
        .into_owned();
    let err = judge(&r, true).unwrap_err();
    assert!(err.contains("another Vibe Work setup"), "{err}");

    // Live helper alias through a junction ancestor in a plain foreign manifest must fail same_file and be refused.
    let bin = r.ours.parent().unwrap();
    let bin_junction = r.other.parent().unwrap().with_file_name("bin-junction");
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
            "allowed_origins": [ORIGIN]
        }))
        .unwrap(),
    )
    .unwrap();
    r.value = r.other.to_string_lossy().into_owned();
    let err = judge(&r, true).unwrap_err();
    assert!(err.contains("another Vibe Work setup"), "{err}");
}

#[cfg(windows)]
#[test]
fn reconnect_accepts_the_same_helper_with_an_extended_windows_path() {
    let r = rig("linked-extended", &serde_json::json!([ORIGIN]));
    let extended = std::fs::canonicalize(&r.ours).unwrap();
    assert_ne!(extended, r.ours);
    std::fs::write(
        &r.other,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME, "path": extended, "allowed_origins": [ORIGIN]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(judge(&r, true).unwrap().is_some());
}

/// B2: a helper path that differs only by case is another file in a case-sensitive folder; text comparison
/// called it this installation's helper. Resolved identity refuses it and leaves the registry alone.
#[cfg(unix)]
#[test]
fn a_helper_spelled_by_case_but_another_file_is_refused() {
    let r = rig("linked-case", &serde_json::json!([ORIGIN]));
    if !folder_tells_case_apart(r.ours.parent().unwrap()) {
        return;
    }
    let other_helper = r.ours.with_file_name("CHROME-CONTROL");
    std::fs::write(&other_helper, b"another helper").unwrap();
    std::fs::write(
        &r.other,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME, "path": other_helper, "allowed_origins": [ORIGIN]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = judge(&r, true).unwrap_err();
    assert!(error.contains("another Vibe Work setup"), "{error}");
}

/// B3: the expected manifest is missing and the registry names an existing file spelled with other case. In a
/// case-sensitive folder that is another file: it is not "own", so without a press nothing is replaced and with
/// a press the four checks decide (here its extra origin refuses it).
#[test]
fn a_differently_cased_existing_file_is_not_own_when_the_expected_one_is_missing() {
    let r = rig("linked-case-own", &serde_json::json!([ORIGIN]));
    let host = r.own.parent().unwrap();
    std::fs::create_dir_all(host).unwrap();
    if !folder_tells_case_apart(host) {
        return;
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("fsutil.exe")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(host)
            .arg("enable")
            .status()
            .unwrap();
        assert!(
            status.success(),
            "the folder must be case-sensitive for this test"
        );
    }
    let alias = host.join(format!("{HOST_NAME}.json").to_uppercase());
    std::fs::write(
        &alias,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME, "path": r.ours, "allowed_origins": [ORIGIN, "chrome-extension://other/"]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(!r.own.exists(), "the expected manifest must be missing");
    let mut shown = Rig {
        value: alias.to_string_lossy().into_owned(),
        ..r
    };
    assert!(judge(&shown, false).is_err());
    assert!(judge(&shown, true).is_err());
    // The exact expected spelling stays this installation's own value.
    shown.value = shown.own.to_string_lossy().into_owned();
    assert!(judge(&shown, false).is_ok());
}

/// B4: first setup (this installation's helper not yet written). The expected helper is absent and a differently
/// cased one exists: in a case-sensitive folder that is another live file, so the foreign registration is
/// refused with and without a press and with an extra origin; text equality ignoring case must not decide.
#[test]
fn a_differently_cased_live_helper_is_not_ours_when_the_expected_helper_is_missing() {
    for (name, allowed, pressed) in [
        ("plain", serde_json::json!([ORIGIN]), false),
        ("pressed", serde_json::json!([ORIGIN]), true),
        (
            "extra",
            serde_json::json!([ORIGIN, "chrome-extension://other/"]),
            true,
        ),
    ] {
        let r = rig(&format!("helper-case-{name}"), &allowed);
        let bin = r.ours.parent().unwrap();
        if !folder_tells_case_apart(bin) {
            return;
        }
        std::fs::remove_file(&r.ours).unwrap();
        #[cfg(windows)]
        {
            let status = std::process::Command::new("fsutil.exe")
                .args(["file", "setCaseSensitiveInfo"])
                .arg(bin)
                .arg("enable")
                .status()
                .unwrap();
            assert!(
                status.success(),
                "the folder must be case-sensitive for this test"
            );
        }
        let live = bin.join(r.ours.file_name().unwrap().to_string_lossy().to_uppercase());
        std::fs::write(&live, b"helper").unwrap();
        assert!(!r.ours.exists() && live.exists());
        assert!(!gone(&live) && gone(&r.ours), "{live:?}");
        std::fs::write(
            &r.other,
            serde_json::to_vec(&serde_json::json!({
                "name": HOST_NAME, "path": live, "allowed_origins": allowed
            }))
            .unwrap(),
        )
        .unwrap();
        let error = judge(&r, pressed).unwrap_err();
        assert!(error.contains("another Vibe Work setup"), "{name}: {error}");
    }
}

/// B1: the judged file stays held until the registry commit. On Windows no writer or deleter can get at it
/// while the result lives; everywhere the commit-time look refuses a file that was swapped or edited.
#[cfg(windows)]
#[test]
fn the_judged_manifest_cannot_be_written_or_deleted_until_the_result_is_dropped() {
    let r = rig("linked-hold", &serde_json::json!([ORIGIN]));
    let stale = judge(&r, true).unwrap().unwrap();
    assert!(
        std::fs::OpenOptions::new()
            .write(true)
            .open(&r.other)
            .is_err()
    );
    assert!(std::fs::remove_file(&r.other).is_err());
    assert!(std::fs::rename(&r.other, r.other.with_extension("moved")).is_err());
    assert!(stale.verify().is_ok());
    drop(stale);
    assert!(
        std::fs::OpenOptions::new()
            .write(true)
            .open(&r.other)
            .is_ok()
    );
}

#[test]
fn a_manifest_swapped_or_edited_before_the_commit_is_refused() {
    let r = rig("linked-swap", &serde_json::json!([ORIGIN]));
    let stale = judge(&r, true).unwrap().unwrap();
    assert!(stale.verify().is_ok());
    #[cfg(not(windows))]
    {
        // A different file moved over the name: same bytes, other identity.
        let copy = r.other.with_file_name("copy.json");
        std::fs::copy(&r.other, &copy).unwrap();
        std::fs::rename(&copy, &r.other).unwrap();
        assert!(stale.verify().is_err());
        // The same file edited in place.
        let stale = judge(&r, true).unwrap().unwrap();
        let mut edited = std::fs::read(&r.other).unwrap();
        edited.extend_from_slice(b" ");
        std::fs::write(&r.other, edited).unwrap();
        assert!(stale.verify().is_err());
    }
}

/// Each condition on its own: with the press given, the value stays refused and nothing is offered.
#[test]
fn every_failed_condition_is_refused_even_with_a_press() {
    let refused = |r: &Rig| {
        let error = judge(r, true).unwrap_err();
        assert!(
            error.starts_with(&format!(
                "Chrome is connected to another Vibe Work setup ({})",
                r.value
            )),
            "{error}"
        );
    };
    // (3) an origin of another extension, none at all, a wrong type, or an unreadable list
    for allowed in [
        serde_json::json!([
            ORIGIN,
            "chrome-extension://someoneelseextensionidxxxxxxxxxx/"
        ]),
        serde_json::json!([]),
        serde_json::json!("chrome-extension://gnlamocfdabihichplpepjpehlbafhng/"),
        serde_json::json!([7]),
    ] {
        refused(&rig("linked-origin", &allowed));
    }
    // (3) no allowed_origins key at all
    let r = rig("linked-nokey", &serde_json::json!([ORIGIN]));
    std::fs::write(
        &r.other,
        serde_json::to_vec(&serde_json::json!({"name": HOST_NAME, "path": r.ours})).unwrap(),
    )
    .unwrap();
    refused(&r);
    // (1) not a plain small file: a manifest larger than a real one, then a directory
    let r = rig("linked-large", &serde_json::json!([ORIGIN]));
    let padding = "x".repeat(70 * 1024);
    std::fs::write(
        &r.other,
        serde_json::to_vec(&serde_json::json!({
            "name": HOST_NAME, "path": r.ours, "allowed_origins": [ORIGIN], "description": padding
        }))
        .unwrap(),
    )
    .unwrap();
    refused(&r);
    let r = rig("linked-dir", &serde_json::json!([ORIGIN]));
    std::fs::remove_file(&r.other).unwrap();
    std::fs::create_dir(&r.other).unwrap();
    refused(&r);
    // (2) a manifest naming a different live helper is another setup's: refused as before
    let r = rig("linked-helper", &serde_json::json!([ORIGIN]));
    let helper = r.other.parent().unwrap().join("bin/chrome-control");
    std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
    std::fs::write(&helper, b"helper").unwrap();
    std::fs::write(
        &r.other,
        serde_json::to_vec(
            &serde_json::json!({"name": HOST_NAME, "path": helper, "allowed_origins": [ORIGIN]}),
        )
        .unwrap(),
    )
    .unwrap();
    refused(&r);
}

#[cfg(unix)]
#[test]
fn a_link_is_not_a_plain_file() {
    let r = rig("linked-symlink", &serde_json::json!([ORIGIN]));
    let target = r.other.with_file_name("real.json");
    std::fs::rename(&r.other, &target).unwrap();
    std::os::unix::fs::symlink(&target, &r.other).unwrap();
    let error = judge(&r, true).unwrap_err();
    assert!(
        error.starts_with("Chrome is connected to another Vibe Work setup"),
        "{error}"
    );
}

#[test]
fn the_press_belongs_to_one_browser_and_one_connect() {
    let linked = LinkedEarlier::default();
    linked.press("Google Chrome");
    assert!(
        !linked.take_press("Google Chrome"),
        "nothing was offered, so a press means nothing"
    );
    linked.refresh("Google Chrome", true);
    assert!(linked.offered("Google Chrome") && !linked.offered("Microsoft Edge"));
    linked.press("Microsoft Edge");
    assert!(!linked.take_press("Microsoft Edge"));
    linked.press("Google Chrome");
    assert!(linked.take_press("Google Chrome"));
    assert!(
        !linked.take_press("Google Chrome"),
        "one press, one replacement"
    );
    linked.refresh("Google Chrome", false);
    assert!(!linked.offered("Google Chrome"));
}
