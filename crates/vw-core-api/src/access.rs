//! The access mode (Vibe approval policy) each session runs with, kept by the core so that a reopened
//! session runs in the mode the user chose.
//!
//! Design: Vibe Work keeps each session's access mode in the core and applies it itself on every
//! reopen. Every resume the core sends names the session's selected profile, and the core then
//! switches the session to the policy it should run in (`session/approvalPolicy/update`, `restore.rs`) and
//! checks Vibe's answer before any command of that session is sent. A reopened session therefore
//! runs with the access mode the user chose; app commands wait for the verified restore. The core
//! opens a channel before a person's command when a restart or idle close detached the chat,
//! so this applies to every attach. Viewing a detached chat only reads its saved state.
//!
//! Depends on: `serde_json`, tokio (restore ordering), vw-platform (user-only file). Called by: `pump` (`runtime/updated`), `sessions` (results and start
//! params), `dispatch` (the profile a client's resume names).
//! Invariants:
//! - The remembered policy is the last one Vibe reported (`runtime.activeApprovalPolicy.name`
//!   in a runtime update/result), else `agentConfig.approvalPolicy` at start, else an accepted
//!   `session/approvalPolicy/update`. Legacy agent-as-policy names are read for old records.
//! - The remembered profiles are kept in memory and, when the app configures `sessions_dir`, in
//!   `<sessions_dir>/access.json` (user-only, written whole on every change), so a session reopened after
//!   the app restarted gets the mode the user chose for it. The app's data folder protects this setting.
//!   Saved Ask, Plan and Smart values resolve to Accept edits before restoration.
//! - A chat whose saved value was a retired mode (`ask`, `plan`, `vw-plan`, `smart-approve`) is remembered
//!   with that value in `<sessions_dir>/retired-mode-notice.json` until its one-time explanation has been
//!   shown (`take_retired_notice`); the migration above rewrites the value, so this file is the only trace
//!   of the old mode. The line is shown once, never twice.
//! - Full access (`auto-approve`) the user confirmed for a session is put back on reopen without a new
//!   dialog (`restore.rs`, trusted token for that exact switch). A custom profile name is never selected
//!   by the core: it selects [`FALLBACK_PROFILE`] (Accept edits) instead and the user is told.
//! - Whether the default profile for new sessions runs every tool without asking is kept in memory only, as
//!   last written through this core (`dispatch`: the full-access alert for raising the default); unknown
//!   after a restart, which counts as not Full access.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use vw_platform::sync::LockRecover;

use serde_json::Value;
use tracing::{info, warn};

/// The profile the core selects instead of one it may not select on its own.
pub(crate) const FALLBACK_PROFILE: &str = "accept-edits";
/// The record's file name inside `sessions_dir`.
const FILE: &str = "access.json";
/// Chats saved in a retired mode whose one-time explanation has not been shown yet.
const RETIRED_NOTICE_FILE: &str = "retired-mode-notice.json";
/// The retired values whose chats get the one-time line (all map to Accept edits).
const NOTICE_MODES: [&str; 4] = ["ask", "vw-plan", "plan", "smart-approve"];

/// Sets the policy of a resume, keeping the actual agent identity and other configuration keys.
pub(crate) fn set_resume_profile(params: &mut Value, profile: &str) {
    let Some(object) = params.as_object_mut() else {
        return;
    };
    let config = object
        .entry("agentConfig")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !config.is_object() {
        *config = Value::Object(serde_json::Map::new());
    }
    if let Some(config) = config.as_object_mut() {
        let policy = vw_gate::saved_policy(profile).unwrap_or(profile);
        config.insert(
            "approvalPolicy".to_owned(),
            Value::String(policy.to_owned()),
        );
        if config
            .get("agent")
            .and_then(Value::as_str)
            .is_some_and(is_policy_name)
        {
            config.insert("agent".to_owned(), Value::String("default".to_owned()));
        }
    }
}

fn is_policy_name(name: &str) -> bool {
    vw_gate::saved_policy(name).is_some()
}

