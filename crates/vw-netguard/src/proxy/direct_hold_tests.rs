//! Direct streams that only the system route decided follow the proxy-detection hold, for every guard
//! (the host's relay and the built-in browser), and a changed result cuts them. Loopback sockets and
//! fake resolvers only; each test has its own gate, so parallel tests are never paused or cut.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::route_hold::OwnGate;
use std::future::{Future, poll_fn};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct Answer(Vec<String>);
impl ProxyResolver for Answer {
    fn resolve(&self, _: &str) -> Result<Vec<String>, Error> {
        Ok(self.0.clone())
    }
}

struct NotifyingAnswer {
    answer: Vec<String>,
    started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}
impl ProxyResolver for NotifyingAnswer {
    fn resolve(&self, _: &str) -> Result<Vec<String>, Error> {
        self.started
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .send(())
            .unwrap();
        Ok(self.answer.clone())
    }
}

fn target() -> url::Url {
    url::Url::parse("http://allowed.test/").unwrap()
}

/// What a guard builds when no Settings proxy applies: the system route decides, here with a direct answer.
fn automatic() -> Upstream {
    Upstream::none().with_resolver(Arc::new(Answer(vec!["direct://".into()])))
}

async fn within(wait: u64, what: &str, work: impl std::future::Future<Output = ()>) {
    assert!(
        tokio::time::timeout(Duration::from_millis(wait), work)
            .await
            .is_ok(),
        "{what}"
    );
}

#[tokio::test]
async fn a_direct_connect_waits_for_the_proxy_detection_result() {
    let gate = OwnGate::new();
    let hold = gate.hold();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let connecting =
        tokio::spawn(async move { automatic().open(&target(), false, &[address]).await });
    let early = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
    drop(hold);
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), connecting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let opened_early = early.is_ok();
    let (mut peer, _) = match early {
        Ok(accepted) => accepted.unwrap(),
        Err(_) => listener.accept().await.unwrap(),
    };
    stream.write_all(b"y").await.unwrap();
    assert_eq!(peer.read_u8().await.unwrap(), b'y');
    assert!(
        !opened_early,
        "a direct socket opened before the detection result"
    );
}

#[tokio::test]
async fn an_open_direct_stream_pauses_during_detection_and_resumes_when_nothing_changed() {
    let gate = OwnGate::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (mut stream, _) = automatic()
        .open(&target(), false, &[address])
        .await
        .unwrap();
    let (mut peer, _) = listener.accept().await.unwrap();
    let hold = gate.hold();
    peer.write_all(b"reply").await.unwrap();
    let read_paused = tokio::time::timeout(Duration::from_millis(30), stream.read_u8())
        .await
        .is_err();
    let write_paused = tokio::time::timeout(Duration::from_millis(30), stream.write_all(b"ask"))
        .await
        .is_err();
    drop(hold);
    assert!(read_paused, "a reply arrived while detection was running");
    assert!(write_paused, "a request left while detection was running");
    within(2000, "the stream did not resume", async {
        let mut reply = [0; 5];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"reply");
        stream.write_all(b"ask").await.unwrap();
        let mut ask = [0; 3];
        peer.read_exact(&mut ask).await.unwrap();
        assert_eq!(&ask, b"ask");
    })
    .await;
}

#[tokio::test]
async fn a_proxy_found_by_detection_cuts_an_open_direct_stream() {
    let gate = OwnGate::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (mut stream, _) = automatic()
        .open(&target(), false, &[address])
        .await
        .unwrap();
    let (mut peer, _) = listener.accept().await.unwrap();
    let hold = gate.hold();
    peer.write_all(b"old").await.unwrap();
    gate.revoke();
    drop(hold);
    assert!(
        stream.write_all(b"secret").await.is_err(),
        "an old direct stream sent bytes after a proxy appeared"
    );
    assert!(
        stream.read_u8().await.is_err(),
        "an old direct stream delivered bytes after a proxy appeared"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.read_u8())
            .await
            .is_err(),
        "bytes reached the old peer"
    );
}

