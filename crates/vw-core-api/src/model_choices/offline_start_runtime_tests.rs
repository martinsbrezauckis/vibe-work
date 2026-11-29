//! Offline startup and a dead HTTP proxy keep the saved default waiting until an online restart.
//! Uses the existing pinned-runtime, synthetic vault and loopback provider fixtures; no real credentials.
use super::*;

#[path = "offline_start_proxy_tests.rs"]
mod proxy;

const REFUSAL: &str = "The saved model for this chat cannot be checked because Vibe Work has no model list from Mistral yet. If Vibe Work could not reach Mistral when it started, check the network or proxy settings and restart Vibe Work once the connection is back.";

#[tokio::test]
async fn offline_start_restart_sentence_with_closed_provider() {
    for policy in ["accept-edits", "auto-approve"] {
        scenario(policy, false).await;
    }
}

#[tokio::test]
async fn offline_start_restart_sentence_with_dead_proxy() {
    for policy in ["accept-edits", "auto-approve"] {
        scenario(policy, true).await;
    }
}

#[tokio::test]
async fn closed_proxy_keeps_saved_medium_visible_without_a_false_notice() {
    for policy in ["accept-edits", "auto-approve"] {
        let api = LocalModelApi::start_with_catalog(true).await;
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        std::fs::write(
            root.path().join("vibe-home/config.toml"),
            format!("enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
                enable_model_catalog = true\nactive_model = 'mistral-medium-latest'\ndefault_approval_policy = '{policy}'\n"),
        ).unwrap();
        let keys = isolated_keys(root.path(), &api).await;
        let socket =
            socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket
            .bind(
                &"127.0.0.1:0"
                    .parse::<std::net::SocketAddr>()
                    .unwrap()
                    .into(),
            )
            .unwrap();
        let closed = socket.local_addr().unwrap().as_socket().unwrap();
        assert!(std::net::TcpStream::connect(closed).is_err());
        let core = proxy_core(root.path(), &work, &keys, &format!("http://{closed}")).await;
        core.register_picked_folder(&work).unwrap();
        let offline = call(&core, "config/read", json!({})).await;
        assert_eq!(
            offline["savedDefaultUnresolved"]["alias"],
            "mistral-medium-latest"
        );
        let one = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
        let two = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
        let private = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
        core.shared
            .model_choices
            .records
            .update(&private, |record| {
                record.remembered = Some(crate::model_choices::Choice {
                    alias: "mistral-medium-latest".into(),
                    name: "private-medium".into(),
                    display_name: "Private collision".into(),
                    provider: "private".into(),
                    provider_key: "private-route".into(),
                    effort: "high".into(),
                });
            })
            .unwrap();
        for id in [&one, &two] {
            let mut early = json!({"config":offline["config"]});
            crate::model_choices::pending_runtime(&core.shared, id, &mut early);
            assert_eq!(
                early["modelChoiceUnconfirmed"]["alias"], "mistral-medium-latest",
                "{early}"
            );
            assert_eq!(early["modelChoiceUnconfirmed"]["provider"], "mistral");
            assert_eq!(
                early["modelChoiceUnconfirmed"]["displayName"],
                "Mistral Medium 3.5"
            );
            assert!(
                !early["config"]["validationWarnings"]
                    .as_array()
                    .is_some_and(|warnings| warnings
                        .iter()
                        .any(|warning| warning.as_str().is_some_and(|text| text
                            .contains("'mistral-medium-latest' is not available — running"))))
            );
            let read = call(&core, "runtime/read", json!({"sessionId":id})).await;
            let runtime = &read["runtime"];
            assert_eq!(
                runtime["modelChoiceUnconfirmed"]["alias"], "mistral-medium-latest",
                "{read}"
            );
            assert_eq!(
                runtime["modelChoiceUnconfirmed"]["displayName"],
                "Mistral Medium 3.5"
            );
            assert!(
                !runtime["config"]["validationWarnings"]
                    .as_array()
                    .is_some_and(|warnings| warnings
                        .iter()
                        .any(|warning| warning.as_str().is_some_and(|text| text
                            .contains("'mistral-medium-latest' is not available — running"))))
            );
        }
        core.shutdown().await;
        keys.shutdown().await;
        api.task.abort();
    }
}

#[tokio::test]
async fn reachable_catalog_missing_saved_default_keeps_the_warning() {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'mistral-medium-latest'\n",
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let id = defaultpin_restart_runtime_tests::new_chat(&core, &work, "accept-edits").await;
    let ready = call(&core, "session/ready/wait", json!({"sessionId":id})).await;
    assert_eq!(ready["ready"], true, "{ready}");
    let _ = call(
        &core,
        "config/reload",
        json!({"sessionId":id,"reloadRuntime":true}),
    )
    .await;
    let read = call(&core, "runtime/read", json!({"sessionId":id})).await;
    let view = &read["runtime"];
    assert!(
        view["config"]["models"].as_array().is_some_and(|rows| rows
            .iter()
            .any(|row| matches!(row["source"].as_str(), Some("catalog" | "growthbook")))),
        "reachable control did not receive account rows: {read}"
    );
    assert!(view["modelChoiceUnconfirmed"].is_null(), "{read}");
    assert!(
        view["config"]["validationWarnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().any(|warning| warning
                .as_str()
                .is_some_and(|text| text.contains("'mistral-medium-latest' is not available")))),
        "reachable missing-model warning disappeared: {read}"
    );
    core.shutdown().await;
    keys.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn offline_mistral_catalog_keeps_a_private_provider_fallback() {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'zai-glm-5-3-flash'\n",
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    api.task.abort();
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let id = defaultpin_restart_runtime_tests::new_chat(&core, &work, "accept-edits").await;
    core.shared
        .model_choices
        .records
        .update(&id, |record| {
            record.remembered = Some(crate::model_choices::Choice {
                alias: "private-model".into(),
                name: "private-model".into(),
                display_name: "Private model".into(),
                effort: "high".into(),
                provider: "private".into(),
                provider_key: "private-route".into(),
            });
        })
        .unwrap();
    let warning = "Model 'private-model' is not available: provider 'private' is not configured — running 'Mistral Large 4'. Pick another model to stop this notice.";
    let mut runtime = json!({"config":{"activeModelPinned":false,"models":[],
        "validationWarnings":[warning]}});
    crate::model_choices::pending_runtime(&core.shared, &id, &mut runtime);
    assert!(runtime["modelChoiceUnconfirmed"].is_null(), "{runtime}");
    assert_eq!(runtime["config"]["validationWarnings"], json!([warning]));
    core.shutdown().await;
    keys.shutdown().await;
}

#[tokio::test]
async fn project_model_with_medium_alias_keeps_its_fallback_notice() {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let project = work.join(".vibe");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'mistral-medium-latest'\n",
    )
    .unwrap();
    std::fs::write(
        project.join("config.toml"),
        "[[models]]\nalias = 'mistral-medium-latest'\nname = 'private-medium'\n\
         provider = 'llamacpp'\nthinking = 'high'\n",
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket
        .bind(
            &"127.0.0.1:0"
                .parse::<std::net::SocketAddr>()
                .unwrap()
                .into(),
        )
        .unwrap();
    let closed = socket.local_addr().unwrap().as_socket().unwrap();
    let core = proxy_core(root.path(), &work, &keys, &format!("http://{closed}")).await;
    core.register_picked_folder(&work).unwrap();
    let id = defaultpin_restart_runtime_tests::new_chat(&core, &work, "accept-edits").await;
    let read = call(&core, "runtime/read", json!({"sessionId":id})).await;
    let config = &read["runtime"]["config"];
    assert!(
        config["models"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| {
                row["alias"] == "mistral-medium-latest"
                    && row["name"] == "private-medium"
                    && row["source"] == "project"
            })),
        "project alias was not in the real runtime: {read}"
    );
    let warning = "Model 'mistral-medium-latest' is not available — running 'Mistral Large 4'. Pick another model to stop this notice.";
    let mut projected = json!({"config": config});
    // A raw publication can report the fallback before its checked project pin.
    projected["config"]["activeModelPinned"] = json!(false);
    projected["config"]["activeModel"] = json!({"alias":"mistral-large-4-0"});
    projected["config"]["validationWarnings"] = json!([warning]);
    crate::model_choices::pending_runtime(&core.shared, &id, &mut projected);
    assert!(projected["modelChoiceUnconfirmed"].is_null(), "{projected}");
    assert_eq!(projected["config"]["validationWarnings"], json!([warning]));
    core.shutdown().await;
    keys.shutdown().await;
    api.task.abort();
}

