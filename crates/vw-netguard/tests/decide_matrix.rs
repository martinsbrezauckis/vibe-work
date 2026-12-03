//! The decision about who may connect, for every way it answers today. This file calls only `decide_for`, so it holds
//! on the code before and after the typed decline was added: same result, same text, no second lookup.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/decide_cases.rs"]
mod cases;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use vw_netguard::decide::decide_for;
use vw_netguard::{Resolve, ResolveFuture};

/// Counts how often the guard looks a name up.
struct Counting(Arc<AtomicUsize>);
impl Resolve for Counting {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        self.0.fetch_add(1, Ordering::SeqCst);
        cases::Names.resolve(host, port)
    }
}

#[tokio::test]
async fn every_way_a_request_is_decided_keeps_its_result_and_text() {
    for (label, browser, host, expected) in cases::cases() {
        let looked_up = Arc::new(AtomicUsize::new(0));
        let resolver = Counting(looked_up.clone());
        let answer = decide_for(
            &resolver,
            &cases::Scopes { browser },
            host,
            443,
            None,
            false,
            false,
        )
        .await
        .map(|addresses| addresses[0].to_string());
        assert_eq!(answer, expected, "{label}");
        assert!(
            looked_up.load(Ordering::SeqCst) <= 1,
            "{label}: one lookup at most"
        );
    }
}
