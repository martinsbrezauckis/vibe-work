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
//!   replaced by `[secret withheld: <kind>]`.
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
use vw_core_api::{CoreEvent, CoreSubscription};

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
        Some((Ok(sse_event(&event, id)), state))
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