async fn proxy_core(
    root: &Path,
    work: &Path,
    keys: &Arc<vw_keys::KeyService>,
    proxy: &str,
) -> crate::Core {
    let mut supervisor = core_config(root, work);
    supervisor
        .extra_env
        .extend(vw_keys::vibe_env("http://provider.invalid"));
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        supervisor.extra_env.push((name.into(), proxy.into()));
    }
    supervisor.extra_env.push(("NO_PROXY".into(), "".into()));
    Box::pin(crate::Core::start(
        supervisor,
        keys.secret_provider(),
        NoPrompt,
        crate::CoreConfig {
            keys: Some(Arc::clone(keys)),
            sessions_dir: Some(root.join("sessions")),
            instructions: crate::InstructionsConfig {
                cli_home: Some(root.join("cli")),
            },
            ..crate::CoreConfig::default()
        },
    ))
    .await
    .unwrap()
}

#[allow(clippy::too_many_lines)] // One unchanged app state crosses failed launch, restored network and restart.
async fn scenario(policy: &str, dead_proxy: bool) {
    let api = LocalModelApi::start_with_catalog(true).await;
    let endpoint = api.base.trim_start_matches("http://").to_owned();
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    let text = format!(
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
        enable_model_catalog = true\nactive_model = 'zai-glm-5-3-flash'\ndefault_approval_policy = '{policy}'\n"
    );
    let config = root.path().join("vibe-home/config.toml");
    std::fs::write(&config, &text).unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket
        .bind(
            &"127.0.0.1:0"
                .parse::<std::net::SocketAddr>()
                .unwrap()
                .into(),
        )
        .unwrap();
    let proxy_bind = socket.local_addr().unwrap().as_socket().unwrap();
    let proxy_url = format!("http://{proxy_bind}");
    let mut api = Some(api);
    if !dead_proxy {
        let stopped = api.take().unwrap();
        stopped.task.abort();
        let _ = stopped.task.await;
    }
    let core = if dead_proxy {
        proxy_core(root.path(), &work, &keys, &proxy_url).await
    } else {
        keyed_core(root.path(), &work, &keys).await
    };
    core.register_picked_folder(&work).unwrap();
    let offline = call(&core, "config/read", json!({})).await;
    eprintln!("OFFLINE_START_INITIAL policy={policy} dead_proxy={dead_proxy} reply={offline}");
    assert_eq!(offline["config"]["activeModelPinned"], false);
    assert_eq!(
        offline["savedDefaultUnresolved"]["alias"],
        "zai-glm-5-3-flash"
    );
    let mut events = core.subscribe(None);
    let one = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
    // The second chat only has to exist; its id is not part of the diagnostic lines below.
    let _second_chat = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
    let notices = crate::refresh_notice_tests::drain_events(&mut events).await;
    eprintln!("OFFLINE_START_NOTICES policy={policy} dead_proxy={dead_proxy} events={notices:?}");
    // Repair the connection while this Core and its two chats stay alive.
    let proxy_server = if dead_proxy {
        drop(socket);
        let target = keys
            .proxy_base()
            .trim_start_matches("http://")
            .parse()
            .unwrap();
        Some(proxy::ProviderProxy::start(proxy_bind, target).await)
    } else {
        api = Some(LocalModelApi::start_with_catalog_on(true, &endpoint).await);
        None
    };
    let still = call(&core, "config/read", json!({})).await;
    let error = core
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: one.clone(),
                message: vec![json!({"type":"text","text":"Still waiting"})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap_err();
    eprintln!(
        "OFFLINE_START_REFUSAL policy={policy} dead_proxy={dead_proxy} reply={still} error={error:?}"
    );
    assert_eq!(error.message, REFUSAL, "{error:?}");
    assert_eq!(
        still["savedDefaultUnresolved"]["alias"],
        "zai-glm-5-3-flash"
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    core.shutdown().await;
    drop(proxy_server);
    // App shutdown marks its key proxy as closing. A real relaunch creates a fresh service.
    keys.shutdown().await;
    let online_keys = restarted_keys(root.path(), api.as_ref().unwrap()).await;
    online_keys
        .unlock(
            vw_vault::SecretString::new("unlockpick test password"),
            None,
        )
        .await
        .unwrap();
    assert!(online_keys.speech_available());
    let _online_proxy = if dead_proxy {
        let target = online_keys
            .proxy_base()
            .trim_start_matches("http://")
            .parse()
            .unwrap();
        Some(proxy::ProviderProxy::start(proxy_bind, target).await)
    } else {
        None
    };
    let online = if dead_proxy {
        proxy_core(root.path(), &work, &online_keys, &proxy_url).await
    } else {
        keyed_core(root.path(), &work, &online_keys).await
    };
    online.register_picked_folder(&work).unwrap();
    let ready = call(&online, "config/read", json!({})).await;
    eprintln!(
        "OFFLINE_START_ONLINE_LAUNCH policy={policy} dead_proxy={dead_proxy} fresh_key_proxy=true key_ready={} reply={ready}",
        online_keys.speech_available()
    );
    assert_eq!(ready["config"]["activeModelPinned"], true, "{ready}");
    assert!(ready["savedDefaultUnresolved"].is_null());
    let id = defaultpin_restart_runtime_tests::new_chat(&online, &work, policy).await;
    online
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: id.clone(),
                message: vec![json!({"type":"text","text":"Online after restart"})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    wait_completed(&online, &id).await;
    assert_eq!(
        api.as_ref().unwrap().wait_for("zai-glm-5-3-flash").await["model"],
        "zai-glm-5-3-flash"
    );
    eprintln!(
        "OFFLINE_START_RESTART_PASS policy={policy} dead_proxy={dead_proxy} chats=2 unchanged_until_restart=true online_send=true"
    );
    online.shutdown().await;
    online_keys.shutdown().await;
}

#[tokio::test]
async fn offline_start_diagnostic_compares_reachable_empty_catalog_and_closed_provider() {
    let mut views = Vec::new();
    for reachable in [true, false] {
        let api = LocalModelApi::start_with_catalog(false).await;
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        std::fs::write(root.path().join("vibe-home/config.toml"),
            "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\nenable_model_catalog = true\nactive_model = 'zai-glm-5-3-flash'\n").unwrap();
        let keys = isolated_keys(root.path(), &api).await;
        if !reachable {
            api.task.abort();
        }
        // Each Core gets a fresh, ready key service: shutdown deliberately closes its old proxy.
        let core = keyed_core(root.path(), &work, &keys).await;
        let read = call(&core, "config/read", json!({})).await;
        let mut view = json!({"config":read["config"],"unresolved":read["savedDefaultUnresolved"]});
        let routes = api.routes.lock().unwrap().clone();
        eprintln!(
            "OFFLINE_START_DETECTABILITY reachable={reachable} routes={routes:?} view={view}"
        );
        if reachable {
            assert!(
                routes
                    .iter()
                    .any(|route| route.starts_with("GET /v1/model-catalog?")),
                "provider was not reached: {routes:?}"
            );
        } else {
            assert!(
                routes.is_empty(),
                "closed provider received a request: {routes:?}"
            );
        }
        // Normalize only the two service-owned random audio endpoint ports. All model and diagnostic fields stay.
        view["config"]["speech"]["provider"]["apiBase"] = json!("local-key-proxy");
        view["config"]["transcription"]["provider"]["apiBase"] = json!("local-key-proxy");
        views.push(view);
        core.shutdown().await;
        keys.shutdown().await;
    }
    assert_eq!(
        views[0], views[1],
        "the existing model views distinguish these states"
    );
    eprintln!(
        "OFFLINE_START_DETECTABILITY=INDISTINGUISHABLE reachable_empty_catalog=closed_provider fresh_key_services=true normalized=two_audio_endpoints"
    );
}
