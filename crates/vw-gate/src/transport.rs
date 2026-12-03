//! The gate's only way to reach Vibe: a one-method trait, implemented for the real connection and
//! for test fakes that record every frame.
//!
//! Depends on: vw-rpc (`Connection`, `RpcError`). Called by: gate.
//! Invariant: the gate never calls anything on the connection except `request`.

use std::future::Future;

use serde_json::Value;
use vw_rpc::{Connection, RpcError};

/// Sends one JSON-RPC request and returns its result.
pub trait Transport: Send + Sync {
    /// Sends `method` with `params` and waits for the answer.
    ///
    /// # Errors
    /// Whatever the underlying connection reports (remote error, timeout, dead server).
    fn request(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send;

    /// Sends only after capacity is reserved and `check` commits the frame. Transports that cannot
    /// provide this ordering fail closed rather than silently running a check before an async wait.
    ///
    /// # Errors
    /// A local error if checked sends are unsupported, or any transport/check error.
    fn request_checked<'a>(
        &'a self,
        method: &'a str,
        _params: Value,
        _check: vw_rpc::CommitCheck<'a>,
    ) -> impl Future<Output = Result<(Value, Option<u64>), RpcError>> + Send + 'a {
        async move {
            Err(RpcError::Local {
                method: method.to_owned(),
                source: Box::new(std::io::Error::other("checked sends are not supported")),
            })
        }
    }

    /// Sends exactly once, retaining the producing server generation when the transport knows it.
    ///
    /// # Errors
    /// Whatever the underlying connection reports.
    fn request_tagged(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<(Value, Option<u64>), RpcError>> + Send {
        async move {
            self.request(method, params)
                .await
                .map(|value| (value, None))
        }
    }
}

impl Transport for Connection {
    fn request(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send {
        Connection::request(self, method, params)
    }

    async fn request_checked<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        check: vw_rpc::CommitCheck<'a>,
    ) -> Result<(Value, Option<u64>), RpcError> {
        Connection::request_checked(self, method, params, check)
            .await
            .map(|value| (value, None))
    }
}
