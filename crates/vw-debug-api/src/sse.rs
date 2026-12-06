//! `GET /events`: the core's event stream as Server-Sent Events, for all sessions or one
//! (`?session=<id>`).
//!
//! Depends on: axum (SSE), `futures-util` (stream), vw-core-api (`CoreSubscription`),
//! `server::ApiState`. Called by: `routes`.
//! Invariants:
//! - First the snapshots, then ordered changes and core events (the subscription's rules); a
//!   lagging client gets a `lagged` event and fresh snapshots, never a silent hole.
//! - Each SSE event has `event: <type>` (`snapshot`, `change`, `lagged`, `server`,...), a
//!   per-stream increasing `id`, and the `CoreEvent` JSON as `data`, every stored secret value in it
//!   replaced by `[secret withheld: <kind> #<entry number>]`.
//! - Patches are not streamed: an entry or session patch becomes an `entryChanged` or `sessionChanged` notice
//!   with ids only, and the reader fetches the whole (guarded) text with `GET /sessions/{id}`, so no two clear
//!   pieces of text can rebuild a registered value on the client.
//! - The stream ends when the server shuts down (graceful shutdown would otherwise wait for
//!   every open stream) or when the core is gone.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use tokio::sync::watch;
use vw_core_api::{CoreEvent, CoreSubscription, SessionChange};

use crate::reply::guard_error;
use crate::server::ApiState;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventsQuery {
    session: Option<String>,
}

fn event_name(event: &CoreEvent) -> &'static str {
    match event {
        CoreEvent::Feedback { .. } => "feedback",
        CoreEvent::AskOpened { .. } => "askOpened",
        CoreEvent::AskClosed { .. } => "askClosed",
        CoreEvent::AskGrants { .. } => "askGrants",
        CoreEvent::ChromeControl { .. } => "chromeControl",
        CoreEvent::GuardRefused { .. } => "guardRefused",
        CoreEvent::ProtectedChange { .. } => "protectedChange",
        CoreEvent::ReadAloud { .. } => "readAloud",
        CoreEvent::PanelRead { .. } => "panelRead",
        CoreEvent::GithubReads { .. } => "githubReads",
        CoreEvent::KeepAwake { .. } => "keepAwake",
        CoreEvent::PausedTools { .. } => "pausedTools",
        CoreEvent::SecretScan { .. } => "secretScan",
        CoreEvent::GitIdentityAsked { .. } => "gitIdentityAsked",
        CoreEvent::GitIdentityAskClosed { .. } => "gitIdentityAskClosed",
        CoreEvent::Snapshot { .. } => "snapshot",
        CoreEvent::Change { .. } => "change",
        CoreEvent::Lagged {} => "lagged",
        CoreEvent::Server { .. } => "server",
        CoreEvent::WorktreesChanged {} => "worktreesChanged",
        CoreEvent::GitBrowserChanged { .. } => "gitBrowserChanged",
        CoreEvent::CallbackOpened { .. } => "callbackOpened",
        CoreEvent::CallbackAnswered { .. } => "callbackAnswered",
        CoreEvent::Refused { .. } => "refused",
        CoreEvent::Alert { .. } | CoreEvent::RepairAlert { .. } => "alert",
        CoreEvent::SessionStuck { .. } => "sessionStuck",
        CoreEvent::SessionHolder { .. } => "sessionHolder",
        CoreEvent::QueueReturned { .. } => "queueReturned",
        CoreEvent::DebugApi { .. } => "debugApi",
        CoreEvent::KeyNeeded { .. } => "keyNeeded",
        CoreEvent::KeyStatusChanged {} => "keyStatusChanged",
        CoreEvent::VibeInstall { .. } => "vibeInstall",
        CoreEvent::RateLimits { .. } => "rateLimits",
        CoreEvent::Terminal { .. } => "terminal",
        CoreEvent::DocumentsAdded { .. } => "documentsAdded",
        CoreEvent::DocumentChanged { .. } => "documentChanged",
        CoreEvent::ChangesUpdated { .. } => "changesUpdated",
        CoreEvent::PreviewChanged { .. } => "previewChanged",
        CoreEvent::PreviewShowRequested { .. } => "previewShowRequested",
        CoreEvent::BrowserChanged { .. } => "browserChanged",
        CoreEvent::PagesChanged { .. } => "pagesChanged",
        CoreEvent::PageMenu { .. } => "pageMenu",
        CoreEvent::BlockedPagePress { .. } => "blockedPagePress",
        CoreEvent::FilesChanged { .. } => "filesChanged",
        CoreEvent::LineCommentsChanged { .. } => "lineCommentsChanged",
        CoreEvent::ProjectsChanged {} => "projectsChanged",
        CoreEvent::SecretsChanged {} => "secretsChanged",
        CoreEvent::KnowledgeChanged {} => "knowledgeChanged",
        CoreEvent::Dictation { .. } => "dictation",
        CoreEvent::ConnectorSignIn { .. } => "connectorSignIn",
        CoreEvent::MarketInstall { .. } => "marketInstall",
    }
}

