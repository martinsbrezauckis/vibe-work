//! Old-API listener-to-capture regression: a guard-generated page is never a successful capture.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../../vw-browser/tests/support/mod.rs"]
mod support;
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use vw_browser::capture::{Target, parse};
use vw_browser::{Actor, Browser, Sessions};
use vw_netguard::{NetGuard, Resolve, ResolveFuture, Upstream};
use vw_preview::{OpenRequest, PageEvent, PreviewConfig, Rect};

struct Dns;
impl Resolve for Dns {
    fn resolve<'a>(&'a self, _: &'a str, port: u16) -> ResolveFuture<'a> {
        let ip: IpAddr = "93.184.215.14".parse().unwrap();
        Box::pin(async move { Ok(vec![SocketAddr::new(ip, port)]) })
    }
}
#[derive(Clone, Copy)]
enum Failure {
    DirectLocal,
    ProxyCloses,
}

async fn check(kind: Failure) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (name, page, local_port, proxy, proxy_task) = match kind {
        Failure::DirectLocal => {
            drop(listener);
            (
                "local",
                format!("http://{address}/"),
                Some(address.port()),
                None,
                None,
            )
        }
        Failure::ProxyCloses => {
            let task = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
            });
            (
                "proxy",
                "http://93.184.215.14/".to_owned(),
                None,
                Some(format!("http://{address}")),
                Some(task),
            )
        }
    };
    let guard = NetGuard::bind(Arc::new(Dns)).unwrap();
    guard.serve();
    let engine = support::PageEngine::new(false);
    let core = crate::offline_core::start_with(&format!("old-api-guard-page-{name}"), {
        let guard = guard.clone();
        let engine = engine.clone();
        move |config, dir| {
            let mut preview = PreviewConfig::new(dir.join("preview"));
            preview.memory_probe = Some(Arc::new(|| (Some(8), Some(4096))));
            preview.name_resolver = Some(Arc::new(|_| Ok(vec!["93.184.215.14".parse().unwrap()])));
            config.preview = Some(crate::previews::PreviewSetup {
                engine,
                config: preview,
                guard: Some(guard),
            });
        }
    })
    .await;
    // Core startup installs its configured routing, so set the test route afterwards.
    guard.set_upstream(Upstream::from_values(proxy.as_deref(), None, None, None));
    let service = core.shared.preview.as_ref().unwrap().service.clone();
    if let Some(port) = local_port {
        service.set_chat_servers(1, vec![port], Arc::new(move |asked| asked == port));
    }
    check_capture(service, engine, guard, page, local_port, proxy_task, name).await;
    core.shutdown().await;
}

async fn check_capture(
    service: vw_preview::PreviewService,
    engine: Arc<support::PageEngine>,
    guard: NetGuard,
    page: String,
    local_port: Option<u16>,
    proxy_task: Option<tokio::task::JoinHandle<()>>,
    name: &str,
) {
    service
        .open(OpenRequest {
            session_id: "old-api".into(),
            url: page.parse().unwrap(),
            allowed_ports: local_port.into_iter().collect(),
            downloads_dir: None,
            wait: true,
            lan: false,
        })
        .await
        .unwrap();
    service
        .layout(Some((
            "old-api".into(),
            Rect {
                x: 0.0,
                y: 0.0,
                width: 300.0,
                height: 200.0,
            },
        )))
        .await
        .unwrap();
    let label = service.page_mount("old-api").unwrap().label;
    let hooks = engine.hooks();
    let url: url::Url = page.parse().unwrap();
    assert!(hooks.allow_navigation(&label, &url));
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(guard.proxy_url_for_store("web", &label).unwrap()).unwrap())
        .build()
        .unwrap();
    let response = client.get(&page).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
    let html = response.text().await.unwrap();
    assert!(html.contains("<title>"), "{html}");
    if let Some(task) = proxy_task {
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("the configured proxy must receive the request")
            .expect("the proxy must close after its request head");
    }
    engine
        .eval(&format!(
            "document.open(); document.write({}); document.close(); true",
            json!(&html)
        ))
        .await;
    // Linux can admit a frame between the guard answer and the main-document commit.
    let frame = match local_port {
        Some(port) => format!("http://localhost:{port}/frame"),
        None => "http://93.184.215.15/frame".to_owned(),
    }
    .parse()
    .unwrap();
    assert!(hooks.allow_navigation(&label, &frame));
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url: url.clone(),
            document: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()
        }
    ));
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeFinished {
            url,
            document: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()
        }
    ));
    let dir = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!(
            "old-api-capture-proof-{name}-{}",
            std::process::id()
        ));
    std::fs::create_dir_all(&dir).unwrap();
    let browser = Browser::new(service, Arc::new(Sessions::default()));
    let outcome = browser
        .capture(
            "old-api",
            parse(&json!({"what":"design", "shotMethod":"stitch"})).unwrap(),
            Actor::User,
            Target {
                session_folder: &dir,
                fetch: &support::NoFetch,
            },
        )
        .await;
    let saved = std::fs::read_dir(dir.join("capture")).map_or(0, Iterator::count);
    eprintln!(
        "OLD_API_CAPTURE case={name} outcome={outcome:?}; saved_folders={saved}; guard_page_len={}",
        html.len()
    );
    let error = outcome
        .expect_err("the actual guard-generated error page was saved as a successful capture");
    assert_eq!(
        error.text,
        "While the page was loading, the network connection to its address failed. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again."
    );
    assert_eq!(saved, 0, "no complete capture should be saved");
}
#[tokio::test]
async fn old_api_guard_page_direct_refusal_is_not_a_capture() {
    check(Failure::DirectLocal).await;
}
#[tokio::test]
async fn old_api_guard_page_proxy_closing_before_head_is_not_a_capture() {
    check(Failure::ProxyCloses).await;
}
