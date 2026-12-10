//! Isolated key-service startup and teardown regressions. Uses disposable vaults and loopback listeners only.
//! Called by the crate's unit tests; never opens an OS credential store or a provider login.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::service_start::start_clients;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use vw_mistral::network::clear_system_proxy_if;

static LIFETIME_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn config(dir: &std::path::Path) -> KeyServiceConfig {
    vw_vault::location::forbid_canonical_profile();
    KeyServiceConfig {
        managed_vault: None,
        vault: VaultConfig {
            location: vw_vault::location::VaultLocation::explicit(dir.join("vault")),
            device_store: Arc::new(vw_vault::remember::MemoryDeviceStore::default()),
            kdf: vw_vault::KdfParams::default(),
            device_name: "relay-lifetime-test".into(),
        },
        proxy: ProxyConfig::default(),
        test_api_base: "http://127.0.0.1:1".into(),
        settings_path: dir.join("keys.json"),
        existing: ExistingKeys {
            dotenv: dir.join("vibe-home/.env"),
            keyring: Arc::new(crate::existing::MemoryVibeKeyring::default()),
        },
    }
}

async fn released(address: std::net::SocketAddr) -> bool {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if std::net::TcpListener::bind(address).is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok()
}

#[tokio::test]
async fn service_drop_closes_owned_forwarders() {
    let _serial = LIFETIME_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let service = KeyService::start(config(dir.path())).await.unwrap();
    let core = service.network_forwarder.clone();
    let vibe = service.vibe_forwarder.clone();
    drop(service);
    let core_released = released(core.addr()).await;
    let vibe_released = released(vibe.addr()).await;
    // Clean the base implementation's leaked listeners even when the red assertion fails.
    core.set_enabled(false);
    vibe.set_enabled(false);
    core.shutdown();
    vibe.shutdown();
    assert!(
        core_released && vibe_released,
        "dropped service kept its relay listeners"
    );
}

#[tokio::test]
async fn startup_failures_shutdown_and_old_owner_preserve_new_service() {
    let _serial = LIFETIME_TEST.lock().await;
    for stage in ["proxy start", "client slot"] {
        let endpoint = format!("http://{stage}@127.0.0.1:19000");
        let result = start_clients(endpoint.clone(), |_| async {
            let proxy = if stage == "client slot" {
                Some(
                    ProxyHandle::start(
                        ProxyConfig::default(),
                        Arc::default(),
                        KeyCell::new(KeyState::Missing(KeyNeed::Unlock)),
                    )
                    .await
                    .unwrap(),
                )
            } else {
                None
            };
            if let Some(proxy) = proxy {
                proxy.shutdown().await;
            }
            Err::<(), _>(KeyError::Settings(format!("injected {stage} failure")))
        })
        .await;
        assert!(result.is_err());
        assert!(
            !clear_system_proxy_if(&endpoint),
            "failed startup left a global endpoint"
        );
    }

    let old_dir = tempfile::tempdir().unwrap();
    let new_dir = tempfile::tempdir().unwrap();
    let old = KeyService::start(config(old_dir.path())).await.unwrap();
    let new = KeyService::start(config(new_dir.path())).await.unwrap();
    let endpoint = new.network_forwarder.proxy_url();
    old.shutdown().await;
    drop(old);
    assert!(
        clear_system_proxy_if(&endpoint),
        "old shutdown/drop cleared the newer owner"
    );
    new.shutdown().await;

    let service = KeyService::start(config(old_dir.path())).await.unwrap();
    let endpoint = service.network_forwarder.proxy_url();
    service.shutdown().await;
    assert!(
        !clear_system_proxy_if(&endpoint),
        "shutdown left its global endpoint"
    );
    let service = KeyService::start(config(new_dir.path())).await.unwrap();
    let endpoint = service.network_forwarder.proxy_url();
    drop(service);
    assert!(
        !clear_system_proxy_if(&endpoint),
        "drop left its global endpoint"
    );
}

