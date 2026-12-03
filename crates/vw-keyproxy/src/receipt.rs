//! One-use in-process receipts for relay-owned errors shown by the trusted UI command.
//! Issuers are the local model/MCP error constructors; the core consumes only for the matching chat.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_RECEIPTS: usize = 2048;
const MAX_PREAUTH_RECEIPTS: usize = 16;
const MAX_SESSION: usize = 128;
const MAX_KIND: usize = 128;
const LIFE: Duration = Duration::from_secs(120);

struct Receipt {
    session: Option<String>,
    kind: String,
    expires: Instant,
}

fn table() -> &'static Mutex<HashMap<String, Receipt>> {
    static TABLE: OnceLock<Mutex<HashMap<String, Receipt>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Wrong-token requests arrive before authentication, so they have their own capacity.
fn preauth_table() -> &'static Mutex<HashMap<String, Receipt>> {
    static TABLE: OnceLock<Mutex<HashMap<String, Receipt>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prune(table: &mut HashMap<String, Receipt>, now: Instant, capacity: usize) {
    table.retain(|_, entry| entry.expires > now);
    while table.len() >= capacity {
        let Some(oldest) = table
            .iter()
            .min_by_key(|(_, entry)| entry.expires)
            .map(|(id, _)| id.clone())
        else {
            break;
        };
        table.remove(&oldest);
    }
}

/// Registers a random 128-bit one-use id for a relay-produced error. Without session identity,
/// the first presenting chat may consume it; the two-minute life limits that early-error case.
/// Pre-auth wrong-token errors have a separate 16-entry lane, so unauthenticated callers cannot
/// evict receipts for accepted requests.
/// A failed random source or poisoned registry safely leaves the UI without a trusted receipt.
#[must_use]
pub fn issue_receipt(error_type: &str, session_id: Option<&str>) -> Option<String> {
    if error_type.len() > MAX_KIND || session_id.is_some_and(|id| id.len() > MAX_SESSION) {
        return None;
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).ok()?;
    let mut id = String::with_capacity(32);
    for byte in random {
        use std::fmt::Write as _;
        write!(&mut id, "{byte:02x}").ok()?;
    }
    let now = Instant::now();
    let preauth = matches!(error_type, "vibe_work_proxy_token" | "vibe_work_mcp_token")
        && session_id.is_none();
    let registry = if preauth { preauth_table() } else { table() };
    let mut entries = registry.lock().ok()?;
    prune(
        &mut entries,
        now,
        if preauth {
            MAX_PREAUTH_RECEIPTS
        } else {
            MAX_RECEIPTS
        },
    );
    if entries.contains_key(&id) {
        return None;
    }
    entries.insert(
        id.clone(),
        Receipt {
            session: session_id.map(str::to_owned),
            kind: error_type.to_owned(),
            expires: now + LIFE,
        },
    );
    Some(id)
}

