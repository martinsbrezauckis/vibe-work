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

#[test]
fn a_title_names_the_whole_vault_value_in_an_overlapping_span() {
    let short = "tK9pY2nR5mQ8";
    let long = "tK9pY2nR5mQ8v7c4Wx9Dg65T";
    let crossing = "2P8N4Wx9Dg65T!T5U0";
    let kind = vw_secrets::SecretKind::VaultValue;
    let entries = [
        ("vibe-work-secret-241dce7b02165283", short),
        ("vibe-work-secret-78ea00d39f6274af", long),
        ("vibe-work-secret-343294bf0f8e71da", crossing),
    ];
    let marker = |index: usize| {
        format!(
            "[secret withheld: {}]",
            vw_secrets::entry_marker(kind, entries[index].0)
        )
    };
    for (id, value) in entries {
        vw_secrets::register_named(kind, id, value);
    }

    for order in [[0, 1, 2], [2, 1, 0]] {
        let guard = TitleGuard::default();
        *guard.values.write().unwrap() = order
            .map(|index| {
                let (id, value) = entries[index];
                VaultScanSecret {
                    id: id.into(),
                    name: "Synthetic title test value".into(),
                    login_id: None,
                    modified_ms: 0,
                    website_password: false,
                    value: SecretString::exact(value),
                }
            })
            .into();
        for (text, expected) in [
            (format!("Review {short} now"), marker(0)),
            (format!("Review {long} now"), marker(1)),
            (format!("Review {crossing} now"), marker(2)),
            (format!("Review {long}!T5U now"), marker(1)),
            (
                "Review tK9pY2n now".to_owned(),
                "[secret withheld]".to_owned(),
            ),
            (
                format!("Review {short}{crossing} now"),
                "[secret withheld]".to_owned(),
            ),
        ] {
            assert_eq!(
                guard.withheld(&text, true).as_deref(),
                Some(format!("Review {expected} now").as_str())
            );
            assert_eq!(
                guard.withheld(&text, false).as_deref(),
                Some("Review [secret withheld] now")
            );
        }
        assert_eq!(guard.withheld("", true), None);
        assert_eq!(guard.withheld("Review the plan", true), None);
    }
}

#[tokio::test]
async fn rendered_title_checks_a_plain_numbered_marker() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "vN7kX4rP9zC2bY6zJ3sL";
    let number = know_numbered(shared, "vibe-work-secret-993ccf44281cfde4", value);
    let other = format!("{number}mP8Xr4Vc7Jq2Yh6");
    know_numbered(shared, "vibe-work-secret-ef70c012a397d62a", &other);
    assert_admitted(shared);
    let title = format!("Review {value} now");
    assert_withheld_surfaces(shared, &title, "Review [secret withheld] now", &other);
    f.finish().await;
}

#[tokio::test]
async fn rendered_title_checks_a_numbered_marker_for_an_overlapping_value() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "wS5rB2mY8zJ4pN7xA6qD";
    let number = know_numbered(shared, "vibe-work-secret-454e0df926498aa0", value);
    let longer = format!("{value}nC8Lq9T2qG7x");
    know(shared, &longer);
    let other = format!("{number}jF2gN8dZ4Uw3Bm9");
    know_numbered(shared, "vibe-work-secret-504bb163a9e3f427", &other);
    assert_admitted(shared);
    let title = format!("Review {value} now");
    assert_withheld_surfaces(shared, &title, "Review [secret withheld] now", &other);
    f.finish().await;
}

#[tokio::test]
async fn rendered_title_checks_the_marker_boundary_and_keeps_other_numbers() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "mE6rT7qW4jS8hG3vA2cX";
    let number = know_numbered(shared, "vibe-work-secret-86545db0917b739d", value);
    let other = format!("{}]Aq7vDM4r8!xW2pS5cH", &number[number.len() - 2..]);
    know(shared, &other);
    let independent = "kY8bZ3sD6wH7pT4gN2uQ";
    let independent_number =
        know_numbered(shared, "vibe-work-secret-57c3208e6e9a874f", independent);
    assert_admitted(shared);
    let title = format!("Review {value}Aq7 and {independent} now");
    let expected =
        format!("Review [secret withheld]Aq7 and [secret withheld: {independent_number}] now");
    assert_withheld_surfaces(shared, &title, &expected, &other);
    f.finish().await;
}