#[tokio::test]
async fn missing_key_and_locked_saved_proxy_have_distinct_update_readiness() {
    let _serial = LIFETIME_TEST.lock().await;
    let fresh = tempfile::tempdir().unwrap();
    let service = KeyService::start(config(fresh.path())).await.unwrap();
    assert!(vw_mistral::network::update_route_ready());
    let endpoint = service.network_forwarder.proxy_url();
    assert!(clear_system_proxy_if(&endpoint));
    service.shutdown().await;

    let locked = tempfile::tempdir().unwrap();
    let vault = Vault::new(config(locked.path()).vault).unwrap();
    vault
        .create(&vw_vault::SecretString::new("test vault password"), false)
        .unwrap();
    let key = crate::network_key::rotate_mac_key(&vault, false).unwrap();
    let settings = vw_mistral::network::NetworkSettings::default()
        .with("HTTPS_PROXY", Some("http://proxy.test:8080".into()));
    let prepared = vw_mistral::network::prepare_settings(&settings).unwrap();
    let sealed = vw_mistral::network::seal_settings(&prepared, Some(&key)).unwrap();
    let file = locked.path().join("network/settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, sealed).unwrap();
    vault.lock();
    drop(vault);

    let service = KeyService::start_with_network(config(locked.path()), Some(file))
        .await
        .unwrap();
    assert!(service.network_settings_wait().is_some());
    assert!(!vw_mistral::network::update_route_ready());
    let endpoint = service.network_forwarder.proxy_url();
    assert!(
        clear_system_proxy_if(&endpoint),
        "locked vault had no relay"
    );
    service
        .unlock_with_method(
            vw_vault::SecretString::new("test vault password"),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(service.network_settings_wait().is_none());
    assert!(vw_mistral::network::update_route_ready());
    service.shutdown().await;
}

#[tokio::test]
async fn first_child_proxy_snapshot_uses_the_switch_verified_at_unlock() {
    use vw_mistral::network::{NetworkSettings, prepare_settings};

    if NetworkSettings::from_environment().has_proxy() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "service::lifetime_tests::first_child_proxy_snapshot_uses_the_switch_verified_at_unlock",
        ]);
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            child.env_remove(key).env_remove(key.to_ascii_lowercase());
        }
        assert!(child.status().unwrap().success());
        return;
    }

    let _serial = LIFETIME_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let file = vw_mistral::network::settings_file(dir.path());
    let dotenv = config(dir.path()).existing.dotenv;
    let start = || KeyService::start_with_network(config(dir.path()), Some(file.clone()));
    let password = || vw_vault::SecretString::new("test vault password");
    let written = start().await.unwrap();
    written
        .create_vault_with_unlock(password(), Some(crate::UnlockMethod::Password))
        .await
        .unwrap();
    written.set_lock_on_quit(true).unwrap();
    let original = written.proxy_env();
    let wildcard = |values: &[(String, OsString)], key: &str| {
        values
            .iter()
            .any(|(name, value)| name == key && value == "*")
    };
    assert!(!wildcard(&original, "NO_PROXY"));
    let off = prepare_settings(&NetworkSettings::default().with_proxy_enabled(false)).unwrap();
    written
        .persist_network_settings(file.clone(), off)
        .await
        .unwrap();
    written
        .network_saved(file.clone(), dotenv.clone(), vec![])
        .await
        .unwrap();
    assert!(written.child_proxy_restart_needed(false));
    written.shutdown().await;
    drop(written);

    let reopened = start().await.unwrap();
    assert_eq!(
        reopened.network_settings_wait(),
        Some(crate::NetworkWait::LockAtQuit)
    );
    reopened.unlock(password(), None).await.unwrap();
    assert_eq!(reopened.network_settings_wait(), None);
    let launched = reopened.proxy_env();
    assert!(wildcard(&launched, "NO_PROXY") && wildcard(&launched, "no_proxy"));
    assert!(
        !reopened.child_proxy_restart_needed(false),
        "the first child uses the verified Off mode"
    );
    reopened.shutdown().await;
}

async fn http_models_fixture() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&seen);
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0u8; 1024];
            if stream.read(&mut request).await.is_ok() {
                observed.fetch_add(1, Ordering::SeqCst);
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                    .await;
            }
        }
    });
    (base, seen, server)
}

