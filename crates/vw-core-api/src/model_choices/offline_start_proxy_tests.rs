//! A test HTTP proxy routes the reserved provider hostname to the fixture's real key proxy.
//! This exercises `HTTP_PROXY` without the supervisor's intentional loopback bypass; never resolves an external host.
use std::fmt::Write as _;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub(super) struct ProviderProxy(tokio::task::JoinHandle<()>);

impl ProviderProxy {
    pub(super) async fn start(bind: SocketAddr, target: SocketAddr) -> Self {
        let listener = TcpListener::bind(bind).await.unwrap();
        Self(tokio::spawn(async move {
            let mut children = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (stream, _) = accepted.unwrap();
                        children.spawn(forward(stream, target));
                    }
                    Some(completed) = children.join_next() => { completed.unwrap(); }
                }
            }
        }))
    }
}

impl Drop for ProviderProxy {
    fn drop(&mut self) {
        self.0.abort();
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
