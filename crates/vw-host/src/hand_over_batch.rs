//! The batch-id counter of the hand-over inbox: its limits and how a stored value is read back.
//! Depends on: serde. Called by: `hand_over` (the names file and `take_batch`).
//! Invariant: ids are exact JavaScript integers (at most [`MAX_BATCH`]) and are never reissued.

use serde::Deserialize;

/// The largest batch id ever issued: ids travel to the window as JavaScript numbers, exact up to 2^53 - 1.
pub const MAX_BATCH: u64 = (1 << 53) - 1;

/// Where the counter restarts when it cannot be read but entries were loaded: far above any id a run has issued.
pub const SALVAGED_BATCH: u64 = 1 << 52;

pub(crate) fn first_batch() -> u64 {
    1
}

/// A stored counter that is not a plain non-negative integer, or is beyond [`MAX_BATCH`], is treated as exhausted
/// (`MAX_BATCH + 1`): no further id is issued, so nothing is ever acknowledged by a reused or inexact id.
pub(crate) fn lenient_batch<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u64, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_u64()
        .map_or(MAX_BATCH + 1, |n| n.min(MAX_BATCH + 1)))
}
