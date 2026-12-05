//! Observe Vibe's native lease before and after closing an attached root chat.
use crate::{core::Shared, error::CoreError};
use serde_json::json;
use std::time::Duration;
use vw_rpc::Inbound;

pub(super) async fn close_stopped_root(
    shared: &Shared,
    canonical: &str,
    had_channel: bool,
    answer_delivered: bool,
    wait_for_held: bool,
) -> Result<(), CoreError> {
    // Begin watching while the root channel can still own the native lease. A later empty snapshot could
    // also mean that Vibe's first lease scan failed, so it cannot prove release of a bound chat.
    let had_channel = had_channel || shared.channels.has_channel(canonical);
    let receipt = if answer_delivered && (had_channel || shared.supervisor.current().is_some()) {
        Some(subscribe_for_release(shared, canonical, had_channel && wait_for_held).await)
    } else {
        None
    };
    // Native Stop can close the channel while compaction still owns the runtime. Its ACK alone does not
    // prove lease release; if the independent watch loses that proof, retire the captured runtime.
    let native_stop = if had_channel && answer_delivered {
        Some(
            shared
                .gate
                .call("session/stop", json!({"sessionId":canonical}), None)
                .await,
        )
    } else {
        None
    };
    let closed = shared.channels.close(canonical).await;
    if let Some(result) = native_stop {
        let reply = result.map_err(|_| release_unconfirmed())?;
        if reply.result["closed"] != true {
            return Err(CoreError::bad_result("session/stop", "closed"));
        }
    }
    if (had_channel || closed) && receipt.is_none() {
        return Err(release_unconfirmed());
    }
    if let Some(receipt) = receipt {
        let receipt = receipt?;
        if (had_channel || closed) && !receipt.held {
            return Err(release_unconfirmed());
        }
        wait_for_native_release(receipt, canonical).await?;
    }
    Ok(())
}

struct ReleaseWatch {
    _channel: vw_supervisor::OpenedChannel,
    events: vw_rpc::Subscription,
    held: bool,
}

/// Subscribe before closing the root channel. Vibe sends the initial snapshot in the response and publishes
/// subsequent changes only after that response, while `events` already buffers notifications.
async fn subscribe_for_release(
    shared: &Shared,
    session: &str,
    wait_for_held: bool,
) -> Result<ReleaseWatch, CoreError> {
    const WAIT: Duration = Duration::from_secs(10);
    let check = async {
        let channel = shared
            .supervisor
            .open_channel(WAIT)
            .await
            .map_err(|_| release_unconfirmed())?;
        let mut events = channel.conn.subscribe();
        let snapshot = channel
            .conn
            .request("session/lease/subscribe", json!({}))
            .await
            .map_err(|_| release_unconfirmed())?;
        let rows = snapshot["held"]
            .as_array()
            .ok_or_else(release_unconfirmed)?;
        let mut held = false;
        for row in rows {
            let id = row["sessionId"].as_str().ok_or_else(release_unconfirmed)?;
            if id == session {
                held = !row
                    .get("leaseHolder")
                    .ok_or_else(release_unconfirmed)?
                    .is_null();
                break;
            }
        }
        // Vibe can return a cached sweep from before this channel attached.
        // Wait within the setup budget for positive evidence before closing it.
        if wait_for_held && !held {
            wait_for_lease_event(&mut events, session, true).await?;
            held = true;
        }
        Ok(ReleaseWatch {
            _channel: channel,
            events,
            held,
        })
    };
    tokio::time::timeout(WAIT, check)
        .await
        .unwrap_or_else(|_| Err(release_unconfirmed()))
}

/// A channel-close ACK is insufficient. Wait for Vibe's own lease poll to report the release, then Stop can
/// report success. A failed later scan emits no false release event, and a lost stream fails closed.
async fn wait_for_native_release(mut watch: ReleaseWatch, session: &str) -> Result<(), CoreError> {
    if !watch.held {
        return Ok(());
    }
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_lease_event(&mut watch.events, session, false),
    )
    .await
    .unwrap_or_else(|_| Err(release_unconfirmed()))
}

async fn wait_for_lease_event(
    events: &mut vw_rpc::Subscription,
    session: &str,
    expected_held: bool,
) -> Result<(), CoreError> {
    loop {
        match events.recv().await {
            Some(Inbound::Notification(event))
                if event.method == "session/lease/updated"
                    && event.params["sessionId"].as_str() == Some(session) =>
            {
                let holder = event
                    .params
                    .get("leaseHolder")
                    .ok_or_else(release_unconfirmed)?;
                let held = !holder.is_null();
                if held == expected_held {
                    return Ok(());
                }
            }
            Some(Inbound::Notification(event)) if event.method == "session/lease/ended" => {
                return Err(release_unconfirmed());
            }
            None => return Err(release_unconfirmed()),
            Some(_) => {}
        }
    }
}

pub(super) fn release_unconfirmed() -> CoreError {
    CoreError::new(
        crate::ErrorCode::Timeout,
        "Vibe Work could not confirm that this chat is released yet. Try again in a moment.",
    )
}
