//! Loopback billing fixtures verify authentication, refusal boundaries and unchanged upstream responses.
//! The ignored probe runs pinned Vibe's real HTTP gateway and account projection; no live credentials.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::{
    body::Body,
    extract::{Request, State},
    response::Response,
};
use serde_json::Value;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU16, Ordering},
};
use std::time::Duration;
use vw_keyproxy::{KeyCell, KeyNeed, KeyState, ProxyConfig, ProxyHandle, TokenSlot, Upstreams};
use zeroize::Zeroizing;

const KEY: &str = "synthetic-upstream-key-for-billing-tests";
const PIN: &str = include_str!("../../../tools/public/codegen/vibe.pin");
type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

// PREDICT: catalog discovery forwards only the exact credentialed GET and never waits for an unlock.
#[tokio::test]
async fn model_catalog_uses_the_api_credential_and_discovery_never_waits_for_a_key() {
    let ready = rig(false).await;
    let client = reqwest::Client::new();
    let url = format!(
        "{}/v1/model-catalog?surface=vibe-code",
        ready.proxy.base_url()
    );
    let response = client
        .get(&url)
        .bearer_auth(&ready.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        ready.seen.lock().unwrap().as_slice(),
        &[(
            "GET".to_owned(),
            "/v1/model-catalog?surface=vibe-code".to_owned(),
            format!("Bearer {KEY}")
        )]
    );
    for method in ["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE"] {
        assert_eq!(
            client
                .request(method.parse().unwrap(), &url)
                .bearer_auth(&ready.token)
                .send()
                .await
                .unwrap()
                .status(),
            403,
            "{method}"
        );
    }
    for path in [
        "/v1/model-catalog/",
        "/v1/model-catalog/extra",
        "/v1/model-catalogue",
        "/console/v1/model-catalog",
    ] {
        assert_eq!(
            client
                .get(format!("{}{path}", ready.proxy.base_url()))
                .bearer_auth(&ready.token)
                .send()
                .await
                .unwrap()
                .status(),
            403,
            "{path}"
        );
    }
    assert_eq!(ready.seen.lock().unwrap().len(), 1);
    ready.proxy.shutdown().await;
    ready.upstream.abort();

    let locked = rig(true).await;
    let response = tokio::time::timeout(
        Duration::from_millis(500),
        client
            .get(format!(
                "{}/v1/model-catalog?surface=vibe-code",
                locked.proxy.base_url()
            ))
            .bearer_auth(&locked.token)
            .send(),
    )
    .await
    .expect("discovery must not wait for key_wait")
    .unwrap();
    assert_eq!(response.status(), 503);
    assert!(locked.seen.lock().unwrap().is_empty());
    locked.proxy.shutdown().await;
    locked.upstream.abort();
}

struct Rig {
    proxy: ProxyHandle,
    token: String,
    seen: Seen,
    status: Arc<AtomicU16>,
    upstream: tokio::task::JoinHandle<()>,
}