#[tokio::test]
async fn rendered_title_keeps_the_fixed_generic_marker_even_when_a_value_holds_its_words() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "dH8zS4xB2gK7qL9mN3cR";
    know(shared, value);
    know(shared, "secret withheldQ8sD4gK9vZ3mP2");
    assert_admitted(shared);
    let title = format!("Review {value} now");
    assert_eq!(
        withhold_title(shared, &title),
        "Review [secret withheld] now"
    );
    assert_eq!(
        withhold_text(shared, &title),
        "Review [secret withheld] now"
    );
    f.finish().await;
}

#[tokio::test]
async fn rendered_title_keeps_one_number_for_identical_values_and_ignores_short_values() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "pU7xD4aK2vR8wC5nM9hG";
    know_numbered(shared, "vibe-work-secret-df5410d0abfe137c", value);
    let kind = vw_secrets::SecretKind::VaultValue;
    let first = "vibe-work-secret-268de7b7f43243d6";
    vw_secrets::register_named(kind, first, value);
    let number = vw_secrets::entry_marker(kind, first);
    let short = &number[number.len() - 5..];
    know(shared, short);
    let title = format!("{value} {short} {value}");
    let expected = format!("[secret withheld: {number}] {short} [secret withheld: {number}]");
    assert_eq!(withhold_title(shared, &title), expected);
    assert_eq!(withhold_title(shared, short), short);
    assert_eq!(withhold_title(shared, ""), "");
    f.finish().await;
}

fn know_numbered(shared: &Shared, id: &str, value: &str) -> String {
    let kind = vw_secrets::SecretKind::VaultValue;
    vw_secrets::register_named(kind, id, value);
    know(shared, value);
    vw_secrets::entry_marker(kind, id)
}

fn assert_admitted(shared: &Shared) {
    let mut known = shared.titles.values.write().unwrap();
    let (admitted, skipped) = crate::secret_scan_worker::filter_inputs(std::mem::take(&mut *known));
    assert_eq!(skipped, 0);
    *known = admitted;
}

fn assert_withheld_surfaces(shared: &Shared, source: &str, expected: &str, other: &str) {
    let mut rename = json!({"title":source});
    withhold_rename(shared, "session/rename", &mut rename);
    let mut forwarded = json!({"rows":[{"title":source,"preview":source}],"patch":[
        {"path":"/session/title","value":source}, {"path":"/session/preview","value":source},
        {"path":"/session/id","value":"other field"}
    ]});
    withhold_in(shared, &mut forwarded);
    let direct = withhold_title(shared, source);
    let chars: Vec<_> = other.chars().collect();
    for output in [
        direct.as_str(),
        rename["title"].as_str().unwrap(),
        forwarded["rows"][0]["title"].as_str().unwrap(),
        forwarded["rows"][0]["preview"].as_str().unwrap(),
        forwarded["patch"][0]["value"].as_str().unwrap(),
        forwarded["patch"][1]["value"].as_str().unwrap(),
    ] {
        assert_eq!(output, expected);
        assert!(
            chars
                .windows(6)
                .all(|part| !output.contains(&part.iter().collect::<String>()))
        );
    }
    assert_eq!(forwarded["patch"][2]["value"], "other field");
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

/// PREDICT (before the fix): a listing withholds every part of six or more characters that a stored value shares with
/// a text field, so a value that holds "-secret-" shows the id of an item the app made as "[secret withheld]" and the
/// agent cannot use the id it was given (the gate rows dv1, and the ids in fill grants). A name stays guarded, the
/// app's own item's too (a person or an agent chose it); an imported item's id that shares such a part stays
/// withheld, and so does the value in whole.
#[tokio::test]
async fn a_debug_api_listing_keeps_the_ids_of_items_the_app_made() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    // The values of the failing gate rows: one shares "-secret-" with every id the app makes, one a word with a name.
    let value = "dv1-scope-secret-Stationery-4c2e9a";
    let password = "Vf1-app-Fixture-Pass-42";
    know(shared, value);
    know(shared, password);
    // Items made the way the app makes them, read through the vault code that registers what it reads.
    let secret_id = vw_vault::project_secret::new_id();
    let secret_item = vw_vault::project_secret::resource(
        &secret_id,
        "Stationery deploy token",
        &SecretString::exact(value),
        None,
        None,
        None,
        1,
    )
    .to_item()
    .unwrap();
    assert!(vw_vault::project_secret::value_of(&secret_item, None).is_some());
    let login_id = vw_vault::login::new_id();
    let login_item = vw_vault::login::item(
        &login_id,
        &vw_vault::login::NewLogin {
            name: "Fixture app",
            url: "https://example.com",
            username: "person",
            password: &SecretString::exact(password),
        },
        None,
        1,
    )
    .unwrap();
    assert!(vw_vault::login::password_of(&login_item).is_some());
    let own_secret = |id: &str, name: &str| {
        let mut view = plain_secret(id, name);
        view.own = true;
        view
    };
    let mut result = crate::SecretsResult::List {
        unlocked: true,
        agent_access_locked: false,
        secrets: vec![
            own_secret(&secret_id, "Stationery deploy token"),
            // An imported item: its id and name carry parts of the value, and nobody vouches for them.
            own_secret("imported-Stationery-77", "Imported Stationery"),
        ],
        uses: Vec::new(),
        server_grants: Vec::new(),
        logins: vec![plain_login_as(&login_id, "Fixture app")],
        fill_grants: vec![crate::secrets_view::FillGrantView {
            id: "grant-1".into(),
            login_id: login_id.clone(),
            login_name: "Fixture app".into(),
            origin: "https://example.com".into(),
            granted_ms: 1,
            uses: 0,
            last_used_ms: None,
        }],
        project_note: None,
    };
    crate::title_guard::withhold_listing(shared, &mut result);
    let crate::SecretsResult::List {
        secrets,
        logins,
        fill_grants,
        ..
    } = &result
    else {
        panic!("a list");
    };
    assert_eq!(secrets[0].id, secret_id);
    assert_eq!(secrets[0].name, "[secret withheld] deploy token");
    assert_eq!(secrets[1].id, "imported[secret withheld]77");
    assert_eq!(secrets[1].name, "Imported [secret withheld]");
    assert_eq!(logins[0].id, login_id);
    assert_eq!(logins[0].name, "[secret withheld] app");
    assert_eq!(fill_grants[0].login_id, login_id);
    assert_eq!(fill_grants[0].login_name, "[secret withheld] app");
    // Only the parts moved: the values themselves are in none of it.
    let text = serde_json::to_string(&result).unwrap();
    assert!(!text.contains(value) && !text.contains(password), "{text}");
    f.finish().await;
}