async fn assert_direct_rejected(service: &KeyService, base: &str, seen: &AtomicUsize) {
    assert!(service.network_settings_rejected());
    assert!(vw_mistral::network::key_traffic_rejected());
    let answer = vw_mistral::list_models(&service.client.get(), base, "synthetic-key").await;
    assert!(
        matches!(answer, Err(vw_mistral::TestCallError::Network(ref reason))
        if reason == vw_mistral::network::REJECTED_SETTINGS_REASON)
    );
    assert_eq!(seen.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn confirmed_save_reports_a_failed_client_rebuild_and_recovers_on_retry() {
    let _serial = LIFETIME_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let file = vw_mistral::network::settings_file(dir.path());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, r#"{"HTTPS_PROXY":"http://127.0.0.1:9"}"#).unwrap();
    let service = KeyService::start_with_network(config(dir.path()), Some(file.clone()))
        .await
        .unwrap();
    service
        .create_vault(vw_vault::SecretString::new("synthetic passphrase"))
        .await
        .unwrap();
    assert!(service.network_settings_rejected());

    let (base, seen, server) = http_models_fixture().await;
    let url = format!("{base}/v1/models");
    let prepared =
        vw_mistral::network::prepare_settings(&vw_mistral::network::NetworkSettings::default())
            .unwrap();
    service
        .persist_network_settings(file.clone(), prepared)
        .await
        .unwrap();
    let calls = AtomicUsize::new(0);
    let dotenv = dir.path().join("vibe-home/.env");
    let failed = service
        .network_saved_with(file.clone(), dotenv.clone(), vec![], |slot| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(vw_mistral::ClientError(
                    "injected model rebuild failure".into(),
                ))
            } else {
                slot.rebuild()
            }
        })
        .await;
    assert!(
        failed.is_err(),
        "a saved route with a retained blocked client was reported active"
    );
    let model_before = {
        let proxy = service.proxy.lock().await;
        proxy.as_ref().unwrap().client().get()
    };
    let model_answer = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        model_before.get(&url).bearer_auth("synthetic-key").send(),
    )
    .await;
    assert!(
        matches!(model_answer, Ok(Err(_))),
        "the retained model client sent after failed Save"
    );
    assert_direct_rejected(&service, &base, &seen).await;

    let direct_calls = AtomicUsize::new(0);
    let direct_failed = service
        .network_saved_with(file.clone(), dotenv.clone(), vec![], |slot| {
            if direct_calls.fetch_add(1, Ordering::SeqCst) == 1 {
                Err(vw_mistral::ClientError(
                    "injected direct rebuild failure".into(),
                ))
            } else {
                slot.rebuild()
            }
        })
        .await;
    assert!(
        direct_failed.is_err(),
        "a failed direct client rebuild was reported active"
    );
    assert_direct_rejected(&service, &base, &seen).await;

    service.network_saved(file, dotenv, vec![]).await.unwrap();
    assert!(!service.network_settings_rejected());
    let model_after = {
        let proxy = service.proxy.lock().await;
        proxy.as_ref().unwrap().client().get()
    };
    let response = model_after
        .get(&url)
        .bearer_auth("synthetic-key")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(
        vw_mistral::list_models(&service.client.get(), &base, "synthetic-key")
            .await
            .is_ok()
    );
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    service.shutdown().await;
    server.abort();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn live_proxy_save_routes_batch_dictation_and_closed_proxy_never_goes_direct() {
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use vw_mistral::{SpeechError, network::NetworkSettings};

    let _serial = LIFETIME_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let file = vw_mistral::network::settings_file(dir.path());
    let mut config = config(dir.path());
    let dotenv = config.existing.dotenv.clone();
    // Linux routes the entire /8 locally, but the client only exempts the standard loopback literals.
    let direct = TcpListener::bind("127.0.0.2:0").await.unwrap();
    let target = direct.local_addr().unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_address = proxy.local_addr().unwrap();
    config.test_api_base = format!("https://{target}");
    let service = KeyService::start_with_network(config, Some(file.clone()))
        .await
        .unwrap();
    service
        .create_vault(vw_vault::SecretString::new("synthetic passphrase"))
        .await
        .unwrap();
    service.key.set_key(Zeroizing::new("synthetic-key".into()));
    assert!(!service.network_settings_rejected());

    let batch = || service.transcribe(b"synthetic audio", None);
    let (_, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(batch(), async { drop(direct.accept().await.unwrap()) })
    })
    .await
    .unwrap();

    let proxy_url = format!("http://{proxy_address}");
    let settings = NetworkSettings::default()
        .with("HTTP_PROXY", Some(proxy_url.clone()))
        .with("HTTPS_PROXY", Some(proxy_url));
    service
        .persist_network_settings(
            file.clone(),
            vw_mistral::network::prepare_settings(&settings).unwrap(),
        )
        .await
        .unwrap();
    service.network_saved(file, dotenv, vec![]).await.unwrap();

    let observe_first = async {
        tokio::select! {
            accepted = direct.accept() => {
                drop(accepted.unwrap());
                false
            }
            accepted = proxy.accept() => {
                let (mut socket, _) = accepted.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                assert!(head.starts_with(format!("CONNECT {target} HTTP/1.1\r\n").as_bytes()));
                socket.write_all(b"HTTP/1.1 502 Refused\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                true
            }
        }
    };
    let (_, first_proxied) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(batch(), observe_first)
    })
    .await
    .unwrap();
    drop(proxy);
    assert_eq!(
        tokio::net::TcpStream::connect(proxy_address)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    let keep_direct_closed = async {
        if let Ok(accepted) =
            tokio::time::timeout(Duration::from_millis(250), direct.accept()).await
        {
            drop(accepted.unwrap());
            true
        } else {
            false
        }
    };
    let (closed_result, direct_hit) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(batch(), keep_direct_closed)
    })
    .await
    .unwrap();
    service.shutdown().await;
    assert_eq!(
        (first_proxied, direct_hit, closed_result),
        (
            true,
            false,
            Err(crate::SpeechFailure::Speech(SpeechError::ProxyUnreachable))
        ),
        "the new batch route must use the live proxy and report refusal after it closes"
    );
}

