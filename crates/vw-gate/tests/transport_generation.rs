//! Generation metadata travels only on an authorized gate call.

use std::future::{Future, ready};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::{Value, json};
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer, Gate, GateConfig, Transport};
use vw_rpc::RpcError;

struct Tagged(Arc<AtomicUsize>);
impl Transport for Tagged {
    fn request(&self, _: &str, _: Value) -> impl Future<Output = Result<Value, RpcError>> + Send {
        self.0.fetch_add(1, Ordering::SeqCst);
        ready(Ok(json!({"ok":true})))
    }

    fn request_tagged(
        &self,
        _: &str,
        _: Value,
    ) -> impl Future<Output = Result<(Value, Option<u64>), RpcError>> + Send {
        self.0.fetch_add(1, Ordering::SeqCst);
        ready(Ok((json!({"ok":true}), Some(7))))
    }
}

struct NoPrompt;
impl Confirmer for NoPrompt {
    fn confirm(&self, _: &ConfirmationRequest) -> impl Future<Output = Confirmation> + Send {
        ready(Confirmation::Declined)
    }
}

fn run<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(result) => result,
        std::task::Poll::Pending => panic!("test transport must answer immediately"),
    }
}

#[test]
fn tagged_call_still_authorises_and_sends_once() {
    let count = Arc::new(AtomicUsize::new(0));
    let gate = Gate::new(Tagged(count.clone()), NoPrompt, GateConfig::default());
    assert!(run(gate.call("unknown/method", json!({}), None)).is_err());
    assert!(run(gate.call("session/markAsUnseen", json!({}), None)).is_err());
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let reply = run(gate.call("session/markAsUnseen", json!({"sessionId":"s"}), None)).unwrap();
    assert_eq!(reply.result, json!({"ok":true}));
    assert_eq!(reply.generation, Some(7));
    assert_eq!(count.load(Ordering::SeqCst), 1);
}