fn plain_login_as(id: &str, name: &str) -> crate::secrets_view::LoginView {
    crate::secrets_view::LoginView::from(vw_keys::Login {
        id: id.into(),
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

/// The words the listing itself uses for a kind are withheld like any text when a stored value holds them: a value
/// with "secret" in it turned the kind "secret" of every secret into "[secret withheld]", and a value holding
/// "developerCredential" did the same to that kind. The kind field handles its two fixed words on its own.
#[tokio::test]
async fn a_debug_api_listing_keeps_its_own_kind_words() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "my-secret-token-Zk3qL9w2";
    know(shared, value);
    know(shared, "x-developerCredential-x-Hq7");
    let row = |kind: &'static str| {
        crate::secrets_view::ProjectSecretView::from(vw_keys::ProjectSecret {
            id: "imported-id".into(),
            name: "Imported".into(),
            kind,
            fields: vec!["value".into()],
            own: false,
            source_origin: None,
            label: None,
            updated_ms: 0,
        })
    };
    let mut result = crate::SecretsResult::List {
        unlocked: true,
        agent_access_locked: false,
        secrets: vec![row("secret"), row("developerCredential")],
        uses: Vec::new(),
        server_grants: Vec::new(),
        logins: Vec::new(),
        fill_grants: Vec::new(),
        project_note: None,
    };
    crate::title_guard::withhold_listing(shared, &mut result);
    let crate::SecretsResult::List { secrets, .. } = &result else {
        panic!("a list");
    };
    assert_eq!(secrets[0].kind, "secret");
    assert_eq!(secrets[1].kind, "developerCredential");
    f.finish().await;
}

/// PREDICT (before the fix): the app's own ids and the listing's kind words were sheltered as substrings anywhere in a
/// listing, so an id repeated in a name, a program or an origin, and the word "secret" in a name, kept the part of a
/// value they hold. An id is sheltered only as a whole id field, the kind only as a kind field.
#[tokio::test]
async fn a_debug_api_listing_shelters_an_id_only_as_an_id_field_and_a_kind_only_as_the_kind() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "dv1-scope-secret-Stationery-4c2e9a";
    know(shared, value);
    let id = vw_vault::project_secret::new_id();
    let item = vw_vault::project_secret::resource(
        &id,
        "Deploy key",
        &SecretString::exact(value),
        None,
        None,
        None,
        1,
    )
    .to_item()
    .unwrap();
    assert!(vw_vault::project_secret::value_of(&item, None).is_some());
    let mut named = plain_secret(&id, &format!("copy of {id}"));
    named.own = true;
    let mut word = plain_secret("imported-id", "my secret box");
    word.own = false;
    let mut result = crate::SecretsResult::List {
        unlocked: true,
        agent_access_locked: false,
        secrets: vec![named, word],
        uses: vec![crate::secrets_view::SecretUseView {
            at_ms: 1,
            session: "chat".into(),
            project: "/work".into(),
            program: format!("run {id}"),
            bindings: vec![format!("TOKEN={id}")],
            decision: "allowed".into(),
        }],
        server_grants: Vec::new(),
        logins: Vec::new(),
        fill_grants: vec![crate::secrets_view::FillGrantView {
            id: "grant-1".into(),
            login_id: id.clone(),
            login_name: "Site".into(),
            origin: format!("https://{id}.example"),
            granted_ms: 1,
            uses: 0,
            last_used_ms: None,
        }],
        project_note: None,
    };
    crate::title_guard::withhold_listing(shared, &mut result);
    let crate::SecretsResult::List {
        secrets,
        uses,
        fill_grants,
        ..
    } = &result
    else {
        panic!("a list");
    };
    // The id as an id field, and the kind as the kind field, are untouched.
    assert_eq!(secrets[0].id, id);
    assert_eq!(secrets[0].kind, "secret");
    assert_eq!(fill_grants[0].login_id, id);
    // The same id inside other fields, and the word "secret" in a name, are ordinary text.
    let hex = id.rsplit('-').next().unwrap();
    let mangled = format!("vibe-work[secret withheld]{hex}");
    assert_eq!(secrets[0].name, format!("copy of {mangled}"));
    assert_eq!(secrets[1].name, "my [secret withheld] box");
    assert_eq!(uses[0].program, format!("run {mangled}"));
    assert_eq!(uses[0].bindings[0], format!("TOKEN={mangled}"));
    assert_eq!(fill_grants[0].origin, format!("https://{mangled}.example"));
    f.finish().await;
}

