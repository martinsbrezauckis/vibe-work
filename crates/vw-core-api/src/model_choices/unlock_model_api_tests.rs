//! Loopback catalog and model endpoint for the pinned Vibe unlock, approval and Retry regressions.
//! Records requests with synthetic credentials only; used by the parent runtime test modules.
use super::*;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn local_completion(request: &Value, first_request: bool) -> (&'static str, &'static str, String) {
    if first_request
        && request["stream"] == true
        && request["messages"]
            .to_string()
            .contains("retry-controlled-failure")
    {
        return (
            "503 Service Unavailable",
            "application/json",
            json!({"error": {
                "message":"controlled first-turn failure", "type":"server_error"
            }})
            .to_string(),
        );
    }
    let model = request["model"].as_str().unwrap_or(SAVED);
    let last = request["messages"].as_array().and_then(|all| all.last());
    let (delta, approval) = approval_fixture::delta(last);
    if request["stream"] == true {
        let chunk = json!({"id":"unlockpick-local","object":"chat.completion.chunk","created":1,
            "model":model,"choices":[{"index":0,"delta":delta,"finish_reason":if approval {"tool_calls"} else {"stop"}}],
            "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}});
        (
            "200 OK",
            "text/event-stream",
            format!("data: {chunk}\n\ndata: [DONE]\n\n"),
        )
    } else {
        let answer = json!({"id":"unlockpick-local","object":"chat.completion","created":1,
            "model":model,"choices":[{"index":0,"message":{"role":"assistant","content":"OK"},
            "finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}});
        ("200 OK", "application/json", answer.to_string())
    }
}

fn local_catalog() -> (&'static str, &'static str, String) {
    let models = [SAVED, OTHER, "mistral-large-4-0", "zai-glm-5-3-flash"].map(|id| {
        json!({"id":id,"label":id,"provider":"mistral",
            "max_context_length":32768,
            "capabilities":{"completion_chat":true,"function_calling":true},
            "parameters":{"reasoning":["none","low","high"]}})
    });
    (
        "200 OK",
        "application/json",
        json!({"models":models}).to_string(),
    )
}

fn captured_completion(
    body: Value,
    captured: &Mutex<Vec<Value>>,
    arrivals: &tokio::sync::Notify,
) -> (&'static str, &'static str, String) {
    let mut requests = captured.lock().unwrap();
    let first = !requests.iter().any(|seen| seen["stream"] == true);
    let response = local_completion(&body, first);
    requests.push(body);
    drop(requests);
    arrivals.notify_waiters();
    response
}

fn spawn_local_model_api(
    listener: TcpListener,
    catalog: bool,
    captured: Arc<Mutex<Vec<Value>>>,
    seen_routes: Arc<Mutex<Vec<String>>>,
    saved_auth: Arc<AtomicU64>,
    other_auth: Arc<AtomicU64>,
    arrivals: Arc<tokio::sync::Notify>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let captured = Arc::clone(&captured);
            let seen_routes = Arc::clone(&seen_routes);
            let saved_auth = Arc::clone(&saved_auth);
            let other_auth = Arc::clone(&other_auth);
            let arrivals = Arc::clone(&arrivals);
            tokio::spawn(async move {
                let mut input = Vec::new();
                let mut buffer = [0_u8; 8192];
                let header = loop {
                    let Ok(n) = stream.read(&mut buffer).await else {
                        return;
                    };
                    if n == 0 || input.len() + n > 262_144 {
                        return;
                    }
                    input.extend_from_slice(&buffer[..n]);
                    if let Some(end) = input.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                        break end + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&input[..header]).into_owned();
                let route = headers.lines().next().unwrap_or_default();
                let method_path = route
                    .split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ");
                seen_routes.lock().unwrap().push(method_path);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                while input.len() < header + length {
                    let Ok(n) = stream.read(&mut buffer).await else {
                        return;
                    };
                    if n == 0 || input.len() + n > 262_144 {
                        return;
                    }
                    input.extend_from_slice(&buffer[..n]);
                }
                let (status, content_type, body) = if route.starts_with("POST ") {
                    // Retain only the match, never a credential header or its value.
                    let has_test_key = headers.lines().any(|line| {
                        line.trim()
                            .eq_ignore_ascii_case(&format!("authorization: Bearer {TEST_KEY}"))
                    });
                    if let Ok(body) =
                        serde_json::from_slice::<Value>(&input[header..header + length])
                    {
                        if has_test_key && body["model"] == SAVED {
                            saved_auth.fetch_add(1, Ordering::Relaxed);
                        }
                        if has_test_key && body["model"] == OTHER {
                            other_auth.fetch_add(1, Ordering::Relaxed);
                        }
                        captured_completion(body, &captured, &arrivals)
                    } else {
                        ("400 Bad Request", "application/json", "{}".to_owned())
                    }
                } else if catalog && route.starts_with("GET /v1/model-catalog?") {
                    local_catalog()
                } else {
                    ("200 OK", "application/json", json!({"data":[]}).to_string())
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    })
}

pub(super) struct LocalModelApi {
    pub(super) base: String,
    pub(super) requests: Arc<Mutex<Vec<Value>>>,
    pub(super) routes: Arc<Mutex<Vec<String>>>,
    pub(super) authorized_saved: Arc<AtomicU64>,
    pub(super) authorized_other: Arc<AtomicU64>,
    model_arrived: Arc<tokio::sync::Notify>,
    pub(super) task: tokio::task::JoinHandle<()>,
}

impl LocalModelApi {
    pub(super) async fn start() -> Self {
        Self::start_with_catalog(false).await
    }

    pub(super) async fn start_with_catalog(catalog: bool) -> Self {
        Self::start_with_catalog_on(catalog, "127.0.0.1:0").await
    }

    pub(super) async fn start_with_catalog_on(catalog: bool, bind: &str) -> Self {
        let listener = TcpListener::bind(bind).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let routes = Arc::new(Mutex::new(Vec::new()));
        let authorized_saved = Arc::new(AtomicU64::new(0));
        let authorized_other = Arc::new(AtomicU64::new(0));
        let model_arrived = Arc::new(tokio::sync::Notify::new());
        let task = spawn_local_model_api(
            listener,
            catalog,
            Arc::clone(&requests),
            Arc::clone(&routes),
            Arc::clone(&authorized_saved),
            Arc::clone(&authorized_other),
            Arc::clone(&model_arrived),
        );
        Self {
            base,
            requests,
            routes,
            authorized_saved,
            authorized_other,
            model_arrived,
            task,
        }
    }

    pub(super) async fn wait_for_model_request(&self) -> Value {
        self.wait_for(SAVED).await
    }

    pub(super) async fn wait_for(&self, model: &str) -> Value {
        let answer = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let arrived = self.model_arrived.notified();
                tokio::pin!(arrived);
                // Register before checking the condition so a concurrent arrival
                // wakes every waiter without a check/registration gap.
                let _ = arrived.as_mut().enable();
                if let Some(request) = self
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|request| request["model"] == model)
                    .cloned()
                {
                    return request;
                }
                arrived.await;
            }
        })
        .await;
        answer.unwrap_or_else(|_| {
            let observed: Vec<(Value, Value)> = self
                .requests
                .lock()
                .unwrap()
                .iter()
                .map(|request| {
                    (
                        request["model"].clone(),
                        request["reasoning_effort"].clone(),
                    )
                })
                .collect();
            panic!("no local request for model {model}; observed model/effort pairs: {observed:?}")
        })
    }
}

#[tokio::test(start_paused = true)]
async fn model_request_wait_follows_arrival_without_advancing_a_timer() {
    use std::future::Future;
    use std::task::Poll;

    let api = LocalModelApi::start().await;
    let wait = api.wait_for_model_request();
    tokio::pin!(wait);
    std::future::poll_fn(|cx| {
        assert!(wait.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    let request = json!({"model":SAVED,"stream":true});
    captured_completion(request.clone(), &api.requests, &api.model_arrived);
    let observed = std::future::poll_fn(|cx| match wait.as_mut().poll(cx) {
        Poll::Ready(value) => Poll::Ready(value),
        Poll::Pending => panic!("recorded request did not wake its waiter"),
    })
    .await;
    assert_eq!(observed, request);
    api.task.abort();
}

#[tokio::test(start_paused = true)]
async fn model_request_waiters_observe_their_own_models_in_reverse_order() {
    use std::future::Future;
    use std::task::Poll;

    let api = LocalModelApi::start().await;
    let saved = api.wait_for(SAVED);
    let other = api.wait_for(OTHER);
    tokio::pin!(saved, other);
    std::future::poll_fn(|cx| {
        assert!(saved.as_mut().poll(cx).is_pending());
        assert!(other.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    let other_request = json!({"model":OTHER,"stream":true});
    captured_completion(other_request.clone(), &api.requests, &api.model_arrived);
    std::future::poll_fn(|cx| {
        assert!(saved.as_mut().poll(cx).is_pending());
        match other.as_mut().poll(cx) {
            Poll::Ready(value) => assert_eq!(value, other_request),
            Poll::Pending => panic!("another model's waiter consumed the arrival signal"),
        }
        Poll::Ready(())
    })
    .await;
    let saved_request = json!({"model":SAVED,"stream":true});
    captured_completion(saved_request.clone(), &api.requests, &api.model_arrived);
    std::future::poll_fn(|cx| {
        match saved.as_mut().poll(cx) {
            Poll::Ready(value) => assert_eq!(value, saved_request),
            Poll::Pending => panic!("saved model waiter did not receive its own request"),
        }
        Poll::Ready(())
    })
    .await;
    api.task.abort();
}