/// Remembered profiles by session id (in memory, mirrored to disk when a folder is configured).
#[derive(Default)]
pub(crate) struct Access {
    agents: Mutex<HashMap<String, String>>,
    restores: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    file: Option<PathBuf>,
    /// Chats saved in a retired mode (id -> the old value) that still wait for the one-time access
    /// explanation (mirrored to `retired-mode-notice.json` next to `file`).
    retired_notice: Mutex<BTreeMap<String, String>>,
    /// Whether the default profile for new sessions, as this core last wrote it, runs every tool without
    /// asking (memory only: unknown after a restart, which counts as not Full access).
    default_full: AtomicBool,
}

/// The policy a `config/write` sets as the default for new sessions (`/default_approval_policy`), if it touches the
/// default at all: the written name, or an empty name when it removes the setting.
pub(crate) fn default_written(method: &str, params: &Value) -> Option<String> {
    if method != "config/write" {
        return None;
    }
    let ops = params.get("ops").and_then(Value::as_array)?;
    let op = ops
        .iter()
        .rev()
        .find(|op| op.get("path").and_then(Value::as_str) == Some("/default_approval_policy"))?;
    let set = op.get("op").and_then(Value::as_str) == Some("set");
    Some(
        op.get("value")
            .and_then(Value::as_str)
            .filter(|_| set)
            .unwrap_or_default()
            .to_owned(),
    )
}

