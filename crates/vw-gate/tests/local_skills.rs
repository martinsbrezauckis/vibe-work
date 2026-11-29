//! Local-skill gate rows; the private gate target exercises each shape and native confirmation.
//! Depends on: public gate classification. Called by: `cargo test -p vw-gate`.

use std::future::Future;

use vw_gate::{Class, DenyReason, OFFERED_INSTALL_METHODS, TRUSTED_SURFACE_METHODS, classify};

struct RecordingConfirmation(std::sync::Arc<std::sync::Mutex<Vec<vw_gate::ConfirmationRequest>>>);

impl vw_gate::Confirmer for RecordingConfirmation {
    fn confirm(
        &self,
        request: &vw_gate::ConfirmationRequest,
    ) -> impl Future<Output = vw_gate::Confirmation> + Send {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request.clone());
        std::future::ready(vw_gate::Confirmation::Approved)
    }
}

struct NoServer;

impl vw_gate::Transport for NoServer {
    fn request(
        &self,
        _method: &str,
        _params: serde_json::Value,
    ) -> impl Future<Output = Result<serde_json::Value, vw_rpc::RpcError>> + Send {
        std::future::ready(Ok(serde_json::json!({})))
    }
}

#[test]
fn window_local_skills_have_narrow_classes_and_delete_is_confirmed() {
    for method in [
        "skills/local/list",
        "skills/local/read",
        "skills/local/write",
        "skills/local/setEnabled",
    ] {
        assert!(
            matches!(classify(method), Some(Class::Privileged(_))),
            "{method}"
        );
        assert!(!TRUSTED_SURFACE_METHODS.contains(&method));
        assert!(!OFFERED_INSTALL_METHODS.contains(&method));
    }
    assert_eq!(classify("skills/local/delete"), Some(Class::Confirmed));
    assert!(!TRUSTED_SURFACE_METHODS.contains(&"skills/local/delete"));
    assert!(!OFFERED_INSTALL_METHODS.contains(&"skills/local/delete"));
    assert_eq!(
        classify("skills/deleteLocal"),
        Some(Class::Denied(DenyReason::NoUserInterface))
    );
}

fn immediate<T>(future: impl Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => return value,
            std::task::Poll::Pending => std::thread::yield_now(),
        }
    }
}

#[test]
fn local_skill_delete_disclosure_names_the_exact_target() {
    let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let gate = vw_gate::Gate::new(
        NoServer,
        RecordingConfirmation(shown.clone()),
        vw_gate::GateConfig::default(),
    );
    let params = serde_json::json!({"name":"my-skill","projectRoot":null});
    let folder = std::env::temp_dir().join("skills").join("my-skill");
    let disclosure = vw_gate::LocalSkillDeleteDisclosure {
        name: "my-skill".to_owned(),
        folder: folder.to_string_lossy().into_owned(),
        other_files: 3,
        linked_target: None,
    };
    let token = immediate(gate.request_local_skill_delete_confirmation(
        &params,
        vw_gate::Requester::Window,
        &disclosure,
    ))
    .unwrap();
    assert_ne!(token.as_str(), "");
    let shown = shown.lock().unwrap();
    assert_eq!(shown.len(), 1);
    assert!(shown[0].summary.contains("Delete the skill “my-skill”?"));
    assert!(shown[0].summary.contains("3 other files"));
    assert!(
        shown[0]
            .summary
            .contains(&vw_gate::dialog_quote(&folder.to_string_lossy()))
    );
}

#[test]
fn local_skill_link_delete_discloses_target_files_stay() {
    let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let gate = vw_gate::Gate::new(
        NoServer,
        RecordingConfirmation(shown.clone()),
        vw_gate::GateConfig::default(),
    );
    let link = std::env::temp_dir().join("skills").join("my-skill");
    let target = std::env::temp_dir()
        .join("external-skills")
        .join("my-skill");
    let disclosure = vw_gate::LocalSkillDeleteDisclosure {
        name: "my-skill".to_owned(),
        folder: link.to_string_lossy().into_owned(),
        other_files: 7,
        linked_target: Some(target.to_string_lossy().into_owned()),
    };
    let params = serde_json::json!({"name":"my-skill","projectRoot":null});
    immediate(gate.request_local_skill_delete_confirmation(
        &params,
        vw_gate::Requester::Window,
        &disclosure,
    ))
    .unwrap();
    let shown = shown.lock().unwrap();
    assert_eq!(shown.len(), 1);
    let summary = &shown[0].summary;
    assert!(summary.contains("Delete the skill “my-skill”?"));
    assert!(summary.contains("only the link"));
    assert!(summary.contains("target files stay"));
    assert!(summary.contains(&vw_gate::dialog_quote(&link.to_string_lossy())));
    assert!(summary.contains(&vw_gate::dialog_quote(&target.to_string_lossy())));
    assert!(!summary.contains("7 other files"));
}

#[test]
fn local_skill_write_refuses_asset_paths_that_vibe_would_trim() {
    let gate = vw_gate::Gate::new(
        NoServer,
        RecordingConfirmation(std::sync::Arc::new(std::sync::Mutex::new(Vec::new()))),
        vw_gate::GateConfig::default(),
    );
    for path in [
        " note.txt",
        "note.txt ",
        "\u{00a0}note.txt",
        "note.txt\u{00a0}",
    ] {
        let assets = serde_json::Map::from_iter([(path.to_owned(), serde_json::json!("keep"))]);
        let params = serde_json::json!({
            "name": "my-skill",
            "description": "When to use it",
            "body": "Work carefully.",
            "assets": assets,
            "projectRoot": null,
        });
        assert!(
            matches!(
                immediate(gate.call("skills/local/write", params, None)),
                Err(vw_gate::GateError::InvalidParams { .. })
            ),
            "Vibe trims asset path {path:?} before writing it"
        );
    }
}

#[test]
fn skill_windows_device_names_and_trailing_entry_aliases_are_refused() {
    let gate = vw_gate::Gate::new(
        NoServer,
        RecordingConfirmation(std::sync::Arc::new(std::sync::Mutex::new(Vec::new()))),
        vw_gate::GateConfig::default(),
    );
    for name in ["con", "prn", "aux", "nul", "com1", "lpt9"] {
        assert!(
            matches!(
                immediate(gate.call(
                    "skills/local/read",
                    serde_json::json!({"name": name, "projectRoot": null}),
                    None,
                )),
                Err(vw_gate::GateError::InvalidParams { .. })
            ),
            "accepted reserved skill folder {name:?}"
        );
    }
    for path in [
        "CON",
        "NUL.txt",
        "a/AUX",
        "COM1.md",
        "LPT9",
        "SKILL.md.",
        "asset.",
        "a./b",
        "a /b",
    ] {
        let assets = serde_json::Map::from_iter([(path.to_owned(), serde_json::json!("keep"))]);
        let params = serde_json::json!({
            "name": "safe-skill",
            "description": "When to use it",
            "body": "Work carefully.",
            "assets": assets,
            "projectRoot": null,
        });
        assert!(
            matches!(
                immediate(gate.call("skills/local/write", params, None)),
                Err(vw_gate::GateError::InvalidParams { .. })
            ),
            "accepted unsafe asset {path:?}"
        );
    }
}
