//! A catalog endpoint that accepts connections and never answers costs one fetch and a short wait per action.
//! Uses the real pinned Vibe and a loopback listener; no model request runs.
use super::*;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

const REFUSAL: &str = "Vibe Work could not confirm your saved default model yet. Choose a model for this chat, or restart Vibe Work. Your message is still here.";
/// What an external start may wait for its refusal: the cap on the refreshing read plus the reads around it.
const FEW_SECONDS: Duration = Duration::from_millis(3500);

/// Accepts every connection and never answers. Counts catalog requests and how many are open at once.
struct Blackhole {
    log: Arc<Mutex<Vec<String>>>,
    requests: Arc<AtomicUsize>,
    most_open: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Blackhole {
    fn serve(listener: Arc<TcpListener>) -> Self {
        let requests = Arc::new(AtomicUsize::new(0));
        let open = Arc::new(AtomicUsize::new(0));
        let most_open = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::new()));
        let origin = Instant::now();
        let seen_log = Arc::clone(&log);
        let (counted, now_open, peak) = (
            Arc::clone(&requests),
            Arc::clone(&open),
            Arc::clone(&most_open),
        );
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let (counted, now_open, peak) = (
                    Arc::clone(&counted),
                    Arc::clone(&now_open),
                    Arc::clone(&peak),
                );
                let seen_log = Arc::clone(&seen_log);
                tokio::spawn(async move {
                    let mut head = [0_u8; 256];
                    let read = stream.read(&mut head).await.unwrap_or(0);
                    if !head[..read].starts_with(b"GET /v1/model-catalog") {
                        // Anything else is held open too; only catalog fetches are counted.
                        let _ = stream.read(&mut head).await;
                        return;
                    }
                    counted.fetch_add(1, Ordering::SeqCst);
                    seen_log
                        .lock()
                        .unwrap()
                        .push(format!("open@{:.1}s", origin.elapsed().as_secs_f32()));
                    let nth = now_open.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(nth, Ordering::SeqCst);
                    // Never answers: this ends only when the client gives up and closes.
                    while stream.read(&mut head).await.unwrap_or(0) > 0 {}
                    now_open.fetch_sub(1, Ordering::SeqCst);
                    seen_log
                        .lock()
                        .unwrap()
                        .push(format!("closed@{:.1}s", origin.elapsed().as_secs_f32()));
                });
            }
        });
        Self {
            log,
            requests,
            most_open,
            task,
        }
    }

    fn fetches(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

async fn timed(core: &crate::Core, params: Value) -> (Value, Duration) {
    let started = Instant::now();
    let reply = call(core, "config/read", params).await;
    (reply, started.elapsed())
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One unreachable catalog crosses every action that re-reads it.
async fn blackholed_catalog_costs_one_fetch_and_a_few_seconds_per_action() {
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
    let initial = LocalModelApi::serve_catalog(Arc::clone(&listener));
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    for dir in [
        &work,
        &root.path().join("vibe-home"),
        &root.path().join("home"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'zai-glm-5-3-flash'\n",
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &initial).await;
    initial.task.abort();
    let _ = initial.task.await;
    let hole = Blackhole::serve(Arc::clone(&listener));
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();

    let (offline, startup) = timed(&core, json!({})).await;
    assert_eq!(offline["config"]["activeModelPinned"], false, "{offline}");
    assert_eq!(
        offline["savedDefaultUnresolved"]["alias"],
        "zai-glm-5-3-flash"
    );
    let at_start = hole.fetches();

    // The new-chat Send reads the lobby once and then refuses. The read itself keeps Vibe's own wait on a missing
    // catalog, which is why the window stops waiting for it (see the window's own test).
    let before = hole.fetches();
    let (send, send_wait) = timed(&core, json!({"refreshModelCatalog":true})).await;
    assert_eq!(send["config"]["activeModelPinned"], false, "{send}");
    let send_fetches = hole.fetches() - before;
    assert!(
        send_fetches <= 1,
        "one action started {send_fetches} fetches"
    );

    // The next action starts at most one fetch of its own, and never beside one still running.
    let before = hole.fetches();
    let (_, menu_wait) = timed(&core, json!({"refreshModelCatalog":true})).await;
    let menu_fetches = hole.fetches() - before;
    assert!(
        menu_fetches <= 1,
        "one action started {menu_fetches} fetches"
    );

    // A Debug API start reads twice (once plain, once refreshing) and refuses without a chat.
    let before = hole.fetches();
    let chats = call(&core, "session/list", json!({})).await;
    let started = Instant::now();
    let refused = core
        .execute(
            crate::Origin::DebugApi,
            crate::Command::StartSession {
                agent_config: Some(json!({"cwd":work,"trustWorkspace":true})),
            },
        )
        .await
        .unwrap_err();
    let start_wait = started.elapsed();
    assert_eq!(refused.message, REFUSAL);
    let start_fetches = hole.fetches() - before;
    assert!(
        start_fetches <= 1,
        "one action started {start_fetches} fetches"
    );
    assert_eq!(
        call(&core, "session/list", json!({})).await["items"],
        chats["items"]
    );
    assert_eq!(
        hole.most_open.load(Ordering::SeqCst),
        1,
        "fetches never ran side by side"
    );
    eprintln!(
        "CATALOG_BLACKHOLE startup={startup:?} startup_fetches={at_start} send_wait={send_wait:?} send_fetches={send_fetches} \
         next_action_wait={menu_wait:?} next_action_fetches={menu_fetches} debug_start_refusal={start_wait:?} \
         debug_start_fetches={start_fetches} fetches_in_total={} most_open_at_once={} listener_log={:?}",
        hole.fetches(),
        hole.most_open.load(Ordering::SeqCst),
        hole.log.lock().unwrap()
    );
    assert!(start_wait < FEW_SECONDS, "start waited {start_wait:?}");

    // The connection comes back while a fetch to the dead one may still run: a later action confirms the default.
    hole.task.abort();
    let _ = hole.task.await;
    let api = LocalModelApi::serve_catalog(listener);
    let mut actions = 0;
    let recovered = loop {
        actions += 1;
        let (read, _) = timed(&core, json!({"refreshModelCatalog":true})).await;
        if read["config"]["activeModelPinned"] == true {
            break read;
        }
        assert!(
            actions < 4,
            "the default stayed unconfirmed after {actions} actions: {read}"
        );
    };
    assert!(recovered["savedDefaultUnresolved"].is_null(), "{recovered}");
    eprintln!("CATALOG_BLACKHOLE_RECOVERY actions_until_confirmed={actions}");
    api.task.abort();
    core.shutdown().await;
    keys.shutdown().await;
}
