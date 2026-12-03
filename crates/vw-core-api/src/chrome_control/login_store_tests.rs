//! The refusal text of a Chrome or Edge sign-in below Full access that reaches an extension without the target check:
//! the existing update sentence, or, while the signed support manifest says the new extension is not published yet,
//! the sentence that tells the agent to have the person sign in.
use super::*;

async fn core_with_store(
    name: &str,
    store: Option<vw_vibe_install::ExtensionStore>,
) -> crate::Core {
    let core = crate::offline_core::start_with(name, |config, dir| {
        config.chrome_control.package = Some(dir.join("chrome-package"));
        config.agent_tools = Some(crate::AgentToolsConfig::new(
            dir.join("tools"),
            dir.join("data"),
            None,
        ));
        if store.is_some() {
            let root = dir.join("install");
            vw_vibe_install::extension_store::save(&root, store).unwrap();
            config.vibe_install = Some(vw_vibe_install::VibeInstaller::new(
                vw_vibe_install::InstallerConfig {
                    root,
                    sources: vw_vibe_install::Sources::pinned(&vw_vibe_install::this_target()),
                    parent_env: Vec::new(),
                    extra_env: Vec::new(),
                    discovery: vw_supervisor::Discovery {
                        explicit: None,
                        path_var: None,
                        home: None,
                    },
                    limits: vw_vibe_install::Limits::default(),
                },
            ));
        }
    })
    .await;
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"s"},"history":[],"turns":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    core.shared
        .chrome_control
        .tasks
        .lock()
        .unwrap()
        .insert("t".into(), "s".into());
    core
}

#[tokio::test]
async fn the_refusal_names_a_pending_update_only_while_the_store_is_in_review() {
    let states = [
        ("review", Some(vw_vibe_install::ExtensionStore::Review)),
        (
            "available",
            Some(vw_vibe_install::ExtensionStore::Available),
        ),
        ("unknown", None),
    ];
    let mut failures = Vec::new();
    for (state, store) in states {
        let core = core_with_store(&format!("login-store-{state}"), store).await;
        let capabilities: super::super::super::test_support::Capabilities =
            Arc::new(Mutex::new(vec!["fields.protected.v1"]));
        let seen = super::super::super::test_support::answering_with_extension(
            &core.shared,
            capabilities,
            vault_required,
        );
        set_mode(&core.shared, "accept-edits");
        for profile in profiles()
            .into_iter()
            .filter(|profile| profile.starts_with("chrome:") || profile.starts_with("edge:"))
        {
            select_profile(&core.shared, profile);
            let browser = super::super::super::agent_browser::Browser::from_profile(profile);
            let name = browser.short_name();
            let extension = vw_vocabulary::label("workNames", "chromeExtension");
            let wanted = if state == "review" {
                format!(
                    "The {name} extension needs an update that is not published yet. Ask the user to sign in themselves for now. Sign-in from this access mode works after {extension} updates in {name}."
                )
            } else {
                format!(
                    "The {name} extension needs an update. Ask the user to update {extension} in {name} before trying again."
                )
            };
            let answer = prepare(&core.shared, "s", request("auth.fill", true), None)
                .await
                .expect("an old extension is answered, not failed")
                .await
                .expect("the refusal is a result");
            let error = &answer["vwMcpResult"]["structuredContent"]["error"];
            if error["code"] != "EXTENSION_UPDATE_REQUIRED" || error["message"] != wanted.as_str() {
                failures.push(format!("{state} {profile}: {answer}"));
            }
            if !executed(&seen).is_empty() {
                failures.push(format!("{state} {profile}: the helper was sent a call"));
            }
        }
        core.shutdown().await;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