#[cfg(target_os = "linux")]
async fn direct_model_listener() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    // Linux keeps 127.0.0.2 on loopback without treating it as an automatic proxy exception.
    let direct = tokio::net::TcpListener::bind("127.0.0.2:0").await.unwrap();
    let base = format!("http://{}", direct.local_addr().unwrap());
    let direct_bytes = Arc::new(AtomicUsize::new(0));
    let observed = direct_bytes.clone();
    let upstream = tokio::spawn(async move {
        while let Ok((mut stream, _)) = direct.accept().await {
            let mut request = [0; 4096];
            if let Ok(bytes) = stream.read(&mut request).await {
                observed.fetch_add(bytes, Ordering::SeqCst);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 14\r\nConnection: close\r\n\r\ndata: [DONE]\n\n",
                ).await;
            }
        }
    });
    (base, direct_bytes, upstream)
}

#[cfg(target_os = "linux")]
async fn start_direct_model_service(
    mut config: KeyServiceConfig,
    file: &std::path::Path,
    upstream: &str,
) -> Arc<KeyService> {
    use vw_mistral::network::{self, NetworkSettings};

    config.proxy.upstreams.api = upstream.into();
    let dotenv = config.existing.dotenv.clone();
    let service = KeyService::start_with_network(config, Some(file.to_path_buf()))
        .await
        .unwrap();
    service
        .create_vault(vw_vault::SecretString::new("synthetic passphrase"))
        .await
        .unwrap();
    let direct_settings = NetworkSettings::default().with_proxy_enabled(false);
    service
        .persist_network_settings(
            file.to_path_buf(),
            network::prepare_settings(&direct_settings).unwrap(),
        )
        .await
        .unwrap();
    service
        .network_saved(file.to_path_buf(), dotenv, vec![])
        .await
        .unwrap();
    service.key.set_key(Zeroizing::new("synthetic-key".into()));
    service
}

