//! Real routing changes withdraw manual-proxy tunnels on both listener kinds; replacements use the new route.
//! Uses loopback HTTP proxies and public checked fixture addresses, without desktop or provider state.
use super::*;
use base64::Engine as _;
use std::error::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Dns;
impl crate::Resolve for Dns {
    fn resolve<'a>(&'a self, _: &'a str, port: u16) -> crate::ResolveFuture<'a> {
        Box::pin(async move {
            Ok(vec![SocketAddr::new(
                std::net::Ipv4Addr::new(93, 184, 215, 14).into(),
                port,
            )])
        })
    }
}

#[derive(Clone, Copy)]
enum Change {
    Address,
    Credentials,
    Bypass,
}

async fn head(stream: &mut TcpStream) -> Result<String> {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        bytes.push(stream.read_u8().await?);
    }
    Ok(String::from_utf8(bytes)?)
}

async fn client(guard: &NetGuard) -> Result<TcpStream> {
    let endpoint = url::Url::parse(&guard.proxy_url())?;
    let password = endpoint.password().ok_or("missing fixture credential")?;
    let auth = base64::engine::general_purpose::STANDARD
        .encode(format!("{}:{password}", endpoint.username()));
    let mut client = TcpStream::connect(guard.addr()).await?;
    client.write_all(format!("CONNECT allowed.test:443 HTTP/1.1\r\nHost: allowed.test:443\r\nProxy-Authorization: Basic {auth}\r\n\r\n").as_bytes()).await?;
    Ok(client)
}

async fn accept(proxy: &TcpListener) -> Result<TcpStream> {
    Ok(tokio::time::timeout(Duration::from_secs(2), proxy.accept())
        .await??
        .0)
}

async fn response(client: &mut TcpStream, peer: &mut TcpStream) -> Result<()> {
    peer.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    assert!(head(client).await?.starts_with("HTTP/1.1 200"));
    Ok(())
}

async fn changed_manual_route(system_client: bool, change: Change) -> Result<()> {
    let first = TcpListener::bind("127.0.0.1:0").await?;
    let second = TcpListener::bind("127.0.0.1:0").await?;
    let guard = if system_client {
        NetGuard::bind_system_client(Arc::new(Dns))?
    } else {
        NetGuard::bind(Arc::new(Dns))?
    };
    let original = format!("http://alpha:before@{}", first.local_addr()?);
    let configure = |value: &str, bypass: Option<&str>| {
        guard.set_upstream(
            crate::Upstream::from_values(None, Some(value), None, bypass).with_system_resolver(),
        );
        guard.set_enabled(true);
    };
    configure(&original, None);
    guard.serve();
    let mut old_client = client(&guard).await?;
    let mut old_proxy = accept(&first).await?;
    assert!(
        head(&mut old_proxy)
            .await?
            .starts_with("CONNECT 93.184.215.14:443 ")
    );
    response(&mut old_client, &mut old_proxy).await?;
    old_client.write_all(b"before").await?;
    let mut initial = [0; 6];
    old_proxy.read_exact(&mut initial).await?;
    assert_eq!(&initial, b"before");

    let changed = match change {
        Change::Address => format!("http://alpha:before@{}", second.local_addr()?),
        Change::Credentials => format!("http://beta:after@{}", first.local_addr()?),
        Change::Bypass => original,
    };
    configure(
        &changed,
        matches!(change, Change::Bypass).then_some("elsewhere.test"),
    );
    // A stale connection must be closed, rather than forward this byte after the Save sequence.
    let _ = old_client.write_all(b"x").await;
    let mut byte = [0];
    let observed = tokio::time::timeout(Duration::from_secs(2), old_proxy.read(&mut byte)).await?;
    assert!(
        matches!(observed, Ok(0) | Err(_)),
        "a real routing change left the old manual tunnel forwarding"
    );
    let observed = tokio::time::timeout(Duration::from_secs(2), old_client.read(&mut byte)).await?;
    assert!(
        matches!(observed, Ok(0) | Err(_)),
        "old relay client remained open"
    );

    let mut next_client = client(&guard).await?;
    let selected = if matches!(change, Change::Address) {
        &second
    } else {
        &first
    };
    let mut next_proxy = accept(selected).await?;
    let next_head = head(&mut next_proxy).await?;
    let credentials = if matches!(change, Change::Credentials) {
        "beta:after"
    } else {
        "alpha:before"
    };
    let expected = base64::engine::general_purpose::STANDARD.encode(credentials);
    assert!(next_head.contains(&format!("Proxy-Authorization: Basic {expected}\r\n")));
    response(&mut next_client, &mut next_proxy).await?;
    next_client.write_all(b"new").await?;
    let mut request = [0; 3];
    next_proxy.read_exact(&mut request).await?;
    assert_eq!(&request, b"new");
    next_proxy.write_all(b"reply").await?;
    let mut reply = [0; 5];
    next_client.read_exact(&mut reply).await?;
    assert_eq!(&reply, b"reply");
    if matches!(change, Change::Address) {
        assert!(
            tokio::time::timeout(Duration::from_millis(30), first.accept())
                .await
                .is_err()
        );
    }
    guard.shutdown();
    Ok(())
}

#[tokio::test]
async fn changed_manual_address_closes_plain_tunnel() {
    changed_manual_route(false, Change::Address).await.unwrap();
}
#[tokio::test]
async fn changed_manual_address_closes_system_tunnel() {
    changed_manual_route(true, Change::Address).await.unwrap();
}
#[tokio::test]
async fn changed_manual_credentials_close_plain_tunnel() {
    changed_manual_route(false, Change::Credentials)
        .await
        .unwrap();
}
#[tokio::test]
async fn changed_manual_credentials_close_system_tunnel() {
    changed_manual_route(true, Change::Credentials)
        .await
        .unwrap();
}
#[tokio::test]
async fn changed_bypass_closes_plain_manual_tunnel() {
    changed_manual_route(false, Change::Bypass).await.unwrap();
}
#[tokio::test]
async fn changed_bypass_closes_system_manual_tunnel() {
    changed_manual_route(true, Change::Bypass).await.unwrap();
}
