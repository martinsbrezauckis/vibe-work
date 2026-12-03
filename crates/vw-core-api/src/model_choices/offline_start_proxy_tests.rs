//! A test HTTP proxy routes the reserved provider hostname to the fixture's real key proxy.
//! This exercises `HTTP_PROXY` without the supervisor's intentional loopback bypass; never resolves an external host.
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A loopback address that refuses connections, with the socket that reserves its port for the caller.
///
/// A socket that is bound and never listens refuses connects, and holding it keeps another test from taking the
/// port. Whether a given stack really refuses is checked, not assumed: a candidate that accepts a connection (a stack
/// can connect a client to its own port, or let another socket share it) is dropped and the next one is tried.
pub(super) fn refusing_address() -> (socket2::Socket, SocketAddr) {
    for _ in 0..32 {
        let socket =
            socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket
            .bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .unwrap();
        let address = socket.local_addr().unwrap().as_socket().unwrap();
        if std::net::TcpStream::connect(address).is_err() {
            return (socket, address);
        }
    }
    panic!("none of 32 loopback ports refused a connection");
}

pub(super) struct ProviderProxy {
    listener: Arc<TcpListener>,
    task: tokio::task::JoinHandle<()>,
}

impl ProviderProxy {
    pub(super) fn serve(listener: Arc<TcpListener>, target: SocketAddr) -> Self {
        let accepting = Arc::clone(&listener);
        let task = tokio::spawn(async move {
            let mut children = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = accepting.accept() => {
                        let (stream, _) = accepted.unwrap();
                        children.spawn(forward(stream, target));
                    }
                    Some(completed) = children.join_next() => { completed.unwrap(); }
                }
            }
        });
        Self { listener, task }
    }

    pub(super) async fn stop_accepting(mut self) -> Arc<TcpListener> {
        self.task.abort();
        let _ = (&mut self.task).await;
        Arc::clone(&self.listener)
    }
}

impl Drop for ProviderProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn forward(mut client: TcpStream, target: SocketAddr) {
    let mut input = Vec::new();
    let mut chunk = [0_u8; 4096];
    let end = loop {
        let n = client.read(&mut chunk).await.unwrap();
        if n == 0 {
            return;
        }
        input.extend_from_slice(&chunk[..n]);
        assert!(input.len() <= 65_536, "proxy request header too large");
        if let Some(end) = input.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let headers = std::str::from_utf8(&input[..end]).unwrap();
    let mut lines = headers.split("\r\n");
    let request = lines.next().unwrap().split_whitespace().collect::<Vec<_>>();
    assert_eq!(request.len(), 3);
    let uri = reqwest::Url::parse(request[1]).unwrap();
    assert_eq!(uri.host_str(), Some("provider.invalid"));
    let query = uri
        .query()
        .map_or_else(String::new, |query| format!("?{query}"));
    let mut forwarded = format!("{} {}{} {}\r\n", request[0], uri.path(), query, request[2]);
    for line in lines.filter(|line| !line.is_empty()) {
        let name = line.split(':').next().unwrap();
        if !["host", "connection", "proxy-connection"]
            .iter()
            .any(|skip| name.eq_ignore_ascii_case(skip))
        {
            forwarded.push_str(line);
            forwarded.push_str("\r\n");
        }
    }
    write!(forwarded, "Host: {target}\r\nConnection: close\r\n\r\n").unwrap();
    let mut upstream = TcpStream::connect(target).await.unwrap();
    upstream.write_all(forwarded.as_bytes()).await.unwrap();
    upstream.write_all(&input[end..]).await.unwrap();
    // A closed client during Core shutdown is an expected end to a test connection.
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}
