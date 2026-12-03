//! Cross-chat ambiguous guard log versus the real capture media listener and manifest.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../../vw-browser/tests/support/mod.rs"]
mod support;
use super::CoreFetch;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use vw_browser::capture::{Fetch, FetchFuture, Target, parse};
use vw_browser::{Actor, Browser, Sessions};
use vw_netguard::{NetGuard, Resolve, ResolveFuture, Upstream};
use vw_preview::{MountId, OpenRequest, PreviewConfig, Rect};

struct ChangingDns(AtomicUsize);
impl Resolve for ChangingDns {
    fn resolve<'a>(&'a self, _: &'a str, port: u16) -> ResolveFuture<'a> {
        let ip = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            "10.0.0.1"
        } else {
            "93.184.215.14"
        };
        Box::pin(async move { Ok(vec![SocketAddr::new(ip.parse().unwrap(), port)]) })
    }
}
struct RecordingFetch {
    inner: CoreFetch,
    error: Mutex<Option<String>>,
}
impl Fetch for RecordingFetch {
    fn bind_page(&self, mount: &MountId) -> Result<(), String> {
        self.inner.bind_page(mount)
    }
    fn fetch<'a>(&'a self, session: &'a str, url: &'a str, max: u64) -> FetchFuture<'a> {
        Box::pin(async move {
            let result = self.inner.fetch(session, url, max).await;
            if let Err(error) = &result {
                *self.error.lock().unwrap() = Some(error.clone());
            }
            result
        })
    }
    fn capture_refusal(&self) -> Option<String> {
        self.inner.capture_refusal()
    }
}

#[tokio::test]
async fn ambiguous_site_refusal_cannot_reach_media_result_or_manifest() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let proxy_task = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        stream
            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let guard = NetGuard::bind(Arc::new(ChangingDns(AtomicUsize::new(0)))).unwrap();
    guard.serve();
    let engine = support::PageEngine::new(false);
    let core = crate::offline_core::start_with("capture-ambiguous-policy", {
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
    guard.set_upstream(Upstream::from_values(
        Some(&format!("http://{address}")),
        None,
        None,
        None,
    ));
    let service = core.shared.preview.as_ref().unwrap().service.clone();
    service
        .open(OpenRequest {
            session_id: "chat-b".into(),
            url: "https://other.example/".parse().unwrap(),
            allowed_ports: vec![],
            downloads_dir: None,
            wait: true,
            lan: false,
        })
        .await
        .unwrap();
    service
        .set_site_answer("https://other.example", Some(vw_preview::SiteAnswer::Block))
        .unwrap();
    let other_label = service.page_mount("chat-b").unwrap().label;
    service
        .open(OpenRequest {
            session_id: "chat-a".into(),
            url: "https://first.example/".parse().unwrap(),
            allowed_ports: vec![],
            downloads_dir: None,
            wait: true,
            lan: false,
        })
        .await
        .unwrap();
    service
        .layout(Some((
            "chat-a".into(),
            Rect {
                x: 0.0,
                y: 0.0,
                width: 300.0,
                height: 200.0,
            },
        )))
        .await
        .unwrap();
    let label = service.page_mount("chat-a").unwrap().label;
    engine
        .eval("document.head.innerHTML += '<link rel=icon href=http://private.test/media.png>';")
        .await;
    let fetch = RecordingFetch {
        inner: CoreFetch::new(&core.shared, service.clone()).unwrap(),
        error: Mutex::new(None),
    };
    let (reached, waiting) = tokio::sync::oneshot::channel();
    let (resume, release) = tokio::sync::oneshot::channel();
    *fetch.inner.before_send.lock().unwrap() = Some((reached, release));
    let interference_guard = guard.clone();
    let interference = tokio::spawn(async move {
        waiting.await.unwrap();
        // Two live chats make the listener's refusal key None; chat B's blocked origin produces site-bearing detail.
        let proxy_url = interference_guard
            .proxy_url_for_store("web", &label)
            .unwrap();
        interference_guard
            .proxy_url_for_store("web", &other_label)
            .unwrap();
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(proxy_url).unwrap())
            .build()
            .unwrap();
        let response = client
            .get("http://private.test/media.png")
            .header("Origin", "https://other.example")
            .header("Sec-Fetch-Dest", "iframe")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
        let log = interference_guard.refusals_since(0);
        assert!(
            log.iter().any(|r| r.key.is_none()
                && r.host == "private.test"
                && r.reason.contains("https://other.example")),
            "{log:?}"
        );
        resume.send(()).unwrap();
    });
    let dir = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("ambiguous-media-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let browser = Browser::new(service, Arc::new(Sessions::default()));
    let result = browser
        .capture(
            "chat-a",
            parse(&json!({"what":"media"})).unwrap(),
            Actor::User,
            Target {
                session_folder: &dir,
                fetch: &fetch,
            },
        )
        .await;
    interference.await.unwrap();
    proxy_task.await.unwrap();
    let returned = fetch
        .error
        .lock()
        .unwrap()
        .clone()
        .expect("media fetch attempted");
    let expected = "The browser did not open this address because of a network access rule.";
    assert!(result.is_ok(), "{result:?}");
    let folders: Vec<_> = std::fs::read_dir(dir.join("capture"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.path().is_dir())
        .collect();
    let manifest = std::fs::read_to_string(folders[0].path().join("media.json")).unwrap();
    assert!(
        returned.contains(expected) && manifest.contains(expected),
        "returned={returned}\nmanifest={manifest}"
    );
    assert!(!returned.contains("other.example") && !manifest.contains("other.example"));
    core.shutdown().await;
}
