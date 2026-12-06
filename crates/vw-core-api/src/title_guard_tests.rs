//! A title the person typed with Rename is guarded like every other chat title.
//!
//! PREDICT (before the fix): the rename request carries the typed text to Vibe unchanged, so Vibe stores and
//! echoes a title holding the vault value; the guarded reply is the only copy that may be shown.
//! Depends on: the feature test core and an invented vault value. Covers `withhold_rename`.
use super::*;
use serde_json::json;
use vw_vault::SecretString;

pub(crate) const VALUE: &str = "zebrafish3c9e71a4b8d2";

pub(crate) fn know(shared: &Shared, value: &str) {
    shared.titles.values.write().unwrap().push(VaultScanSecret {
        id: "invented".into(),
        name: "invented".into(),
        login_id: None,
        modified_ms: 0,
        website_password: false,
        value: SecretString::exact(value),
    });
}

#[tokio::test]
async fn a_rename_request_holds_no_vault_value_or_prefix_word() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    know(shared, VALUE);
    for (typed, shown) in [
        ("zebrafish3c9e71a4b8d2 full", "[secret withheld] full"),
        ("zebrafish3c9e71a4 check", "[secret withheld] check"),
        ("zebrafish notes", "[secret withheld] notes"),
    ] {
        let mut params = json!({"sessionId":"chat","title":typed});
        withhold_rename(shared, "session/rename", &mut params);
        assert_eq!(params["title"], shown, "{typed}");
        assert_eq!(params["sessionId"], "chat");
    }
    let mut other = json!({"title":"zebrafish3c9e71a4b8d2 full"});
    withhold_rename(shared, "session/pin", &mut other);
    assert_eq!(other["title"], "zebrafish3c9e71a4b8d2 full");
    f.finish().await;
}

#[test]
fn a_title_names_the_entry_by_number_only() {
    let disclosed = "fictional content for rewriting 846";
    let kind = vw_secrets::SecretKind::VaultValue;
    vw_secrets::register_named(kind, "vibe-work-secret-82ec1239d68d64e4", disclosed);
    let guard = TitleGuard::default();
    guard.values.write().unwrap().push(VaultScanSecret {
        id: "vibe-work-secret-item-title-846:value".into(),
        name: "A user chosen label 846".into(),
        login_id: None,
        modified_ms: 0,
        website_password: false,
        value: SecretString::exact(disclosed),
    });
    let title = guard
        .withheld(&format!("Review {disclosed}"), true)
        .unwrap();
    let marker = vw_secrets::entry_marker(kind, "vibe-work-secret-82ec1239d68d64e4");
    assert_eq!(title, format!("Review [secret withheld: {marker}]"));
    assert!(vw_secrets::find(title.as_bytes()).is_none());
    assert!(!title.contains("label"));
}

#[tokio::test]
async fn a_debug_api_listing_withholds_a_field_that_overlaps_a_value() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "X7qP9rA4m8N2v6C0s5T1u9Z3b7";
    know(shared, value);
    let secret = |id: &str, name: &str| {
        crate::secrets_view::ProjectSecretView::from(vw_keys::ProjectSecret {
            id: id.into(),
            name: name.into(),
            kind: "secret",
            fields: vec!["value".into()],
            own: false,
            source_origin: None,
            label: None,
            updated_ms: 0,
        })
    };
    let login = crate::secrets_view::LoginView::from(vw_keys::Login {
        id: "vibe-work-login-0123456789abcdef".into(),
        name: "Example".into(),
        url: "https://example.com".into(),
        origin: "https://example.com".into(),
        host: "example.com".into(),
        username: value[..20].into(),
        has_password: true,
        own: true,
        updated_ms: 0,
    });
    let mut result = crate::SecretsResult::List {
        unlocked: true,
        agent_access_locked: false,
        // An imported id that is the first 20 characters of the value, a name with a part of it, an ordinary row.
        secrets: vec![
            secret(&value[..20], "Imported"),
            secret(
                "vibe-work-secret-0123456789abcdef",
                &format!("key {}", &value[4..16]),
            ),
            secret("vibe-work-secret-fedcba9876543210", "GitHub token"),
        ],
        uses: Vec::new(),
        server_grants: Vec::new(),
        logins: vec![login],
        fill_grants: Vec::new(),
        project_note: None,
    };
    crate::title_guard::withhold_listing(shared, &mut result);
    let crate::SecretsResult::List {
        secrets, logins, ..
    } = &result
    else {
        panic!("a list");
    };
    assert_eq!(secrets[0].id, "[secret withheld]");
    assert_eq!(secrets[0].marker, None);
    assert_eq!(secrets[0].name, "Imported");
    assert_eq!(secrets[1].name, "key [secret withheld]");
    assert_eq!(secrets[2].name, "GitHub token");
    assert_eq!(secrets[2].id, "vibe-work-secret-fedcba9876543210");
    assert_eq!(logins[0].username, "[secret withheld]");
    let text = serde_json::to_string(&result).unwrap();
    assert!(
        !text.contains(&value[..8]) && !text.contains(&value[4..16]),
        "{text}"
    );
    f.finish().await;
}