impl Access {
    /// Orders attachment, verification and runtime reads for one session. Idle locks are pruned;
    /// the channel transport has its own lock for the individual resume/close calls.
    pub(crate) async fn lock_restore(&self, session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut restores = self.restores.lock_or_recover();
            restores.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = restores.get(session_id).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                restores.insert(session_id.to_owned(), Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }

    /// The record for `sessions_dir` (`None`: memory only), with the profiles an earlier run left in its file.
    /// An unreadable or malformed file counts as empty: those sessions resolve from Vibe's record,
    /// else Accept edits, never to a mode nobody chose.
    pub(crate) fn load(sessions_dir: Option<PathBuf>) -> Self {
        let file = sessions_dir.map(|dir| dir.join(FILE));
        let mut agents = file
            .as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|bytes| serde_json::from_slice::<HashMap<String, String>>(&bytes).ok())
            .unwrap_or_default();
        let mut retired_notice: BTreeMap<String, String> = file
            .as_ref()
            .and_then(|f| std::fs::read(f.with_file_name(RETIRED_NOTICE_FILE)).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut migrated = false;
        let mut noticed = false;
        for (id, name) in &mut agents {
            if let Some(current) = vw_gate::saved_policy(name)
                && name != current
            {
                if NOTICE_MODES.contains(&name.as_str()) && !retired_notice.contains_key(id) {
                    retired_notice.insert(id.clone(), name.clone());
                    noticed = true;
                }
                current.clone_into(name);
                migrated = true;
            }
        }
        let access = Self {
            agents: Mutex::new(agents),
            restores: Mutex::new(HashMap::new()),
            file,
            retired_notice: Mutex::new(retired_notice),
            default_full: AtomicBool::new(false),
        };
        // The notice record is written before the rewritten value, so a crash between the two keeps it.
        if noticed {
            access.write_retired_notice(&access.retired_notice.lock_or_recover());
        }
        if migrated {
            access.write(&access.agents.lock_or_recover());
            info!("retired chat access modes migrated to Accept edits");
        }
        access
    }

    fn set(&self, session_id: &str, agent: &str) {
        let mut agents = self.agents.lock_or_recover();
        // `runtime/updated` repeats the profile on every update: write only a change.
        let current = vw_gate::saved_policy(agent).unwrap_or(agent);
        if agents.get(session_id).map(String::as_str) != Some(current) {
            agents.insert(session_id.to_owned(), current.to_owned());
            self.write(&agents);
        }
    }

    /// Writes the chats still waiting for their retired-mode explanation (called with the set's lock held).
    fn write_retired_notice(&self, waiting: &BTreeMap<String, String>) {
        let Some(file) = self
            .file
            .as_ref()
            .map(|f| f.with_file_name(RETIRED_NOTICE_FILE))
        else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec(waiting) else {
            return;
        };
        if let Some(dir) = file.parent()
            && let Err(error) = vw_platform::ensure_private_dir(dir)
        {
            warn!(%error, "retired mode notice record: folder not created");
            return;
        }
        if let Err(error) = vw_platform::replace_private(&file, &bytes) {
            warn!(%error, "retired mode notice record: not written");
        }
    }

    /// The retired mode a chat was saved in, once: the caller shows the explanation now, and the chat
    /// never reports it again (also after a restart).
    pub(crate) fn take_retired_notice(&self, session_id: &str) -> Option<String> {
        let mut waiting = self.retired_notice.lock_or_recover();
        let taken = waiting.remove(session_id);
        if taken.is_some() {
            self.write_retired_notice(&waiting);
        }
        taken
    }

    /// Writes the whole record (sorted, so the file is stable). Called with the lock held, so two
    /// writers never interleave. A failed write is logged: the memory copy still serves this run.
    fn write(&self, agents: &HashMap<String, String>) {
        let Some(file) = &self.file else { return };
        let sorted: BTreeMap<&String, &String> = agents.iter().collect();
        let Ok(bytes) = serde_json::to_vec(&sorted) else {
            return;
        };
        if let Some(dir) = file.parent()
            && let Err(error) = vw_platform::ensure_private_dir(dir)
        {
            warn!(%error, "access modes: folder not created");
            return;
        }
        if let Err(error) = vw_platform::replace_private(file, &bytes) {
            warn!(%error, "access modes: record not written");
        }
    }

    /// Records the profile in a runtime snapshot (`runtime/updated` params' `runtime`, or a result's).
    pub(crate) fn observe_runtime(&self, session_id: &str, runtime: &Value) {
        let reported = runtime
            .pointer("/activeApprovalPolicy/name")
            .and_then(Value::as_str)
            .or_else(|| {
                runtime
                    .pointer("/activeAgent/name")
                    .and_then(Value::as_str)
                    .map(|name| vw_gate::saved_policy(name).unwrap_or(name))
                    .filter(|name| is_policy_name(name))
            });
        if let Some(name) = reported {
            self.set(session_id, name);
        }
    }

    /// Records the policy a call asked for: `agentConfig.approvalPolicy` of a start, continue or fork,
    /// `approvalPolicy` of an accepted `session/approvalPolicy/update`. Not a resume's: it always names
    /// the resolved profile, which the restore verifies. A runtime Vibe reports later overrides it.
    pub(crate) fn observe_request(&self, method: &str, session_id: &str, params: &Value) {
        let asked = match method {
            "session/start" | "session/continue" | "session/fork" => {
                if params.pointer("/agentConfig/agent").and_then(Value::as_str) == Some("vw-plan") {
                    Some("vw-plan")
                } else {
                    params
                        .pointer("/agentConfig/approvalPolicy")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            params
                                .pointer("/agentConfig/agent")
                                .and_then(Value::as_str)
                                .filter(|name| is_policy_name(name))
                        })
                }
            }
            "session/approvalPolicy/update" => params.get("approvalPolicy").and_then(Value::as_str),
            "session/agent/update" => params
                .get("agentName")
                .and_then(Value::as_str)
                .filter(|name| is_policy_name(name)),
            _ => None,
        };
        if let Some(name) = asked {
            self.set(session_id, name);
        }
    }

    /// Session `old` was handed off to `new`: `new` runs with `old`'s profile (Vibe derives the new
    /// session from the old one's settings) until Vibe reports otherwise.
    pub(crate) fn hand_off(&self, old: &str, new: &str) {
        let mut agents = self.agents.lock_or_recover();
        if let Some(agent) = agents.get(old).cloned()
            && !agents.contains_key(new)
        {
            agents.insert(new.to_owned(), agent);
            self.write(&agents);
        }
    }

    /// Forgets a deleted session.
    pub(crate) fn forget(&self, session_id: &str) {
        let mut agents = self.agents.lock_or_recover();
        if agents.remove(session_id).is_some() {
            self.write(&agents);
        }
        drop(agents);
        self.take_retired_notice(session_id);
    }

    /// Whether the default profile for new sessions, as last written through this core, runs every tool
    /// without asking. `false` when unknown.
    pub(crate) fn default_is_full(&self) -> bool {
        self.default_full.load(Ordering::SeqCst)
    }

    /// Records an accepted write of the default profile: whether it runs every tool without asking.
    pub(crate) fn set_default_full(&self, full: bool) {
        self.default_full.store(full, Ordering::SeqCst);
    }

    /// The profile `session_id` ran with, if known.
    pub(crate) fn remembered(&self, session_id: &str) -> Option<String> {
        self.agents.lock_or_recover().get(session_id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::{Access, default_written, set_resume_profile};
    use serde_json::json;

    #[test]
    fn saved_access_matrix_migrates_retired_values_without_widening_full_access() {
        let dir = std::env::temp_dir().join(format!("vw-access-matrix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("access.json"), br#"{"ask":"ask","vw-plan":"vw-plan","plan":"plan","smart":"smart-approve","edits":"accept-edits","full":"auto-approve","custom":"custom"}"#).unwrap();
        let access = Access::load(Some(dir.clone()));
        for chat in ["ask", "vw-plan", "plan", "smart", "edits"] {
            assert_eq!(
                access.remembered(chat).as_deref(),
                Some("accept-edits"),
                "{chat}"
            );
        }
        assert_eq!(access.remembered("full").as_deref(), Some("auto-approve"));
        assert_eq!(
            access.remembered("custom").as_deref(),
            Some("custom"),
            "custom names remain identifiable for the lowered-mode notice"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resume_policy_migration_preserves_model_thinking_and_agent_identity() {
        for old in ["ask", "vw-plan", "plan", "smart-approve"] {
            let mut resume = json!({"agentConfig": {"agent":"explore", "approvalPolicy":old,
                "model":"specific-model", "reasoningEffort":"high", "other":"identity"}});
            set_resume_profile(&mut resume, old);
            assert_eq!(
                resume["agentConfig"]["approvalPolicy"], "accept-edits",
                "{old}"
            );
            assert_eq!(resume["agentConfig"]["agent"], "explore");
            assert_eq!(resume["agentConfig"]["model"], "specific-model");
            assert_eq!(resume["agentConfig"]["reasoningEffort"], "high");
            assert_eq!(resume["agentConfig"]["other"], "identity");
        }
    }

    #[test]
    fn new_chat_without_a_policy_has_an_explicit_accept_edits_record() {
        let home = std::env::temp_dir().join(format!("vw-start-policy-{}", std::process::id()));
        let mut params = json!({"agentConfig":{"agent":"default"}});
        crate::dispatch::explicit_start_policy(&home, &mut params);
        assert_eq!(params["agentConfig"]["approvalPolicy"], "accept-edits");
        let access = Access::default();
        access.observe_request("session/start", "new", &params);
        assert_eq!(access.remembered("new").as_deref(), Some("accept-edits"));
        let mut null_config = json!({"agentConfig": null});
        crate::dispatch::explicit_start_policy(&home, &mut null_config);
        assert_eq!(null_config["agentConfig"]["approvalPolicy"], "accept-edits");
    }

    #[test]
    fn configured_full_default_keeps_the_existing_start_path() {
        let home = std::env::temp_dir().join(format!("vw-start-full-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            "default_approval_policy = 'auto-approve'\n",
        )
        .unwrap();
        let mut params = json!({"agentConfig":{"agent":"default"}});
        crate::dispatch::explicit_start_policy(&home, &mut params);
        assert!(params["agentConfig"].get("approvalPolicy").is_none());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn missing_and_corrupt_access_records_have_no_saved_full_proof() {
        let dir = std::env::temp_dir().join(format!("vw-access-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Access::load(Some(dir.clone())).remembered("chat"), None);
        std::fs::write(dir.join("access.json"), b"broken JSON").unwrap();
        assert_eq!(Access::load(Some(dir.clone())).remembered("chat"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn retired_and_missing_settings_defaults_are_saved_once_as_accept_edits() {
        for (name, old) in [
            ("ask", Some("default_approval_policy = 'ask'\n")),
            ("missing", None),
        ] {
            let core =
                crate::offline_core::start_with(&format!("default-migration-{name}"), |_, dir| {
                    if let Some(old) = old {
                        std::fs::create_dir_all(dir.join("vibe-home")).unwrap();
                        std::fs::write(dir.join("vibe-home/config.toml"), old).unwrap();
                    }
                })
                .await;
            let path = core.shared.instructions.own_home.join("config.toml");
            let saved = std::fs::read_to_string(&path).unwrap();
            assert!(
                saved.contains("default_approval_policy = 'accept-edits'")
                    || saved.contains("default_approval_policy = \"accept-edits\""),
                "{name}: {saved}"
            );
            core.shutdown().await;
        }
    }

    #[test]
    fn two_chat_migrations_do_not_overwrite_either_record() {
        let dir = std::env::temp_dir().join(format!("vw-access-two-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("access.json"),
            br#"{"first":"ask","second":"smart-approve"}"#,
        )
        .unwrap();
        let access = std::sync::Arc::new(Access::load(Some(dir.clone())));
        let migrated: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("access.json")).unwrap()).unwrap();
        assert_eq!(
            migrated,
            json!({"first":"accept-edits","second":"accept-edits"})
        );
        std::thread::scope(|scope| {
            for chat in ["first", "second"] {
                let access = access.clone();
                scope.spawn(move || {
                    access.observe_request(
                        "session/approvalPolicy/update",
                        chat,
                        &json!({"approvalPolicy":"accept-edits"}),
                    );
                });
            }
        });
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("access.json")).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"first":"accept-edits","second":"accept-edits"})
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn approval_policy_is_remembered_independently_of_agent_identity() {
        let access = Access::default();
        access.observe_request(
            "session/start",
            "s",
            &json!({"agentConfig": {"agent": "default", "approvalPolicy": "accept-edits"}}),
        );
        assert_eq!(access.remembered("s").as_deref(), Some("accept-edits"));
        access.observe_runtime(
            "s",
            &json!({"activeAgent": {"name": "lean"}, "activeApprovalPolicy": {"name": "ask"}}),
        );
        assert_eq!(access.remembered("s").as_deref(), Some("accept-edits"));
        access.observe_request(
            "session/approvalPolicy/update",
            "s",
            &json!({"approvalPolicy": "auto-approve"}),
        );
        assert_eq!(access.remembered("s").as_deref(), Some("auto-approve"));
        let mut resume = json!({"agentConfig": {"agent": "lean"}});
        set_resume_profile(&mut resume, "ask");
        assert_eq!(resume.pointer("/agentConfig/agent"), Some(&json!("lean")));
        assert_eq!(
            resume.pointer("/agentConfig/approvalPolicy"),
            Some(&json!("accept-edits"))
        );
    }

    #[test]
    fn default_policy_write_does_not_confuse_agent_default() {
        let params = json!({"ops": [{"op": "set", "path": "/default_agent", "value": "lean"}, {"op": "set", "path": "/default_approval_policy", "value": "auto-approve"}]});
        assert_eq!(
            default_written("config/write", &params).as_deref(),
            Some("auto-approve")
        );
    }

    #[test]
    fn a_saved_legacy_plan_mode_reopens_in_accept_edits() {
        let test_root = std::env::var_os("VW_TEST_ROOT")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        let dir = test_root.join(format!("vw-access-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("access.json"), br#"{"chat":"vw-plan"}"#).unwrap();
        let access = Access::load(Some(dir.clone()));
        assert_eq!(access.remembered("chat").as_deref(), Some("accept-edits"));
        let mut resume = json!({"agentConfig": {"agent": "vw-plan"}});
        set_resume_profile(&mut resume, "vw-plan");
        assert_eq!(
            resume.pointer("/agentConfig/agent"),
            Some(&json!("default"))
        );
        assert_eq!(
            resume.pointer("/agentConfig/approvalPolicy"),
            Some(&json!("accept-edits"))
        );
        access.observe_runtime(
            "chat",
            &json!({"activeAgent": {"name": "vw-plan"}, "activeApprovalPolicy": {"name": "ask"}}),
        );
        assert_eq!(access.remembered("chat").as_deref(), Some("accept-edits"));
        access.observe_runtime("chat", &json!({"activeAgent": {"name": "vw-plan"}, "activeApprovalPolicy": {"name": "auto-approve"}}));
        assert_eq!(
            access.remembered("chat").as_deref(),
            Some("auto-approve"),
            "the reported policy remains authoritative"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_default_write_names_its_profile() {
        let set = |value: &str| json!({"sessionId": "s", "ops": [{"op": "set", "path": "/default_approval_policy", "value": value}]});
        assert_eq!(
            default_written("config/write", &set("auto-approve")).as_deref(),
            Some("auto-approve")
        );
        let removed =
            json!({"sessionId": "s", "ops": [{"op": "unset", "path": "/default_approval_policy"}]});
        assert_eq!(
            default_written("config/write", &removed).as_deref(),
            Some("")
        );
        let other = json!({"sessionId": "s", "ops": [{"op": "set", "path": "/active_model", "value": "x"}]});
        assert_eq!(default_written("config/write", &other), None);
        assert_eq!(default_written("session/agent/update", &set("ask")), None);
    }

    #[test]
    fn the_profile_vibe_last_reported_wins() {
        let access = Access::default();
        assert_eq!(access.remembered("s"), None);
        access.observe_request(
            "session/start",
            "s",
            &json!({"agentConfig": {"agent": "default", "approvalPolicy": "accept-edits"}}),
        );
        assert_eq!(access.remembered("s").as_deref(), Some("accept-edits"));
        access.observe_runtime("s", &json!({"activeAgent": {"name": "ask"}}));
        assert_eq!(access.remembered("s").as_deref(), Some("accept-edits"));
        access.observe_request(
            "session/agent/update",
            "s",
            &json!({"sessionId": "s", "agentName": "auto-approve"}),
        );
        assert_eq!(access.remembered("s").as_deref(), Some("auto-approve"));
        access.observe_runtime("s", &json!({"config": {}}));
        assert_eq!(
            access.remembered("s").as_deref(),
            Some("auto-approve"),
            "a runtime without an agent changes nothing"
        );
        access.forget("s");
        assert_eq!(access.remembered("s"), None);
    }

    #[test]
    fn the_record_survives_a_restart_and_forgets_deleted_sessions() {
        let dir = std::env::temp_dir().join(format!("vw-access-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = Access::load(Some(dir.clone()));
        first.observe_request(
            "session/agent/update",
            "full",
            &json!({"sessionId": "full", "agentName": "auto-approve"}),
        );
        first.observe_runtime("asks", &json!({"activeAgent": {"name": "ask"}}));
        first.hand_off("full", "full-2");
        let second = Access::load(Some(dir.clone()));
        assert_eq!(second.remembered("full").as_deref(), Some("auto-approve"));
        assert_eq!(second.remembered("full-2").as_deref(), Some("auto-approve"));
        assert_eq!(second.remembered("asks").as_deref(), Some("accept-edits"));
        second.forget("full");
        let third = Access::load(Some(dir.clone()));
        assert_eq!(third.remembered("full"), None);
        assert_eq!(third.remembered("asks").as_deref(), Some("accept-edits"));
        std::fs::write(dir.join("access.json"), b"not json").unwrap();
        assert_eq!(
            Access::load(Some(dir.clone())).remembered("asks"),
            None,
            "a malformed record counts as empty"
        );
        assert_eq!(
            Access::load(None).remembered("asks"),
            None,
            "no folder: memory only"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