/// Atomically consumes a receipt only for the same session and exact relay error type.
/// A forged, expired or already consumed id fails closed without revealing a reason.
#[must_use]
pub fn consume_receipt(receipt: &str, session_id: &str, error_type: &str) -> bool {
    if receipt.len() != 32 || session_id.is_empty() || session_id.len() > MAX_SESSION {
        return false;
    }
    let now = Instant::now();
    for registry in [table(), preauth_table()] {
        let Ok(mut entries) = registry.lock() else {
            return false;
        };
        entries.retain(|_, entry| entry.expires > now);
        if let Some(entry) = entries.get(receipt) {
            if entry.kind != error_type
                || entry
                    .session
                    .as_deref()
                    .is_some_and(|bound| bound != session_id)
            {
                return false;
            }
            return entries.remove(receipt).is_some();
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{LIFE, MAX_RECEIPTS, Receipt, consume_receipt, issue_receipt, prune, table};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    static PREAUTH_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn forged_cross_session_and_replayed_receipts_fail() {
        let _guard = PREAUTH_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!consume_receipt(
            &"0".repeat(32),
            "chat-a",
            "vibe_work_proxy_token"
        ));
        let receipt = issue_receipt("vibe_work_proxy_token", Some("chat-a"))
            .unwrap_or_else(|| panic!("test random source failed"));
        assert!(!consume_receipt(
            &receipt,
            "chat-b",
            "vibe_work_proxy_token"
        ));
        assert!(!consume_receipt(&receipt, "chat-a", "vibe_work_proxy_path"));
        assert!(consume_receipt(&receipt, "chat-a", "vibe_work_proxy_token"));
        assert!(!consume_receipt(
            &receipt,
            "chat-a",
            "vibe_work_proxy_token"
        ));
        let unbound = issue_receipt("vibe_work_proxy_token", None)
            .unwrap_or_else(|| panic!("test random source failed"));
        assert!(consume_receipt(&unbound, "chat-a", "vibe_work_proxy_token"));
        assert!(!consume_receipt(
            &unbound,
            "chat-b",
            "vibe_work_proxy_token"
        ));
    }

    #[test]
    fn expired_and_evicted_receipts_fail_closed() {
        assert_eq!(LIFE, Duration::from_secs(120));
        let expired = issue_receipt("vibe_work_proxy_token", Some("chat-a"))
            .unwrap_or_else(|| panic!("test random source failed"));
        {
            let mut entries = table()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries
                .get_mut(&expired)
                .unwrap_or_else(|| panic!("missing receipt"))
                .expires = Instant::now();
        }
        assert!(!consume_receipt(
            &expired,
            "chat-a",
            "vibe_work_proxy_token"
        ));

        let now = Instant::now();
        let mut entries = HashMap::new();
        for index in 0..MAX_RECEIPTS {
            entries.insert(
                format!("{index:032x}"),
                Receipt {
                    session: Some("chat-a".to_owned()),
                    kind: "vibe_work_proxy_token".to_owned(),
                    expires: now + Duration::from_secs(index as u64 + 1),
                },
            );
        }
        prune(&mut entries, now, MAX_RECEIPTS);
        assert_eq!(entries.len(), MAX_RECEIPTS - 1);
        assert!(!entries.contains_key(&format!("{:032x}", 0)));
    }

    #[test]
    fn two_chats_can_consume_their_own_receipts_at_once() {
        let kind = "vibe_work_upstream_unreachable";
        let a = issue_receipt(kind, Some("chat-a"))
            .unwrap_or_else(|| panic!("test random source failed"));
        let b = issue_receipt(kind, Some("chat-b"))
            .unwrap_or_else(|| panic!("test random source failed"));
        let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
        let left_gate = std::sync::Arc::clone(&gate);
        let right_gate = std::sync::Arc::clone(&gate);
        let a_for_left = a.clone();
        let b_for_left = b.clone();
        let left = std::thread::spawn(move || {
            left_gate.wait();
            assert!(!consume_receipt(&b_for_left, "chat-a", kind));
            assert!(consume_receipt(&a_for_left, "chat-a", kind));
        });
        let right = std::thread::spawn(move || {
            right_gate.wait();
            assert!(!consume_receipt(&a, "chat-b", kind));
            assert!(consume_receipt(&b, "chat-b", kind));
        });
        left.join().unwrap_or_else(|_| panic!("left chat failed"));
        right.join().unwrap_or_else(|_| panic!("right chat failed"));
    }

    #[test]
    fn unauthenticated_flood_does_not_evict_a_bound_receipt() {
        let _guard = PREAUTH_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let kind = "vibe_work_upstream_unreachable";
        let bound = issue_receipt(kind, Some("real-chat"))
            .unwrap_or_else(|| panic!("test random source failed"));
        for _ in 0..5_000 {
            let _ = issue_receipt("vibe_work_proxy_token", None);
        }
        assert!(consume_receipt(&bound, "real-chat", kind));
    }

    /// The MCP forwarder's wrong-token refusal has its own kind but the same unauthenticated caller.
    #[test]
    fn unauthenticated_mcp_token_flood_does_not_evict_a_bound_receipt() {
        let _guard = PREAUTH_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let kind = "vibe_work_upstream_unreachable";
        let bound = issue_receipt(kind, Some("real-chat"))
            .unwrap_or_else(|| panic!("test random source failed"));
        let mut latest = String::new();
        for _ in 0..5_000 {
            latest = issue_receipt("vibe_work_mcp_token", None)
                .unwrap_or_else(|| panic!("test random source failed"));
        }
        assert!(consume_receipt(&bound, "real-chat", kind));
        assert!(consume_receipt(&latest, "chat-a", "vibe_work_mcp_token"));
        assert!(!consume_receipt(&latest, "chat-a", "vibe_work_mcp_token"));
    }
}
