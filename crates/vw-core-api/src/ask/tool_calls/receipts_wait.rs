//! Reported receipt lifetime accounting while another approval or question in the chat tree waits.
//! Depends on `ask::Service` records and `stop_tree::family`. Called by `receipts::take`.

use super::{Shared, receipts::NOT_STARTED_BY_VIBE};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// Refusal when an announced call waited behind a chat prompt and still exceeded its run window after.
pub(crate) const WAIT_EXPIRED: &str = "Not run: this tool call waited too long after another approval in this chat and expired. Ask the user to try this action again.";

/// Verifies that `announced_at` stays within `lifetime` after excluding any time another approval or
/// question in `owner`'s chat tree was waiting on a person.
pub(super) fn check(
    shared: &Shared,
    owner: &str,
    tool: &str,
    announced_at: Option<Instant>,
    lifetime: Duration,
) -> Result<(), String> {
    let Some(at) = announced_at else {
        tracing::warn!(
            tool = %tool,
            announced = false,
            "tool decision refused: no running Vibe call of its chat carries it"
        );
        return Err(NOT_STARTED_BY_VIBE.into());
    };
    let elapsed = at.elapsed();
    if elapsed <= lifetime {
        return Ok(());
    }
    let paused = paused_duration(shared, owner, elapsed);
    if elapsed.saturating_sub(paused) <= lifetime {
        return Ok(());
    }
    tracing::warn!(
        tool = %tool,
        announced = true,
        elapsed_ms = to_ms(elapsed),
        paused_ms = to_ms(paused),
        "tool decision expired past reported lifetime"
    );
    if paused.is_zero() {
        Err(NOT_STARTED_BY_VIBE.into())
    } else {
        Err(WAIT_EXPIRED.into())
    }
}

fn to_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn paused_duration(shared: &Shared, owner: &str, elapsed: Duration) -> Duration {
    let elapsed_ms = to_ms(elapsed);
    if elapsed_ms == 0 {
        return Duration::ZERO;
    }
    let now_ms = shared.asks.now_ms();
    let window_start = now_ms.saturating_sub(elapsed_ms);
    let family: BTreeSet<String> = crate::stop_tree::family(shared, owner)
        .into_iter()
        .collect();
    let mut intervals = collect_intervals(shared, &family, window_start, now_ms);
    Duration::from_millis(merged_span_ms(&mut intervals))
}

fn collect_intervals(
    shared: &Shared,
    family: &BTreeSet<String>,
    window_start: u64,
    now_ms: u64,
) -> Vec<(u64, u64)> {
    let in_family = |session: Option<&str>| session.is_some_and(|s| family.contains(s));
    let mut intervals = Vec::new();
    for ask in shared.asks.list() {
        if in_family(ask.session.as_deref()) {
            push_clamped(&mut intervals, ask.opened_at, now_ms, window_start, now_ms);
        }
    }
    for record in shared.asks.records() {
        if in_family(record.ask.session.as_deref()) {
            push_clamped(
                &mut intervals,
                record.ask.opened_at,
                record.closed_at,
                window_start,
                now_ms,
            );
        }
    }
    intervals
}

fn push_clamped(
    intervals: &mut Vec<(u64, u64)>,
    opened_at: u64,
    closed_at: u64,
    window_start: u64,
    now_ms: u64,
) {
    let start = opened_at.max(window_start);
    let end = closed_at.min(now_ms);
    if start < end {
        intervals.push((start, end));
    }
}

fn merged_span_ms(intervals: &mut [(u64, u64)]) -> u64 {
    intervals.sort_unstable();
    let mut total = 0_u64;
    let mut current: Option<(u64, u64)> = None;
    for &(start, end) in intervals.iter() {
        match current {
            Some((cur_start, cur_end)) if start <= cur_end => {
                current = Some((cur_start, cur_end.max(end)));
            }
            Some((cur_start, cur_end)) => {
                total = total.saturating_add(cur_end.saturating_sub(cur_start));
                current = Some((start, end));
            }
            None => {
                current = Some((start, end));
            }
        }
    }
    if let Some((cur_start, cur_end)) = current {
        total = total.saturating_add(cur_end.saturating_sub(cur_start));
    }
    total
}
