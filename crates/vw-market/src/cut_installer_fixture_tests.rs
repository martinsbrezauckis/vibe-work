//! Loopback fixtures for the Cut-only response policy, using the real HTTP client.

use super::{download_client, response, stream};
use reqwest::{StatusCode, Url};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

type FixtureResult<T> = Result<T, Box<dyn std::error::Error>>;

fn serve(hops: usize) -> FixtureResult<(Url, mpsc::Receiver<String>)> {
    let server = TcpListener::bind("127.0.0.1:0")?;
    server.set_nonblocking(true)?;
    let origin = Url::parse(&format!("http://{}/latest", server.local_addr()?))?;
    let asset = origin.join("/asset")?;
    let extra = origin.join("/extra")?;
    let fourth = origin.join("/fourth")?;
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let Ok((mut stream, _)) = server.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            // Windows accepted sockets inherit the listener's nonblocking mode.
            if stream.set_nonblocking(false).is_err()
                || stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .is_err()
            {
                return;
            }
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                return;
            }
            let Some(path) = line.split_whitespace().nth(1).map(str::to_owned) else {
                return;
            };
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) if line == "\r\n" => break,
                    Ok(_) => {}
                }
            }
            if send.send(path.clone()).is_err() {
                return;
            }
            let message = match path.as_str() {
                "/latest" => format!(
                    "HTTP/1.1 302 Found\r\nLocation: {asset}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                ),
                "/asset" if hops > 1 => format!(
                    "HTTP/1.1 302 Found\r\nLocation: {extra}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                ),
                "/extra" if hops > 2 => format!(
                    "HTTP/1.1 302 Found\r\nLocation: {fourth}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                ),
                "/chunks" => "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nfix\r\n4\r\nture\r\n0\r\n\r\n".to_owned(),
                "/short" => "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nfixture".to_owned(),
                "/empty" => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
                _ => "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nfixture".to_owned(),
            };
            if stream.write_all(message.as_bytes()).is_err() {
                return;
            }
        }
    });
    Ok((origin, receive))
}

fn client() -> FixtureResult<reqwest::Client> {
    // An explicit fixture proxy excludes environment and system routing. The shared route
    // bypasses it for loopback, the only destination of these requests.
    let settings = vw_mistral::network::NetworkSettings::default()
        .with("ALL_PROXY", Some("http://127.0.0.1:9".to_owned()));
    Ok(download_client(
        &settings,
        vw_mistral::tls_builder().timeout(Duration::from_secs(2)),
    )?)
}

#[tokio::test]
async fn two_approved_hops_fetch_the_asset() -> FixtureResult<()> {
    let (origin, requests) = serve(2)?;
    let allowed = [origin.join("/asset")?, origin.join("/extra")?];
    let (result, _) = response(&client()?, origin, |hop, status, location| {
        allowed
            .get(hop)
            .filter(|url| status == StatusCode::FOUND && url.as_str() == location)
            .cloned()
    })
    .await?;
    assert_eq!(result.bytes().await?.as_ref(), b"fixture");
    assert_eq!(requests.recv()?, "/latest");
    assert_eq!(requests.recv()?, "/asset");
    assert_eq!(requests.recv()?, "/extra");
    Ok(())
}

#[tokio::test]
async fn an_unapproved_second_hop_is_never_followed() -> FixtureResult<()> {
    let (origin, requests) = serve(2)?;
    let asset = origin.join("/asset")?;
    let result = response(&client()?, origin, |hop, status, location| {
        (hop == 0 && status == StatusCode::FOUND && location == asset.as_str())
            .then(|| asset.clone())
    })
    .await;
    assert!(result.is_err());
    assert_eq!(requests.recv()?, "/latest");
    assert_eq!(requests.recv_timeout(Duration::from_secs(1))?, "/asset");
    assert!(requests.recv_timeout(Duration::from_millis(100)).is_err());
    Ok(())
}

#[tokio::test]
async fn the_third_redirect_is_never_followed() -> FixtureResult<()> {
    let (origin, requests) = serve(3)?;
    let result = response(&client()?, origin, |_, _, location| {
        Url::parse(location).ok()
    })
    .await;
    assert!(result.is_err());
    for path in ["/latest", "/asset", "/extra"] {
        assert_eq!(requests.recv_timeout(Duration::from_secs(1))?, path);
    }
    assert!(requests.recv_timeout(Duration::from_millis(100)).is_err());
    Ok(())
}

#[tokio::test]
async fn verifies_the_stream_limit_and_exact_complete_bytes() -> FixtureResult<()> {
    for (cap, accepted) in [(7, true), (6, false)] {
        let (origin, _requests) = serve(1)?;
        let (answer, _) = response(&client()?, origin.join("/asset")?, |_, _, _| None).await?;
        let mut data = Vec::new();
        let result = stream(answer, &mut data, cap).await;
        assert_eq!(result.is_ok(), accepted);
        if accepted {
            assert_eq!(data, b"fixture");
        } else {
            assert_eq!(data, [0_u8; 0]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn refuses_incomplete_empty_and_oversize_chunked_transfers() -> FixtureResult<()> {
    for (path, cap) in [("/chunks", 6), ("/short", 12), ("/empty", 12)] {
        let (origin, _requests) = serve(1)?;
        let (answer, _) = response(&client()?, origin.join(path)?, |_, _, _| None).await?;
        let mut data = Vec::new();
        assert!(stream(answer, &mut data, cap).await.is_err(), "{path}");
    }
    Ok(())
}