#[cfg(target_os = "linux")]
async fn model_response(response: reqwest::Response) -> (u16, Option<String>) {
    let status = response.status().as_u16();
    let body = response.text().await.unwrap();
    let kind = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|json| json["error"]["type"].as_str().map(str::to_owned));
    (status, kind)
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn model_requests_cannot_send_direct_while_saved_proxy_is_activating() {
    use std::time::Duration;
    use tokio::net::{TcpListener, TcpStream};
    use vw_mistral::network::{self, NetworkSettings, PROXY_UNREACHABLE_CODE};

    let _serial = LIFETIME_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let file = network::settings_file(dir.path());
    let config = config(dir.path());
    let dotenv = config.existing.dotenv.clone();
    let (upstream_base, direct_bytes, upstream) = direct_model_listener().await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_address = closed.local_addr().unwrap();
    let service = start_direct_model_service(config, &file, &upstream_base).await;
    let token = service.tokens.rotate().unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let post = |streamed| {
        client
            .post(format!("{}/v1/chat/completions", service.proxy_base()))
            .bearer_auth(token.as_str())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(if streamed {
                r#"{"stream":true}"#
            } else {
                r#"{"stream":false}"#
            })
            .send()
    };
    let control = post(true).await.unwrap();
    assert_eq!(control.status(), reqwest::StatusCode::OK);
    let _ = control.bytes().await.unwrap();
    assert!(direct_bytes.swap(0, Ordering::SeqCst) > 0);

    let settings =
        NetworkSettings::default().with("HTTP_PROXY", Some(format!("http://{proxy_address}")));
    service
        .persist_network_settings(file.clone(), network::prepare_settings(&settings).unwrap())
        .await
        .unwrap();
    drop(closed);
    assert_eq!(
        TcpStream::connect(proxy_address).await.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );

    // Save publishes before taking this mutex to rebuild the model client.
    let rebuild_barrier = service.proxy.lock().await;
    let slot = rebuild_barrier.as_ref().unwrap().client().clone();
    let old_route = slot.settings();
    let old_client = slot.get();
    let save = service.network_saved(file, dotenv, vec![]);
    let in_gap = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !network::current().configured_proxy_for_scheme("http") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(Arc::ptr_eq(&old_route, &slot.settings()));
        let (streamed, unstreamed) = tokio::join!(post(true), post(false));
        let streamed = model_response(streamed.unwrap()).await;
        let unstreamed = model_response(unstreamed.unwrap()).await;
        let old_refused = tokio::time::timeout(
            Duration::from_secs(5),
            old_client.get(&upstream_base).send(),
        )
        .await
        .is_ok_and(|result| result.is_err());
        let bytes = direct_bytes.swap(0, Ordering::SeqCst);
        drop(rebuild_barrier);
        (streamed, unstreamed, old_refused, bytes)
    };
    let (saved, (streamed, unstreamed, old_refused, gap_bytes)) = tokio::join!(save, in_gap);
    saved.unwrap();
    let after = model_response(post(true).await.unwrap()).await;
    let after_bytes = direct_bytes.load(Ordering::SeqCst);
    service.shutdown().await;
    upstream.abort();

    println!(
        "model save route: streamed={streamed:?} unstreamed={unstreamed:?} direct_bytes={gap_bytes} old_client_refused={old_refused}; after_save={after:?} direct_bytes={after_bytes}"
    );
    let expected = (422, Some(PROXY_UNREACHABLE_CODE.to_owned()));
    assert_eq!(streamed, expected);
    assert_eq!(unstreamed, expected);
    assert_eq!(after, expected);
    assert!(old_refused);
    assert_eq!((gap_bytes, after_bytes), (0, 0));
}

#[tokio::test]
async fn existing_keys_file_with_unknown_vault_files_still_starts_the_service() {
    let _serial = LIFETIME_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("app-data");
    std::fs::create_dir_all(&data).unwrap();
    let mut cfg = config(dir.path());
    cfg.managed_vault = Some(data.clone());
    // A pre-selection install wrote keys.json; no vault-selection record exists; the private folder holds a file
    // the app does not recognise. Start must not abort: status answers UnknownFiles and nothing is written.
    std::fs::write(&cfg.settings_path, b"{}").unwrap();
    let private = vw_vault::private_location::private_vault_dir(&data).unwrap();
    let unknown = private.join("local-vault-server/repos/default/keyfile.json");
    std::fs::create_dir_all(unknown.parent().unwrap()).unwrap();
    std::fs::write(&unknown, b"existing encrypted repository fixture").unwrap();
    let keys_file = std::fs::read(&cfg.settings_path).unwrap();

    let service = KeyService::start(cfg).await.unwrap();
    assert!(matches!(
        service.status().await,
        Err(KeyError::Vault(VaultError::UnknownFiles))
    ));
    assert_eq!(
        std::fs::read(&unknown).unwrap(),
        b"existing encrypted repository fixture"
    );
    assert_eq!(
        std::fs::read(dir.path().join("keys.json")).unwrap(),
        keys_file
    );
    assert!(!private.join("profile.json").exists());
    assert!(!dir.path().join("vault-selection.json").exists());
    service.shutdown().await;
}

