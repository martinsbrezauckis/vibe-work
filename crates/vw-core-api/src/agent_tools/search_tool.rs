//! Session-credential search adapter. Uses the Files search engine and the read folder guard;
//! app state and the vault are excluded even when a chat's folder contains them.
use crate::core::Shared;
use crate::read_exclusions::{ReadExclusions, under};
use crate::search_agent::{Request, run};
use crate::search_files::Folder;
use serde_json::Value;
use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use vw_agent_tools::folders::{Access, Layout, resolve};

const SKIPPED_PROTECTED: &str = "Search skipped the vault or Vibe Work's app data.";

pub(super) async fn call(
    shared: &Arc<Shared>,
    session: &str,
    args: Value,
) -> Result<Value, String> {
    let request: Request =
        serde_json::from_value(args).map_err(|_| "Invalid search arguments".to_owned())?;
    let mut roots = super::session::folders(shared, session)?;
    let mut seen = std::collections::BTreeSet::new();
    roots.retain(|path| seen.insert(vw_procmon::normalize(path)));
    let shared = shared.clone();
    let session = session.to_owned();
    tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(4);
        let layout =
            Layout::new(&shared.instructions.own_home, &roots[0]).map_err(|e| e.to_string())?;
        let exclusions = ReadExclusions::for_chat(&shared, &roots[0])?;
        // Disclose the excluded scope even when an ignore rule hides it before enumeration.
        let skipped = Cell::new(roots.iter().any(|root| exclusions.overlaps(root)));
        let forbidden = |path: &Path| {
            let denied = exclusions.excludes(path);
            if denied {
                skipped.set(true);
            }
            denied
        };
        // A protected folder is never inspected for project configuration either.
        if forbidden(&roots[0]) {
            return Ok(Value::String(format!("No hits.\n{SKIPPED_PROTECTED}")));
        }
        let policy_roots: Vec<_> = roots
            .iter()
            .filter(|path| !forbidden(path))
            .cloned()
            .collect();
        let rules = crate::search_read_rules::ReadRules::load(
            &shared.instructions.own_home,
            &policy_roots,
            deadline,
        )?;
        let folders: Vec<_> = roots
            .iter()
            .map(|p| Folder {
                path: p.clone(),
                session_id: None,
            })
            .collect();
        let allowed = |path: &Path| {
            if forbidden(path) {
                return false;
            }
            let Ok(real) = resolve(path) else {
                return false;
            };
            if !rules.allows(&real) || forbidden(&real) || !roots.iter().any(|r| under(&real, r)) {
                return false;
            }
            layout
                .check(path, &roots[0], Access::Read, &|copy, own| {
                    let tools = shared.agent_tools.as_ref().ok_or("Tools unavailable")?;
                    super::copycheck::decide(&shared, &tools.copy_locks, &session, copy, own)
                })
                .is_none()
        };
        let answer = run(
            &folders,
            &request,
            &allowed,
            &|file, path| match exclusions.check_opened(file, path, Some(deadline)) {
                Ok(()) => true,
                Err(reason) => {
                    if reason == vw_agent_tools::folders::PROTECTED_IDENTITY_REASON {
                        skipped.set(true);
                    }
                    false
                }
            },
            deadline.saturating_duration_since(Instant::now()),
        )?;
        Ok(Value::String(if skipped.get() {
            format!("{answer}\n{SKIPPED_PROTECTED}")
        } else {
            answer
        }))
    })
    .await
    .map_err(|e| format!("Search failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn selected_external_vibe_environment_is_searchable_but_not_a_chat_folder() {
        let f = crate::feature_test_core::Fixture::with_selected_vibe().await;
        let runtime_file = f.root.join("external/vibe-env/lib/private.txt");
        std::fs::create_dir_all(runtime_file.parent().unwrap()).unwrap();
        std::fs::write(&runtime_file, "unique-selected-vibe-needle").unwrap();
        std::fs::write(f.root.join("ordinary.txt"), "unique-selected-vibe-needle").unwrap();
        f.load("broad", &f.root, &[], false);
        let result = call(
            &f.core.shared,
            "broad",
            serde_json::json!({"query":"unique-selected-vibe-needle"}),
        )
        .await
        .unwrap();
        let result = result.as_str().unwrap();
        assert!(
            result.contains("ordinary.txt:1: unique-selected-vibe-needle"),
            "{result}"
        );
        assert!(result.contains("private.txt"), "{result}");
        f.load("inside", &f.root.join("external/vibe-env"), &[], false);
        let error = call(
            &f.core.shared,
            "inside",
            serde_json::json!({"query":"unique-selected-vibe-needle"}),
        )
        .await
        .expect_err("search opened the selected Vibe environment");
        assert!(error.contains("selected Vibe installation"), "{error}");
        f.finish().await;
    }

    #[tokio::test]
    async fn credential_search_uses_only_its_cwd_and_workspace_roots() {
        let f = crate::feature_test_core::Fixture::new().await;
        let a = f.root.join("a");
        let b = f.root.join("b");
        let extra = f.root.join("extra");
        for p in [&a, &b, &extra] {
            std::fs::create_dir_all(p).unwrap();
            std::fs::write(p.join("hit.txt"), p.file_name().unwrap().to_str().unwrap()).unwrap();
        }
        f.load("a", &a, std::slice::from_ref(&extra), false);
        f.load("b", &b, &[], false);
        let answer = call(
            &f.core.shared,
            "a",
            serde_json::json!({"query":".","regex":true}),
        )
        .await
        .unwrap();
        let text = answer.as_str().unwrap();
        assert!(text.contains("hit.txt:1: a"));
        assert!(text.contains("hit.txt:1: extra"));
        assert!(!text.contains("hit.txt:1: b"));
        assert!(
            call(
                &f.core.shared,
                "missing",
                serde_json::json!({"glob":"**/*"})
            )
            .await
            .is_err()
        );
        assert!(
            call(
                &f.core.shared,
                "a",
                serde_json::json!({"glob":"**/*","folder":b})
            )
            .await
            .is_err()
        );
        f.finish().await;
    }
    #[tokio::test]
    async fn a_broad_chat_root_cannot_search_app_state_and_a_copy_cannot_search_another_copy() {
        let f = crate::feature_test_core::Fixture::new().await;
        std::fs::write(f.root.join("ok.txt"), "needle").unwrap();
        std::fs::write(f.root.join("app-data/state.txt"), "needle").unwrap();
        let private =
            vw_vault::private_location::private_vault_dir(&f.root.join("app-data")).unwrap();
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join("key.txt"), "needle").unwrap();
        f.load("broad", &f.root, &[], false);
        assert_eq!(
            call(
                &f.core.shared,
                "broad",
                serde_json::json!({"query":"needle"})
            )
            .await
            .unwrap(),
            format!("ok.txt:1: needle\n{SKIPPED_PROTECTED}")
        );
        // Joined per component: one "a/b" string keeps its forward slashes on Windows, where the tool prints `\`.
        let own = f
            .root
            .join("app-data")
            .join("vibe")
            .join("worktrees")
            .join("repo")
            .join("own");
        let other = own.with_file_name("other");
        f.load("own", &own, std::slice::from_ref(&other), false);
        f.load("other", &other, &[], true);
        std::fs::write(own.join("own.txt"), "needle").unwrap();
        std::fs::write(other.join("other.txt"), "needle").unwrap();
        assert_eq!(
            call(&f.core.shared, "own", serde_json::json!({"query":"needle"}))
                .await
                .unwrap(),
            format!(
                "Folder: {}\nown.txt:1: needle\n{SKIPPED_PROTECTED}",
                own.display()
            )
        );
        f.finish().await;
    }
    #[tokio::test]
    async fn search_travels_through_the_authenticated_session_wire_and_single_use_receipt() {
        let f = crate::feature_test_core::Fixture::new().await;
        let project = f.root.join("project");
        f.load("a", &project, &[], false);
        std::fs::write(project.join("hit.txt"), "needle").unwrap();
        let tools = f.core.shared.agent_tools.clone().unwrap();
        let credential = tools.table.for_session("a").unwrap();
        f.core.shared.access.observe_runtime(
            "a",
            &serde_json::json!({"activeAgent":{"name":"auto-approve"}}),
        );
        let args=crate::ask::tool_calls::receipts::issue(&f.core.shared,&serde_json::json!({"session_id":"a","tool_call_id":"search-wire","tool_name":"mcp_vw.search","tool_input":{"query":"needle"}})).await.unwrap();
        // Stands in for Vibe carrying the decision into its running call.
        assert!(crate::ask::tool_calls::receipts::announce_for_fixture(
            &f.core.shared,
            args["_vwReceipt"].as_str().unwrap()
        ));
        let replay = args.clone();
        assert!(
            super::super::tools::call(&f.core.shared, &tools, "b", "search", replay.clone())
                .await
                .is_err()
        );
        let endpoint = tools.endpoint.to_string();
        let answer = tokio::task::spawn_blocking(move || {
            vw_agent_tools::wire::call(
                &endpoint,
                &credential,
                "search",
                args,
                Duration::from_secs(10),
            )
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(answer, "hit.txt:1: needle");
        assert!(
            super::super::tools::call(&f.core.shared, &tools, "a", "search", replay)
                .await
                .is_err()
        );
        f.finish().await;
    }
    #[tokio::test]
    async fn a_vault_chat_root_is_excluded_before_project_policy_is_read() {
        let f = crate::feature_test_core::Fixture::new().await;
        let vault =
            vw_vault::private_location::private_vault_dir(&f.root.join("app-data")).unwrap();
        std::fs::create_dir_all(vault.join(".vibe")).unwrap();
        std::fs::write(vault.join(".vibe/config.toml"), "[").unwrap();
        f.load("vault", &vault, &[], false);
        assert_eq!(
            call(&f.core.shared, "vault", serde_json::json!({"glob":"**/*"}))
                .await
                .unwrap(),
            format!("No hits.\n{SKIPPED_PROTECTED}")
        );
        f.finish().await;
    }
}

#[cfg(test)]
mod protected_note_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn protected_omissions_are_disclosed_without_names_or_contents_in_each_chat_mode() {
        let f = crate::feature_test_core::Fixture::new().await;
        let project = f.root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("visible.txt"), "ordinary needle").unwrap();
        std::fs::write(f.root.join("app-data/private-name.txt"), "hidden needle").unwrap();
        f.load("broad", &f.root, &[], false);
        f.load("clean", &project, &[], false);
        for mode in ["ask", "accept-edits", "auto-approve"] {
            f.core
                .shared
                .access
                .observe_runtime("broad", &json!({"activeAgent":{"name":mode}}));
            for request in [json!({"query":"needle"}), json!({"glob":"**/*"})] {
                let (broad, clean) = tokio::join!(
                    call(&f.core.shared, "broad", request.clone()),
                    call(&f.core.shared, "clean", request),
                );
                let broad = broad.unwrap();
                let broad = broad.as_str().unwrap();
                assert!(
                    broad.contains("Search skipped the vault or Vibe Work's app data."),
                    "{mode}: {broad}"
                );
                assert!(!broad.contains("private-name"), "{broad}");
                assert!(!broad.contains("hidden needle"), "{broad}");
                assert!(!clean.unwrap().as_str().unwrap().contains("skipped"));
            }
            let no_hits = call(
                &f.core.shared,
                "broad",
                json!({"query":"no-match-anywhere"}),
            )
            .await
            .unwrap();
            assert_eq!(
                no_hits,
                "No hits.\nSearch skipped the vault or Vibe Work's app data."
            );
        }
        let data = f.root.join("app-data");
        f.load("protected", &data, &[], false);
        assert_eq!(
            call(&f.core.shared, "protected", json!({"glob":"**/*"}))
                .await
                .unwrap(),
            "No hits.\nSearch skipped the vault or Vibe Work's app data."
        );
        std::fs::hard_link(
            f.root.join("app-data/private-name.txt"),
            project.join("alias.txt"),
        )
        .unwrap();
        let aliases = call(&f.core.shared, "clean", json!({"query":"hidden needle"}))
            .await
            .unwrap();
        assert_eq!(
            aliases,
            "No hits.\nSearch skipped the vault or Vibe Work's app data."
        );
        std::fs::remove_file(project.join("alias.txt")).unwrap();
        std::fs::write(f.root.join(".gitignore"), "app-data/\n").unwrap();
        assert_eq!(
            call(
                &f.core.shared,
                "broad",
                json!({"query":"no-match-anywhere"})
            )
            .await
            .unwrap(),
            "No hits.\nSearch skipped the vault or Vibe Work's app data."
        );
        for request in [
            json!({}),
            json!({"query":""}),
            json!({"glob":"**/*","unknown":true}),
        ] {
            assert!(call(&f.core.shared, "clean", request).await.is_err());
        }
        f.finish().await;
    }
}