struct Feed {
    sub: CoreSubscription,
    stop: watch::Receiver<bool>,
    next_id: u64,
}

/// The SSE item for one core event (an encoding failure becomes a comment line, never a panic). Every stored
/// secret value in it is replaced by its marker first (`secret_guard`).
fn public_event(event: &CoreEvent) -> std::borrow::Cow<'_, CoreEvent> {
    match event {
        CoreEvent::RepairAlert {
            session_id,
            kind,
            message,
            ..
        } => std::borrow::Cow::Owned(CoreEvent::Alert {
            session_id: session_id.clone(),
            kind: *kind,
            message: message.clone(),
        }),
        _ => std::borrow::Cow::Borrowed(event),
    }
}

/// What a streamed patch becomes: a notice that an entry (or the session) changed, with ids only. A patch carries
/// pieces of text (an `append` is a suffix), and two pieces that are each clear can rebuild a registered value on
/// the client; no check of one event can see that. A reader fetches the changed entry with the ordinary `GET
/// /sessions/{id}` route, whose answer holds the whole text and passes the response guard. Every other event carries
/// whole objects and is scrubbed as a whole.
fn change_notice(event: &CoreEvent, id: u64) -> Option<Event> {
    let CoreEvent::Change { change, .. } = event else {
        return None;
    };
    let (name, data) = match change {
        SessionChange::EntryPatched {
            session_id,
            entry_id,
            ..
        } => (
            "entryChanged",
            serde_json::json!({"sessionId": session_id, "entryId": entry_id}),
        ),
        SessionChange::SessionPatched { session_id, .. } => (
            "sessionChanged",
            serde_json::json!({"sessionId": session_id}),
        ),
        _ => return None,
    };
    Some(
        Event::default()
            .event(name)
            .id(id.to_string())
            .data(crate::secret_guard::scrub_event(data.to_string())),
    )
}

fn sse_event(event: &CoreEvent, id: u64) -> Event {
    let event = public_event(event);
    let Ok(json) = serde_json::to_string(&event) else {
        return Event::default().comment("an event could not be encoded");
    };
    Event::default()
        .event(event_name(&event))
        .id(id.to_string())
        .data(crate::secret_guard::scrub_event(json))
}

fn feed(
    sub: CoreSubscription,
    stop: watch::Receiver<bool>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let state = Feed {
        sub,
        stop,
        next_id: 1,
    };
    stream::unfold(state, |mut state| async move {
        if *state.stop.borrow() {
            return None;
        }
        let event = tokio::select! {
            event = state.sub.next() => event?,
            _ = state.stop.wait_for(|stop| *stop) => return None,
        };
        let id = state.next_id;
        state.next_id += 1;
        let item = change_notice(&event, id).unwrap_or_else(|| sse_event(&event, id));
        Some((Ok(item), state))
    })
}

pub(crate) async fn events(
    State(state): State<ApiState>,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(EventsQuery { session })) = query else {
        return guard_error(
            StatusCode::BAD_REQUEST,
            "invalidCommand",
            "the only query parameter is `session`",
        );
    };
    let sub = state.core.subscribe(session);
    let keep_alive = KeepAlive::new().interval(state.keep_alive.max(Duration::from_secs(1)));
    Sse::new(feed(sub, state.stop.clone()))
        .keep_alive(keep_alive)
        .into_response()
}

#[cfg(test)]
mod repair_alert_tests {
    use super::*;

    #[tokio::test]
    async fn sse_checks_the_final_serialized_marker() {
        let disclosed = "fictional stream content 502";
        vw_secrets::register_named(
            vw_secrets::SecretKind::VaultValue,
            "vibe-work-secret-0ddc90b9c02a993c",
            disclosed,
        );
        let event = CoreEvent::Alert {
            session_id: Some("fixture".into()),
            kind: vw_core_api::AlertKind::ReopenFailed,
            message: disclosed.into(),
        };
        let response =
            Sse::new(stream::iter([Ok::<_, Infallible>(sse_event(&event, 1))])).into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert!(
            vw_secrets::find(&bytes).is_none(),
            "SSE wire bytes must be clear"
        );
        let data = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        let data: serde_json::Value = serde_json::from_str(data).unwrap();
        let marker = vw_secrets::entry_marker(
            vw_secrets::SecretKind::VaultValue,
            "vibe-work-secret-0ddc90b9c02a993c",
        );
        assert_eq!(data["message"], format!("[secret withheld: {marker}]"));
    }

    use serde_json::json;

    fn register(key: &str, value: &str) {
        vw_secrets::register_named(vw_secrets::SecretKind::VaultValue, key, value);
    }

    fn entry_patch(session: &str, entry: &str, ops: &serde_json::Value) -> CoreEvent {
        CoreEvent::Change {
            change: SessionChange::EntryPatched {
                session_id: session.into(),
                entry_id: entry.into(),
                patch: ops.as_array().unwrap().clone(),
            },
            generation: None,
        }
    }

