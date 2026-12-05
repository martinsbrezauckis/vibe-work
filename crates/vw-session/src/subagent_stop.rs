//! An unresolved child Stop is projected as a transcript notice in the existing session views.
//! Native history and event IDs stay untouched. Store snapshots and subscriber refills use the same projection.

use serde_json::{Value, json};

use crate::history::generation;
use crate::{Change, SessionStore};

#[derive(Debug)]
pub(crate) struct SubagentStopNotice {
    id: String,
    turn_id: Option<String>,
    message: &'static str,
}

impl SubagentStopNotice {
    pub(crate) fn project(&self, session_id: &str, state: &mut Value) {
        if state.get("history").is_none() {
            state["history"] = json!([]);
        }
        if let Some(history) = state["history"].as_array_mut() {
            let created_at = history
                .last()
                .and_then(|row| row["createdAt"].as_i64())
                .unwrap_or(0);
            history.push(json!({
                "id": self.id, "sessionId": session_id, "turnId": self.turn_id,
                "type": "notice", "level": "warning", "message": self.message,
                "createdAt": created_at, "detail": {"kind": "subagent_stop_unconfirmed"},
            }));
        }
    }
}

fn replaced(session_id: &str) -> Change {
    Change::Replaced {
        session_id: session_id.to_owned(),
    }
}

impl SessionStore {
    /// Keeps one notice in the chat until you dismiss it or delete the chat.
    /// A later unconfirmed Stop replaces it with a fresh notice.
    /// The notice is held in memory, so an app restart does not keep it.
    pub fn note_subagent_stop(&self, root: &str, turn_id: Option<&str>, message: &'static str) {
        self.with(|inner| {
            let Some(entry) = inner.sessions.get_mut(root) else {
                return;
            };
            let revision = generation();
            entry.subagent_stop = Some(SubagentStopNotice {
                id: format!("vw-subagent-stop:{revision}"),
                turn_id: turn_id.map(str::to_owned),
                message,
            });
            entry.history_paging.version = revision;
            inner.publish(&[replaced(root)]);
        });
    }

    /// Dismisses the matching notice in this chat, preserving later incidents.
    pub fn dismiss_subagent_stop(&self, root: &str, notice_id: &str) {
        self.with(|inner| {
            if let Some(entry) = inner.sessions.get_mut(root)
                && entry
                    .subagent_stop
                    .as_ref()
                    .is_some_and(|notice| notice.id == notice_id)
            {
                entry.subagent_stop = None;
                entry.history_paging.version = generation();
                inner.publish(&[replaced(root)]);
            }
        });
    }

    /// Includes the local notice in raw client replies as well as typed and streamed snapshots.
    pub fn project_subagent_stop(&self, session_id: &str, state: &mut Value) {
        if let Some(notice) = self
            .lock()
            .sessions
            .get(session_id)
            .and_then(|entry| entry.subagent_stop.as_ref())
        {
            notice.project(session_id, state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LoadKind;

    fn session(child_status: &str, event_id: u64) -> Value {
        json!({
            "session": {"id": "root"},
            "history": [],
            "eventId": event_id,
            "childSessions": [{"id": "child", "status": {"type": child_status}}],
        })
    }

    fn announce(store: &SessionStore) {
        store.note_subagent_stop("root", Some("turn"), "Fixture warning");
    }

    fn notice(store: &SessionStore) -> Value {
        store.view("root").unwrap().state["history"][0].clone()
    }

    #[test]
    fn dismissal_targets_the_current_notice_in_its_chat() {
        let store = SessionStore::new();
        let _ = store.load(session("running", 0), LoadKind::New).unwrap();
        announce(&store);
        let first = notice(&store);
        announce(&store);
        let second = notice(&store);
        assert_ne!(first["id"], second["id"]);
        store.dismiss_subagent_stop("root", first["id"].as_str().unwrap());
        store.dismiss_subagent_stop("different-chat", second["id"].as_str().unwrap());
        assert_eq!(notice(&store), second);
        store.dismiss_subagent_stop("root", second["id"].as_str().unwrap());
        assert_eq!(notice(&store), Value::Null);
    }

    #[test]
    fn an_old_read_after_same_generation_resume_keeps_the_stop_notice() {
        let store = SessionStore::new();
        let generation = 7;
        let _ = store
            .load_from(generation, session("idle", 99), LoadKind::New)
            .unwrap();
        let in_flight_read = session("idle", 100);
        let fence = store.resume_fence("root").unwrap();
        let _ = store
            .load_resume_from(generation, session("running", 0), Some(&fence))
            .unwrap();
        assert_eq!(store.view("root").unwrap().state["eventId"], 0);
        announce(&store);
        let pending = notice(&store);
        assert_eq!(pending["detail"]["kind"], "subagent_stop_unconfirmed");

        let _ = store
            .load_from(generation, in_flight_read, LoadKind::Read)
            .unwrap();
        let view = store.view("root").unwrap();
        assert_eq!(view.state["eventId"], 100);
        assert_eq!(view.state["childSessions"][0]["status"]["type"], "idle");
        assert_eq!(notice(&store), pending);
    }

    #[test]
    fn deleting_the_chat_drops_its_stop_notice() {
        let store = SessionStore::new();
        let _ = store.load(session("running", 0), LoadKind::New).unwrap();
        announce(&store);
        assert_eq!(
            notice(&store)["detail"]["kind"],
            "subagent_stop_unconfirmed"
        );

        let _ = store.remove("root");
        assert!(store.view("root").is_none());
        let _ = store.load(session("idle", 1), LoadKind::New).unwrap();
        assert_eq!(notice(&store), Value::Null);
    }
}