fn plain_secret(id: &str, name: &str) -> crate::secrets_view::ProjectSecretView {
    crate::secrets_view::ProjectSecretView::from(vw_keys::ProjectSecret {
        id: id.into(),
        name: name.into(),
        kind: "secret",
        fields: vec!["value".into()],
        own: false,
        source_origin: None,
        label: None,
        updated_ms: 0,
    })
}

fn plain_login(name: &str) -> crate::secrets_view::LoginView {
    crate::secrets_view::LoginView::from(vw_keys::Login {
        id: "vibe-work-login-0123456789abcdef".into(),
        name: name.into(),
        url: "https://example.com".into(),
        origin: "https://example.com".into(),
        host: "example.com".into(),
        username: "person".into(),
        has_password: true,
        own: true,
        updated_ms: 0,
    })
}

/// PREDICT: fails before the fix: `fill_grants` and `uses` were skipped by a `..` pattern, and the results of a store
/// were not guarded, so a login name or a program holding part of a value reached the Debug API client.
#[tokio::test]
async fn a_debug_api_result_guards_fill_grants_uses_and_what_a_store_echoes() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "Zr8Lm2Qa6Wc4Ye1Ux7Is3Ov9Pk5";
    know(shared, value);
    let part = &value[3..17];
    let mut list = crate::SecretsResult::List {
        unlocked: true,
        agent_access_locked: false,
        secrets: Vec::new(),
        uses: vec![crate::secrets_view::SecretUseView {
            at_ms: 1,
            session: format!("chat {part}"),
            project: format!("/work/{part}"),
            program: format!("run {part}"),
            bindings: vec![format!("TOKEN={part}"), "PLAIN".into()],
            decision: "allowed".into(),
        }],
        server_grants: Vec::new(),
        logins: Vec::new(),
        fill_grants: vec![crate::secrets_view::FillGrantView {
            id: format!("grant-{part}"),
            login_id: part.into(),
            login_name: format!("Login {part}"),
            origin: format!("https://{part}.example"),
            granted_ms: 1,
            uses: 0,
            last_used_ms: None,
        }],
        project_note: None,
    };
    crate::title_guard::withhold_listing(shared, &mut list);
    let text = serde_json::to_string(&list).unwrap();
    assert!(!text.contains(part), "{text}");
    assert!(text.contains("PLAIN") && text.contains("allowed"), "{text}");

    let mut stored = crate::SecretsResult::Stored {
        secret: plain_secret(&value[..20], &format!("name {part}")),
        replaced: false,
    };
    crate::title_guard::withhold_listing(shared, &mut stored);
    let mut login = crate::SecretsResult::LoginStored {
        login: plain_login(&format!("Site {part}")),
        replaced: true,
    };
    crate::title_guard::withhold_listing(shared, &mut login);
    for result in [&stored, &login] {
        let text = serde_json::to_string(result).unwrap();
        assert!(
            !text.contains(part) && !text.contains(&value[..8]),
            "{text}"
        );
    }
    f.finish().await;
}