/// PREDICT (before the fix): an imported item can carry an app-shaped id and the app's own stamp, which nobody
/// signs. Its id was shown raw in every id field as an app id, with the six-character piece of another stored
/// value it holds. Such an id is guarded as text, the same in each id field and wherever it is repeated.
#[tokio::test]
async fn a_forged_app_id_that_holds_a_piece_of_a_value_is_guarded_in_every_field() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let value = "token-4c2e9a-vault-9f31";
    know(shared, value);
    let holder = vw_vault::project_secret::new_id();
    let holder_item = vw_vault::project_secret::resource(
        &holder,
        "Holder",
        &SecretString::exact(value),
        None,
        None,
        None,
        1,
    )
    .to_item()
    .unwrap();
    assert!(vw_vault::project_secret::value_of(&holder_item, None).is_some());
    // The imported item: an app-shaped id, the app's stamp, and six characters of the value in the random part.
    let forged = "vibe-work-secret-4c2e9a0123456789";
    let forged_item = vw_vault::project_secret::resource(
        forged,
        "Imported",
        &SecretString::exact("fictional imported value 0012"),
        None,
        None,
        None,
        1,
    )
    .to_item()
    .unwrap();
    assert!(vw_vault::project_secret::value_of(&forged_item, None).is_some());
    let mut forged_row = plain_secret(forged, &format!("copy of {forged}"));
    forged_row.own = true;
    let mut holder_row = plain_secret(&holder, "Holder");
    holder_row.own = true;
    let mut result = crate::SecretsResult::List {
        unlocked: true,
        agent_access_locked: false,
        secrets: vec![forged_row, holder_row],
        uses: Vec::new(),
        server_grants: Vec::new(),
        logins: vec![plain_login_as(forged, "Site")],
        fill_grants: vec![crate::secrets_view::FillGrantView {
            id: "grant-1".into(),
            login_id: forged.into(),
            login_name: "Site".into(),
            origin: format!("https://{forged}.example"),
            granted_ms: 1,
            uses: 0,
            last_used_ms: None,
        }],
        project_note: None,
    };
    crate::title_guard::withhold_listing(shared, &mut result);
    let text = serde_json::to_string(&result).unwrap();
    assert!(
        !text.contains("4c2e9a"),
        "a piece of the value is in the listing: {text}"
    );
    let crate::SecretsResult::List {
        secrets,
        logins,
        fill_grants,
        ..
    } = &result
    else {
        panic!("a list");
    };
    // The same text in every field, the id fields and the name alike; a minted id is still readable.
    let guarded = "vibe-work-secret[secret withheld]0123456789";
    assert_eq!(secrets[0].id, guarded);
    assert_eq!(secrets[0].name, format!("copy of {guarded}"));
    assert_eq!(logins[0].id, guarded);
    assert_eq!(fill_grants[0].login_id, guarded);
    assert_eq!(secrets[1].id, holder);
    f.finish().await;
}