/// A credential store that keeps what it is given and refuses every delete.
#[derive(Default)]
struct StuckStore(vw_vault::remember::MemoryDeviceStore);

impl vw_vault::remember::DeviceSecretStore for StuckStore {
    fn get(&self, account: &str) -> Result<Option<vw_vault::SecretString>, VaultError> {
        self.0.get(account)
    }

    fn set(&self, account: &str, secret: &vw_vault::SecretString) -> Result<(), VaultError> {
        self.0.set(account, secret)
    }

    fn delete(&self, _account: &str) -> Result<(), VaultError> {
        Err(VaultError::Remember("the store refused the delete".into()))
    }
}

#[tokio::test]
async fn turning_lock_on_quit_on_reports_a_key_copy_the_store_will_not_delete() {
    let _serial = LIFETIME_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut stuck = config(dir.path());
    stuck.vault.device_store = Arc::new(StuckStore::default());
    let service = KeyService::start(stuck).await.unwrap();
    service
        .create_vault_with_unlock(
            vw_vault::SecretString::new("test vault password"),
            Some(crate::UnlockMethod::Password),
        )
        .await
        .unwrap();
    assert!(!service.lock_on_quit());
    // The copy of the network settings key exists only while the switch is off: with the delete refused, the switch
    // is not turned on, and the person is told instead of being shown "saved".
    let refused = service.set_lock_on_quit(true);
    assert!(
        matches!(refused, Err(KeyError::NetworkKeyCopy(_))),
        "{refused:?}"
    );
    assert!(!service.lock_on_quit(), "the switch stayed off");
    service.shutdown().await;
    drop(service);
    let reopened = KeyService::start(config(dir.path())).await.unwrap();
    assert!(
        !reopened.lock_on_quit(),
        "the saved setting stayed off as well"
    );
    reopened.shutdown().await;
}

/// A credential store that keeps what it is given, refuses every delete, and at the first delete makes `dir` read-only
/// (so the write that takes the switch back cannot be made).
#[cfg(unix)]
struct LockingStore {
    inner: vw_vault::remember::MemoryDeviceStore,
    dir: std::path::PathBuf,
    locked: std::sync::atomic::AtomicBool,
}

#[cfg(unix)]
impl vw_vault::remember::DeviceSecretStore for LockingStore {
    fn get(&self, account: &str) -> Result<Option<vw_vault::SecretString>, VaultError> {
        self.inner.get(account)
    }

    fn set(&self, account: &str, secret: &vw_vault::SecretString) -> Result<(), VaultError> {
        self.inner.set(account, secret)
    }

    fn delete(&self, _account: &str) -> Result<(), VaultError> {
        if !self.locked.swap(true, Ordering::SeqCst) {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        Err(VaultError::Remember("the store refused the delete".into()))
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_write_of_the_earlier_switch_leaves_it_as_the_file_says() {
    use std::os::unix::fs::PermissionsExt as _;
    let _serial = LIFETIME_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut locking = config(dir.path());
    locking.vault.device_store = Arc::new(LockingStore {
        inner: vw_vault::remember::MemoryDeviceStore::default(),
        dir: dir.path().to_path_buf(),
        locked: std::sync::atomic::AtomicBool::new(false),
    });
    let service = KeyService::start(locking).await.unwrap();
    service
        .create_vault_with_unlock(
            vw_vault::SecretString::new("test vault password"),
            Some(crate::UnlockMethod::Password),
        )
        .await
        .unwrap();
    assert!(!service.lock_on_quit());
    // The delete is refused, and the write that takes the switch back is refused as well: the file says on.
    let refused = service.set_lock_on_quit(true);
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(refused, Err(KeyError::Settings(_))), "{refused:?}");
    assert!(
        service.lock_on_quit(),
        "the switch in memory must match the file, which says on"
    );
    service.shutdown().await;
    drop(service);
    let reopened = KeyService::start(config(dir.path())).await.unwrap();
    assert!(reopened.lock_on_quit(), "the file says on");
    reopened.shutdown().await;
}
