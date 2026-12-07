//! A failed runtime refresh names its cause in the log through parsed fields only: a category, uv's numeric HTTP
//! status, uv's exit code and the host of the app's own pinned index. uv's text is never copied.
//!
//! PREDICT: before this change (the log held a scrubbed copy of uv's last lines) the negative test fails: a token in an
//! address path, behind a tab, split across lines or unlabelled reached the log. After, only the parsed fields are
//! logged.
use super::*;

// The fake `uv` is a `/bin/sh` script, so everything that only the unix tests below use is gated with them: on other
// targets nothing reads these items and `-D warnings` would turn the unused imports and dead code into errors.
#[cfg(unix)]
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use crate::layout::Layout;
#[cfg(unix)]
use crate::manager::InstallerConfig;
#[cfg(unix)]
use crate::pin::Sources;

#[cfg(unix)]
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

#[cfg(unix)]
impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// A private install of the pinned Vibe whose record names older requirements, and a fake `uv` whose package step prints
/// `stderr_text` to stderr and exits 2 (the first two steps succeed). Returns the installer and the log text of one refresh.
#[cfg(unix)]
async fn refresh_with_failing_uv(stderr_text: &str) -> (RuntimeRefresh, String) {
    use std::os::unix::fs::PermissionsExt;

    let sources = Sources::pinned(&crate::pin::this_target()).unwrap();
    let root = std::env::temp_dir().join(format!(
        "vw-refresh-log-{}-{}",
        std::process::id(),
        crate::pin::sha256_hex(stderr_text.as_bytes())[..8].to_owned()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let layout = Layout::new(root.clone(), &sources.vibe_version).unwrap();
    let server = layout.server();
    std::fs::create_dir_all(server.parent().unwrap()).unwrap();
    std::fs::write(&server, "#!/bin/sh\n").unwrap();
    std::fs::create_dir_all(layout.uv_dir()).unwrap();
    let uv = layout.uv_dir().join(crate::fetch::uv_name());
    std::fs::write(
        &uv,
        format!("#!/bin/sh\ncase \"$1\" in python|venv) exit 0;; esac\ncat >&2 <<'END'\n{stderr_text}\nEND\nexit 2\n"),
    )
    .unwrap();
    std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o700)).unwrap();
    layout
        .save_installed(&Installed {
            version: sources.vibe_version.clone(),
            server,
            uv: sources.uv_version.clone(),
            requirements_sha256: "a".repeat(64),
            disk_bytes: 1,
            install_ms: 1,
            finished_at: 1,
        })
        .unwrap();
    let installer = VibeInstaller::new(InstallerConfig {
        root: root.clone(),
        sources: Ok(sources),
        parent_env: std::env::vars_os().collect(),
        extra_env: vec![],
        discovery: vw_supervisor::Discovery::default(),
        limits: crate::manager::Limits::default(),
    });
    let log = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let outcome = installer.refresh_runtime().await;
    drop(guard);
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let _ = std::fs::remove_dir_all(root);
    (outcome, text)
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_refresh_logs_the_parsed_cause() {
    let (outcome, log) = refresh_with_failing_uv(
        "error: Failed to fetch: `http://127.0.0.1:9/simple/pip/`\n  Caused by: HTTP status server error (503 Service Unavailable) for url",
    )
    .await;
    assert!(
        matches!(
            outcome,
            RuntimeRefresh::Failed {
                kind: FailKind::Network,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(log.contains("Vibe runtime refresh failed"), "{log}");
    assert!(log.contains("category=network"), "{log}");
    assert!(log.contains("http_status=503"), "{log}");
    assert!(log.contains("exit_code=2"), "{log}");
    assert!(log.contains("index_host=pypi.org"), "{log}");
    // The address in uv's text is not the app's own: it is not logged.
    assert!(!log.contains("127.0.0.1"), "{log}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_refresh_never_copies_uv_text_into_the_log() {
    // Synthetic values only: each stands for a credential no filter could know.
    let (_, log) = refresh_with_failing_uv(concat!(
        "error: Failed to fetch: `https://pkgs.example.test/private/SYNTH-path-3f9a1c7d/simple/pip/`\n",
        "  Caused by: HTTP status client error (401 Unauthorized)\n",
        "  Bearer\tSYNTH-tab-5b2e8d41\n",
        "  Authorization: Bearer\nSYNTH-split-77c0aa19\n",
        "  proxy http://proxyuser:",
        "SYNTH-proxy-d41d8cd9",
        "@proxy.example.test:8080\n",
        "  the registry said: SYNTH-free-0e6f12ab is not allowed",
    ))
    .await;
    for needle in [
        "SYNTH-path-3f9a1c7d",
        "SYNTH-tab-5b2e8d41",
        "SYNTH-split-77c0aa19",
        "SYNTH-proxy-d41d8cd9",
        "SYNTH-free-0e6f12ab",
        "proxyuser",
        "pkgs.example.test",
        "proxy.example.test",
    ] {
        assert!(!log.contains(needle), "{needle} reached the log: {log}");
    }
    assert!(log.contains("http_status=401"), "{log}");
}

#[test]
fn the_status_is_the_number_after_the_word_status_only() {
    assert_eq!(
        http_status("HTTP status client error (401 Unauthorized)"),
        Some(401)
    );
    assert_eq!(http_status("status: 503"), Some(503));
    assert_eq!(http_status("exit status 2, port 4431"), None);
    assert_eq!(http_status("status x9999 and 042"), None);
    assert_eq!(http_status("no number here"), None);
}
