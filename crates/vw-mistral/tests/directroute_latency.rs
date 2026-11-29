//! Offline transport comparison through the real `NetGuard` CONNECT listener and a fixed local TLS responder.
//! The pooled builder is a transport-only prototype; it has no route-epoch admission and is not production code.
#![cfg(all(feature = "proxy-transports", target_os = "linux"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use vw_netguard::upstream::{Error, ProxyResolver};
use vw_netguard::{NetGuard, Resolve, ResolveFuture, Upstream};

struct LocalDns;
impl Resolve for LocalDns {
    fn resolve<'a>(&'a self, _: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move { Ok(vec![SocketAddr::new("127.0.0.1".parse().unwrap(), port)]) })
    }
}

#[derive(Default)]
struct DirectRoute(AtomicUsize);
impl ProxyResolver for DirectRoute {
    fn resolve(&self, _: &str) -> Result<Vec<String>, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(vec!["direct://".to_owned()])
    }
}

fn tls() -> (tokio_rustls::TlsAcceptor, reqwest::Certificate) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};

    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["api.mistral.test".to_owned()])
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();
    let server = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(leaf.der().to_vec())],
        PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
    )
    .unwrap();
    (
        tokio_rustls::TlsAcceptor::from(Arc::new(server)),
        reqwest::Certificate::from_pem(ca.pem().as_bytes()).unwrap(),
    )
}

async fn responder() -> (
    SocketAddr,
    reqwest::Certificate,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let (acceptor, ca) = tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&accepted);
    let task = tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            count.fetch_add(1, Ordering::SeqCst);
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                loop {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        match tls.read_u8().await {
                            Ok(byte) => head.push(byte),
                            Err(_) => return,
                        }
                    }
                    if head
                        .windows(b"/concurrent".len())
                        .any(|window| window == b"/concurrent")
                    {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    if tls
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    (address, ca, accepted, task)
}

fn client(proxy: &str, ca: reqwest::Certificate, pooled: bool) -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let builder = reqwest::Client::builder()
        .tls_backend_rustls()
        .add_root_certificate(ca)
        .proxy(reqwest::Proxy::all(proxy).unwrap())
        .connect_timeout(Duration::from_secs(5))
        .pool_idle_timeout(Duration::from_secs(90))
        .http1_only();
    let builder = if pooled {
        builder
    } else {
        builder.pool_max_idle_per_host(0)
    };
    builder.build().unwrap()
}

async fn samples(client: &reqwest::Client, url: &str) -> Vec<f64> {
    let mut result = Vec::with_capacity(200);
    for _ in 0..200 {
        let start = Instant::now();
        let answer = client.get(url).send().await.unwrap().text().await.unwrap();
        assert_eq!(answer, "OK");
        result.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    result
}

async fn single_flight_samples(
    proxy: &str,
    ca: reqwest::Certificate,
    url: &str,
    width: usize,
) -> (Vec<f64>, usize) {
    let slots: Vec<_> = (0..4)
        .map(|_| {
            (
                client(proxy, ca.clone(), true),
                Arc::new(tokio::sync::Mutex::new(())),
            )
        })
        .collect();
    let overflow = client(proxy, ca, false);
    let mut times = Vec::with_capacity(200);
    let mut overflow_count = 0;
    for _ in 0..(200 / width) {
        let batch = (0..width).map(|_| {
            let choice = slots.iter().find_map(|(client, gate)| {
                gate.clone()
                    .try_lock_owned()
                    .ok()
                    .map(|held| (client, held))
            });
            let (chosen, held) = if let Some((client, held)) = choice {
                (client, Some(held))
            } else {
                overflow_count += 1;
                (&overflow, None)
            };
            async move {
                let start = Instant::now();
                let answer = chosen.get(url).send().await.unwrap().text().await.unwrap();
                assert_eq!(answer, "OK");
                drop(held);
                start.elapsed().as_secs_f64() * 1000.0
            }
        });
        times.extend(futures_util::future::join_all(batch).await);
    }
    (times, overflow_count)
}

fn summary(samples: &[f64]) -> serde_json::Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    serde_json::json!({
        "n": sorted.len(),
        "median_ms": f64::midpoint(sorted[99], sorted[100]),
        "max_ms": sorted[199],
        "raw_ms": samples,
    })
}

#[tokio::test]
#[ignore = "explicit local transport measurement"]
async fn fixed_tls_200_requests_old_vs_pooled_transport() {
    let (address, ca, accepted, server) = responder().await;
    let route = Arc::new(DirectRoute::default());
    let guard = NetGuard::bind_system_client(Arc::new(LocalDns)).unwrap();
    guard.set_upstream(Upstream::none().with_resolver(route.clone()));
    guard.serve();
    let url = format!("https://api.mistral.test:{}/", address.port());
    let proxy = guard.proxy_url();

    let old = samples(&client(&proxy, ca.clone(), false), &url).await;
    let old_connections = accepted.load(Ordering::SeqCst);
    let old_lookups = route.0.load(Ordering::SeqCst);
    let pooled = samples(&client(&proxy, ca.clone(), true), &url).await;
    let pooled_connections = accepted.load(Ordering::SeqCst) - old_connections;
    let pooled_lookups = route.0.load(Ordering::SeqCst) - old_lookups;
    let (four, four_overflow) =
        single_flight_samples(&proxy, ca.clone(), &format!("{url}concurrent"), 4).await;
    let four_connections = accepted.load(Ordering::SeqCst) - old_connections - pooled_connections;
    let four_lookups = route.0.load(Ordering::SeqCst) - old_lookups - pooled_lookups;
    let (eight, eight_overflow) =
        single_flight_samples(&proxy, ca, &format!("{url}concurrent"), 8).await;
    let eight_connections =
        accepted.load(Ordering::SeqCst) - old_connections - pooled_connections - four_connections;
    let eight_lookups =
        route.0.load(Ordering::SeqCst) - old_lookups - pooled_lookups - four_lookups;
    server.abort();
    guard.set_enabled(false);
    let report = serde_json::json!({
        "baseline": summary(&old),
        "pooled_transport": summary(&pooled),
        "baseline_upstream_connections": old_connections,
        "baseline_route_lookups": old_lookups,
        "pooled_upstream_connections": pooled_connections,
        "pooled_route_lookups": pooled_lookups,
        "four_concurrent": summary(&four),
        "four_connections": four_connections,
        "four_route_lookups": four_lookups,
        "four_overflow": four_overflow,
        "eight_concurrent": summary(&eight),
        "eight_connections": eight_connections,
        "eight_route_lookups": eight_lookups,
        "eight_overflow": eight_overflow,
        "median_added_ms": summary(&old)["median_ms"].as_f64().unwrap()
            - summary(&pooled)["median_ms"].as_f64().unwrap(),
    });
    println!("LOCAL_TLS_DIRECTROUTE {report}");
    assert_eq!(old_connections, 200);
    assert_eq!(old_lookups, 200);
    assert_eq!(pooled_connections, 1);
    assert_eq!(pooled_lookups, 1);
    assert_eq!(four_overflow, 0);
    assert_eq!(four_connections, 4);
    assert_eq!(four_lookups, 4);
    assert_eq!(eight_overflow, 100);
    assert_eq!(eight_connections, 104);
    assert_eq!(eight_lookups, 104);
}