    /// The wire text of one SSE item, as a client receives it.
    async fn wire(event: Event) -> String {
        let response = Sse::new(stream::iter([Ok::<_, Infallible>(event)])).into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 22)
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn a_split_value_never_leaves_in_patches_whatever_the_patch_shape() {
        let value = "fictional split secret 7734-abcdef";
        register("vibe-work-secret-f69fe1451562d1c7", value);
        let (first, second) = value.split_at(value.len() / 2);
        // The shapes the reviews built: array `-`, insert before, remove that shifts, root session replace, add,
        // replace, and a connector-key collapse (two object keys that redact to the same marker).
        let shapes = [
            json!([{"op": "add", "path": "/items/-", "value": first}]),
            json!([{"op": "add", "path": "/items/0", "value": "front"}]),
            json!([{"op": "remove", "path": "/items/0"}]),
            json!([{"op": "replace", "path": "", "value": {"title": first}}]),
            json!([{"op": "add", "path": "/content", "value": first}]),
            json!([{"op": "replace", "path": "/content", "value": first}]),
            json!([{"op": "append", "path": "/items/1", "value": second}]),
            json!([{"op": "append", "path": "/content", "value": second}]),
            json!([{"op": "append", "path": format!("/{value}"), "value": second}]),
        ];
        let mut sent = String::new();
        for (index, ops) in shapes.into_iter().enumerate() {
            let event = entry_patch("chat", "entry", &ops);
            sent.push_str(&wire(change_notice(&event, index as u64 + 1).unwrap()).await);
        }
        assert!(!sent.contains(first) && !sent.contains(second), "{sent}");
        assert!(vw_secrets::find(sent.as_bytes()).is_none());
        assert!(
            !sent.contains("append") && !sent.contains("/items"),
            "{sent}"
        );
    }

    #[tokio::test]
    async fn a_notice_names_the_entry_with_structured_ids() {
        // Ids that would collide if they were joined with a separator stay apart.
        let one = wire(change_notice(&entry_patch("a\0b", "c", &json!([])), 1).unwrap()).await;
        let two = wire(change_notice(&entry_patch("a", "b\0c", &json!([])), 1).unwrap()).await;
        assert_ne!(one, two);
        assert!(
            one.contains("entryChanged") && one.contains("sessionId") && one.contains("entryId")
        );
        let session = CoreEvent::Change {
            change: SessionChange::SessionPatched {
                session_id: "chat".into(),
                patch: vec![json!({"op": "replace", "path": "/title", "value": "x"})],
            },
            generation: None,
        };
        let notice = wire(change_notice(&session, 2).unwrap()).await;
        assert!(notice.contains("sessionChanged") && !notice.contains("entryId"));
    }

    #[tokio::test]
    async fn long_keys_escapes_and_repeated_secret_hits_cost_a_constant_notice() {
        let value = "fictional hit secret 9912-qrstuv";
        register("vibe-work-secret-b7dadff5d803f543", value);
        let long_key = "k".repeat(100_000);
        let escaped = "\u{1}\n\"".repeat(10_000);
        let ops = json!([
            {"op": "add", "path": format!("/{long_key}"), "value": "x"},
            {"op": "append", "path": "/content", "value": escaped},
            {"op": "append", "path": "/content", "value": value},
        ]);
        let one = wire(change_notice(&entry_patch("chat", "entry", &ops), 1).unwrap()).await;
        let mut total = 0;
        for index in 0..10_000 {
            total += wire(change_notice(&entry_patch("chat", "entry", &ops), index).unwrap())
                .await
                .len();
        }
        assert!(one.len() < 400, "{}", one.len());
        assert!(total < 10_000 * 400, "{total}");
        assert!(!one.contains(value));
    }

    #[test]
    fn whole_object_events_still_pass_through_the_event_scrub() {
        assert!(change_notice(&CoreEvent::Lagged {}, 1).is_none());
        let upsert = CoreEvent::Change {
            change: SessionChange::EntryUpserted {
                session_id: "chat".into(),
                entry: json!({"id": "entry", "content": "fictional upsert 1"}),
                replaced: false,
            },
            generation: None,
        };
        assert!(change_notice(&upsert, 1).is_none());
    }

    #[test]
    fn sse_downgrades_repair_alert_without_leaking_the_target() {
        let event = CoreEvent::RepairAlert {
            session_id: Some("s1".into()),
            kind: vw_core_api::AlertKind::ReopenFailed,
            message: "repair".into(),
            repair: vw_core_api::RepairTarget::AppConfig,
        };
        let visible = public_event(&event);
        assert_eq!(event_name(&visible), "alert");
        let data = serde_json::to_value(&visible).unwrap();
        assert_eq!(data["type"], "alert");
        assert!(data.get("repair").is_none());
        assert!(matches!(event, CoreEvent::RepairAlert { .. }));
    }
}
