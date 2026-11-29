//! Fixed, nonretryable JSON errors for the host-owned automatic proxy listener.
//! These types are not in the app refusal namespace and carry no relay receipt.

use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;

pub(super) async fn answer_lookup_failure(stream: &mut TcpStream) {
    answer_system_error(
        stream,
        "490 System Proxy Lookup Failed",
        "The system proxy could not be resolved.",
    )
    .await;
}

pub(super) async fn answer_system_error(stream: &mut TcpStream, status: &str, reason: &str) {
    let kind = if status.starts_with("490") {
        "proxy_lookup_failed"
    } else {
        "proxy_unreachable"
    };
    let body = serde_json::json!({"error": {"type": kind, "message": reason}, "object": "error"})
        .to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.shutdown().await;
}