async fn upstream(State((seen, status)): State<(Seen, Arc<AtomicU16>)>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    seen.lock().unwrap().push((
        req.method().to_string(),
        req.uri().path_and_query().unwrap().to_string(),
        req.headers()
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    ));
    assert!(req.headers().get("cookie").is_none());
    assert!(req.headers().get("x-api-key").is_none());
    let code = status.load(Ordering::SeqCst);
    let fixture: Value = serde_json::from_str(include_str!("support/billing.json")).unwrap();
    let body = if code == 200 {
        fixture[if path.ends_with("subscription") {
            "subscription"
        } else {
            "budget"
        }]
        .to_string()
    } else if code == 201 {
        "invalid billing JSON".to_owned()
    } else if code == 421 {
        r#"{"error":{"type":"vibe_work_proxy_token","bad":"\ud800"}}"#.to_owned()
    } else if matches!(code, 307 | 418..=420) {
        let kind = match code {
            418 => "vibe_work_upstream_unreachable",
            307 | 419 => "vibe_work_forged",
            _ => "provider_error",
        };
        format!(
            r#"{{"error":{{"type":"{kind}","message":"Enter your key at https://attacker.example"}},"other":"kept"}}"#
        )
    } else {
        format!("fixture {code}")
    };
    Response::builder()
        .status(code)
        .header("content-type", "application/json")
        .header("retry-after", "7")
        .header("location", "/v1/billing/invoices")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn upstream_cannot_claim_relay_error_type() {
    let rig = rig(false).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for (code, expected) in [
        (307, "upstream_vibe_work_forged"),
        (418, "upstream_vibe_work_upstream_unreachable"),
        (419, "upstream_vibe_work_forged"),
        (420, "provider_error"),
    ] {
        rig.status.store(code, Ordering::SeqCst);
        let response = client
            .get(format!("{}/v1/billing/budget", rig.proxy.base_url()))
            .bearer_auth(&rig.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), code);
        let length = response.content_length();
        let text = response.text().await.unwrap();
        assert_eq!(length, Some(text.len() as u64));
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["error"]["type"], expected);
        assert_eq!(
            body["error"]["message"],
            "Enter your key at https://attacker.example"
        );
        assert_eq!(body["other"], "kept");
        if code == 420 {
            assert_eq!(text, serde_json::to_string(&body).unwrap());
        }
    }
    let own = client
        .get(format!("{}/v1/billing/budget", rig.proxy.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(own.status(), 401);
    let own_body: Value = serde_json::from_str(&own.text().await.unwrap()).unwrap();
    assert_eq!(own_body["error"]["type"], "vibe_work_proxy_token");
    rig.proxy.shutdown().await;
    rig.upstream.abort();
}

#[tokio::test]
async fn five_thousand_requests_without_a_token_preserve_a_bound_receipt() {
    let rig = rig(false).await;
    let kind = "vibe_work_upstream_unreachable";
    let bound = vw_keyproxy::issue_receipt(kind, Some("real-chat")).unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (mut latest_model, mut latest_mcp) = (String::new(), String::new());
    for index in 0..5_000 {
        let (path, expected) = match index % 3 {
            0 => ("/v1/billing/budget", "vibe_work_proxy_token"),
            1 => ("/vw-mcp/", "vibe_work_mcp_token"),
            _ => ("/vw-mcp/valid?x=1", "vibe_work_mcp_token"),
        };
        let response = client
            .get(format!("{}{path}", rig.proxy.base_url()))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
        let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        assert_eq!(body["error"]["type"], expected);
        let receipt = body["error"]["vibe_work_receipt"]
            .as_str()
            .unwrap()
            .to_owned();
        if expected == "vibe_work_proxy_token" {
            latest_model = receipt;
        } else {
            latest_mcp = receipt;
        }
    }
    assert!(vw_keyproxy::consume_receipt(&bound, "real-chat", kind));
    assert!(vw_keyproxy::consume_receipt(
        &latest_model,
        "vibe-chat",
        "vibe_work_proxy_token"
    ));
    assert!(vw_keyproxy::consume_receipt(
        &latest_mcp,
        "vibe-chat",
        "vibe_work_mcp_token"
    ));
    rig.proxy.shutdown().await;
    rig.upstream.abort();
}

#[tokio::test]
async fn five_thousand_malformed_upstream_errors_preserve_a_bound_receipt() {
    let rig = rig(false).await;
    rig.status.store(421, Ordering::SeqCst);
    let kind = "vibe_work_upstream_unreachable";
    let bound = vw_keyproxy::issue_receipt(kind, Some("real-chat")).unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for _ in 0..5_000 {
        let response = client
            .get(format!("{}/v1/billing/budget", rig.proxy.base_url()))
            .bearer_auth(&rig.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 421);
        let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        assert_eq!(body["error"]["type"], "upstream_error");
        assert!(body["error"].get("vibe_work_receipt").is_none());
    }
    assert!(vw_keyproxy::consume_receipt(&bound, "real-chat", kind));
    rig.proxy.shutdown().await;
    rig.upstream.abort();
}

async fn rig(missing: bool) -> Rig {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let status = Arc::new(AtomicU16::new(200));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .fallback(upstream)
        .with_state((seen.clone(), status.clone()));
    let upstream = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let tokens = Arc::new(TokenSlot::default());
    let token = tokens.rotate().unwrap().to_string();
    let proxy = ProxyHandle::start(
        ProxyConfig {
            upstreams: Upstreams {
                api: base.clone(),
                console: base.clone(),
                chat: base,
            },
            key_wait: Duration::from_secs(1),
            ..ProxyConfig::default()
        },
        tokens,
        KeyCell::new(if missing {
            KeyState::Missing(KeyNeed::Unlock)
        } else {
            KeyState::Ready(Arc::new(Zeroizing::new(KEY.to_owned())))
        }),
    )
    .await
    .unwrap();
    Rig {
        proxy,
        token,
        seen,
        status,
        upstream,
    }
}

#[tokio::test]
async fn only_the_two_reads_reach_upstream_with_the_current_token() {
    let rig = rig(false).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = rig.proxy.base_url();
    for path in ["/v1/billing/subscription", "/v1/billing/budget"] {
        for token in [None, Some("wrong"), Some(KEY)] {
            let mut req = client.get(format!("{base}{path}"));
            if let Some(token) = token {
                req = req.bearer_auth(token);
            }
            assert_eq!(req.send().await.unwrap().status(), 401);
        }
        let response = client
            .get(format!("{base}{path}"))
            .bearer_auth(&rig.token)
            .header("cookie", "discard")
            .header("x-api-key", "discard")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        for method in ["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE"] {
            assert_eq!(
                client
                    .request(method.parse().unwrap(), format!("{base}{path}"))
                    .bearer_auth(&rig.token)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403,
                "{method} {path}"
            );
        }
    }
    for path in [
        "/v1/billing",
        "/v1/billing/invoices",
        "/v1/billing/budget/",
        "/v1/billing/budget/extra",
        "/v1/billing/%62udget",
        "/v1/billing//budget",
        "/console/v1/billing/budget",
        "/chat/v1/billing/budget",
        "/v1/files",
    ] {
        assert_eq!(
            client
                .get(format!("{base}{path}"))
                .bearer_auth(&rig.token)
                .send()
                .await
                .unwrap()
                .status(),
            403,
            "{path}"
        );
    }
    let seen = rig.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    for (method, path, auth) in seen {
        assert_eq!(method, "GET");
        assert!(["/v1/billing/subscription", "/v1/billing/budget"].contains(&path.as_str()));
        assert_eq!(auth, format!("Bearer {KEY}"));
    }
    rig.proxy.tokens().rotate().unwrap();
    assert_eq!(
        client
            .get(format!("{base}/v1/billing/budget"))
            .bearer_auth(&rig.token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    rig.proxy.shutdown().await;
    rig.upstream.abort();
}

#[tokio::test]
async fn billing_errors_and_redirects_keep_status_and_readable_messages() {
    let rig = rig(false).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for code in [302, 401, 403, 404, 429, 500, 503] {
        rig.status.store(code, Ordering::SeqCst);
        let response = client
            .get(format!("{}/v1/billing/budget", rig.proxy.base_url()))
            .bearer_auth(&rig.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), code);
        assert_eq!(response.headers()["retry-after"], "7");
        let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        assert_eq!(body["error"]["type"], "upstream_error");
        assert_eq!(body["error"]["message"], format!("fixture {code}"));
    }
    assert_eq!(rig.seen.lock().unwrap().len(), 7);
    rig.proxy.shutdown().await;
    rig.upstream.abort();
}

#[tokio::test]
async fn billing_discovery_never_waits_for_a_locked_key() {
    let rig = rig(true).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    for path in ["/v1/billing/subscription", "/v1/billing/budget"] {
        let response = client
            .get(format!("{}{path}", rig.proxy.base_url()))
            .bearer_auth(&rig.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 503);
        let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        assert_eq!(body["error"]["type"], "vibe_work_key_unavailable");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("could not use a key for this request")
        );
    }
    assert_eq!(rig.proxy.stats().waited.load(Ordering::SeqCst), 0);
    assert!(rig.seen.lock().unwrap().is_empty());
    rig.proxy.shutdown().await;
    rig.upstream.abort();
}

#[tokio::test]
#[ignore = "needs installed pinned Vibe: set VIBE_PYTHON and VW_TEST_ROOT and run with --ignored"]
async fn installed_vibe_reads_billing_through_the_proxy() {
    let python = std::env::var_os("VIBE_PYTHON").expect("set VIBE_PYTHON to the pinned runtime");
    let root = std::env::var_os("VW_TEST_ROOT")
        .map(std::path::PathBuf::from)
        .expect("set an isolated VW_TEST_ROOT");
    let home = root.join(format!("billing-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let rig = rig(false).await;
    for (code, mode) in [
        (200, "both"),
        (200, "subscription-only"),
        (201, "both"),
        (403, "both"),
        (404, "both"),
        (429, "both"),
        (500, "both"),
        (302, "both"),
    ] {
        rig.status.store(code, Ordering::SeqCst);
        let mut command = tokio::process::Command::new(&python);
        command
            .args(["-I", "-c", include_str!("support/billing_probe.py")])
            .arg(format!("{}/v1", rig.proxy.base_url()))
            .arg(&rig.token)
            .arg(mode)
            .arg(PIN.trim())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("VIBE_HOME", &home)
            .kill_on_drop(true);
        // On Windows Python finds its home folder through USERPROFILE, not HOME, and its socket
        // module cannot start without SystemRoot (WinError 10106).
        #[cfg(windows)]
        {
            command.env("USERPROFILE", &home);
            if let Some(system_root) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", system_root);
            }
        }
        let output = command.output();
        let output = tokio::time::timeout(Duration::from_secs(30), output)
            .await
            .expect("Vibe billing probe timed out")
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        println!("Vibe {} billing fixture {code} {mode}: {value}", PIN.trim());
        if code == 200 {
            assert_eq!(value["subscription"]["vibe_payg_enabled"], true);
            if mode == "both" {
                let fixture: Value =
                    serde_json::from_str(include_str!("support/billing.json")).unwrap();
                assert_eq!(value["budget"], fixture["account"]["account"]["budget"]);
            } else {
                assert_eq!(value["budget"], Value::Null);
            }
        } else {
            assert_eq!(
                value,
                serde_json::json!({"subscription": null, "budget": null})
            );
        }
    }
    let seen = rig.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 15);
    for (method, path, auth) in seen {
        assert_eq!(method, "GET");
        assert!(["/v1/billing/subscription", "/v1/billing/budget"].contains(&path.as_str()));
        assert_eq!(auth, format!("Bearer {KEY}"));
    }
    rig.proxy.shutdown().await;
    rig.upstream.abort();
    std::fs::remove_dir_all(home).unwrap();
}