#[tokio::test]
async fn withdrawn_direct_connect_does_not_try_an_old_proxy_route() {
    let gate = OwnGate::new();
    let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (started, observed) = tokio::sync::oneshot::channel();
    let resolver = NotifyingAnswer {
        answer: vec![
            "direct://".into(),
            format!("http://{}", proxy.local_addr().unwrap()),
        ],
        started: std::sync::Mutex::new(Some(started)),
    };
    let upstream = Upstream::none().with_resolver(Arc::new(resolver));
    let hold = gate.hold();
    let address = direct.local_addr().unwrap();
    let mut connecting =
        tokio::spawn(async move { upstream.open(&target(), false, &[address]).await });
    tokio::time::timeout(Duration::from_secs(2), observed)
        .await
        .unwrap()
        .unwrap();
    gate.revoke();
    drop(hold);
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            result = &mut connecting => {
                assert!(result.unwrap().is_err(), "unexpected successful open after withdrawal");
            }
            accepted = proxy.accept() => {
                accepted.unwrap();
                connecting.abort();
                panic!("old proxy accepted a connection after withdrawal");
            }
        }
    })
    .await
    .expect("a withdrawn connect did not finish");
}

#[tokio::test]
async fn streams_that_do_not_use_the_system_route_are_not_held() {
    let gate = OwnGate::new();
    let url = target();
    for case in 0..3 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let proxy = format!("http://{address}");
        let upstream = match case {
            // A saved bypass entry: direct without asking the system.
            0 => Upstream::from_values(None, None, None, Some("allowed.test"))
                .with_resolver(Arc::new(Answer(vec!["direct://".into()]))),
            // A Settings proxy wins over the system route.
            1 => Upstream::from_values(Some(&proxy), None, None, None)
                .with_resolver(Arc::new(Answer(vec!["direct://".into()]))),
            // The system route selected a proxy.
            _ => Upstream::none().with_resolver(Arc::new(Answer(vec![proxy.clone()]))),
        };
        let hold = gate.hold();
        let checked = [address];
        let mut opening = std::pin::pin!(upstream.open(&url, false, &checked));
        // Withdraw the held system route after each poll. A connect or stream
        // that took a permit would be cut even if the hold's watchdog expires
        // while the loopback socket is becoming ready.
        let (mut stream, _) = poll_fn(|cx| {
            let result = opening.as_mut().poll(cx);
            gate.revoke();
            result
        })
        .await
        .unwrap_or_else(|error| panic!("case {case}: opening followed the held route: {error:?}"));
        let (mut peer, _) = listener.accept().await.unwrap();
        stream.write_all(b"x").await.unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), b'x');
        drop(hold);
    }
}

#[tokio::test]
async fn a_connect_withdrawn_by_a_changed_probe_reports_the_route_change_and_tries_nothing_else() {
    let gate = OwnGate::new();
    let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let direct_address = direct.local_addr().unwrap();
    // The system's list: direct first, then a proxy. A stale list must not be walked after a withdrawal.
    let routes = vec![
        "direct://".into(),
        format!("http://{}", proxy.local_addr().unwrap()),
    ];
    let (started, observed) = tokio::sync::oneshot::channel();
    let upstream = Upstream::none().with_resolver(Arc::new(NotifyingAnswer {
        answer: routes,
        started: std::sync::Mutex::new(Some(started)),
    }));
    let hold = gate.hold();
    let mut connecting = tokio::spawn(async move {
        upstream
            .open(&target(), false, &[direct_address])
            .await
            .map(|_| ())
    });
    // The opener acquires its permit before entering the resolver.
    tokio::time::timeout(Duration::from_secs(2), observed)
        .await
        .expect("the system resolver was not called")
        .unwrap();
    gate.revoke();
    drop(hold);
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            result = &mut connecting => result.unwrap(),
            accepted = proxy.accept() => {
                accepted.unwrap();
                connecting.abort();
                panic!("old proxy accepted a connection after withdrawal");
            }
        }
    })
    .await
    .expect("a withdrawn connect did not finish");
    assert_ne!(
        result,
        Ok(()),
        "unexpected successful open after withdrawal"
    );
    assert_eq!(result, Err(Error::RouteChanged), "wrong withdrawal error");
    assert_eq!(
        Error::RouteChanged.state(),
        "The network route changed while the request was opening, so nothing was sent. Try again."
    );
    for (name, listener) in [("direct", &direct), ("proxy", &proxy)] {
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err(),
            "{name}: a socket opened after the route changed"
        );
    }
}
