//! Network Test's HTTPS check uses the installed model transport's trust decision.
//! No model key enters the isolated helper or its output.
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use vw_keys::NetworkProbe;
use vw_mistral::network::{self, KEYS, NetworkSettings, Probe, ProbeKind};

use crate::network_test::{describe, verified_probe};
use crate::network_view::{NetworkTestKind, NetworkTestView};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum HttpsReply {
    Reached { status: u16 },
    Certificate { reason: Option<String> },
    Failed,
}

impl HttpsReply {
    fn probe(&self) -> Option<Probe> {
        match self {
            Self::Reached { status } => Some(Probe {
                kind: if *status == 407 {
                    ProbeKind::ProxySignInNeeded
                } else {
                    ProbeKind::Reached
                },
                status: Some(*status),
            }),
            Self::Certificate { .. } => Some(Probe {
                kind: ProbeKind::CertificateNotTrusted,
                status: None,
            }),
            Self::Failed => None,
        }
    }
}

pub(crate) async fn test(
    shared: &crate::core::Shared,
    guard: &NetworkProbe,
    used: &NetworkSettings,
    child: &NetworkSettings,
    overridden: Vec<String>,
) -> NetworkTestView {
    let url = &shared.config.network_test_url;
    let https = url::Url::parse(url).is_ok_and(|parsed| parsed.scheme() == "https");
    let tls = if https {
        check(shared, child, url).await
    } else {
        None
    };
    let from_vibe = tls.as_ref().and_then(HttpsReply::probe);
    let (probe, route) = if let Some(probe) = from_vibe {
        (probe, guard.route_used(used, child, url))
    } else {
        // Keep the Rust client for HTTP and for diagnosing an HTTPS transport
        // failure when Vibe could not return a certificate or HTTP result.
        let settings = guard.settings_for_rust_probe(used);
        let probe = network::probe(&settings, url).await;
        (probe, guard.route_used(used, &settings, url))
    };
    let probe = network::classify_guarded_probe(
        probe,
        guard.proxy_lookup_failed(),
        guard.proxy_connect_failed(),
    );
    let mut view = describe(verified_probe(probe, route), used, overridden, route);
    if let Some(HttpsReply::Certificate { reason }) = tls {
        view.summary = certificate_summary(reason.as_deref());
        view.next_step =
            Some("Ask your IT department for a certificate chain that meets these checks.".into());
    } else if https
        && from_vibe.is_none()
        && matches!(
            view.kind,
            NetworkTestKind::Reached | NetworkTestKind::CertificateNotTrusted
        )
    {
        // A Rust diagnostic cannot accept or reject a certificate on Vibe's behalf.
        view.reached = false;
        view.kind = NetworkTestKind::Failed;
        view.summary = unverified_summary().into();
        view.next_step =
            Some("Check that Vibe is installed, then try the connection test again.".into());
    }
    view
}

fn certificate_summary(reason: Option<&str>) -> String {
    reason.map_or_else(
        || "Vibe will refuse this certificate under Python's certificate checks.".to_owned(),
        |reason| format!("Vibe will refuse this certificate because {reason}."),
    )
}

fn unverified_summary() -> &'static str {
    "Vibe Work connected, but Vibe's connection could not be verified."
}

async fn check(
    shared: &crate::core::Shared,
    settings: &NetworkSettings,
    url: &str,
) -> Option<HttpsReply> {
    let python = shared.plugin_approvals.vibe_python()?;
    let mut values: serde_json::Map<String, Value> = KEYS
        .iter()
        .filter_map(|key| settings.get(key).map(|value| ((*key).into(), value.into())))
        .collect();
    if settings.has_proxy() {
        let bypass = network::with_loopback(settings.no_proxy.as_deref().unwrap_or_default());
        values.insert("NO_PROXY".into(), bypass.into());
    }
    let system_trust_store = system_trust_store(&shared.instructions.own_home.join("config.toml"));
    let input = serde_json::to_vec(
        &json!({"url":url, "settings":values, "systemTrustStore": system_trust_store}),
    )
    .ok()?;
    let mut command = vw_platform::process_command::hidden_tokio(python);
    command.env_clear();
    for name in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = command
        .args([
            "-I",
            "-B",
            "-c",
            concat!(
                include_str!("../../vw-supervisor/src/vibe_guard_versions.py"),
                "\n",
                include_str!("../../vw-supervisor/src/vibe_tls_guard.py"),
                "\n",
                include_str!("network_python.py"),
            ),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let operation = async {
        child.stdin.take()?.write_all(&input).await.ok()?;
        let output = child.wait_with_output().await.ok()?;
        if !output.status.success() || output.stdout.len() > 1024 {
            return None;
        }
        serde_json::from_slice(&output.stdout).ok()
    };
    tokio::time::timeout(Duration::from_secs(20), operation)
        .await
        .ok()
        .flatten()
}

/// Read Vibe's `enable_system_trust_store`. Fall back to false when the setting
/// is absent, invalid or unreadable. The app launch adds `true` to a missing setting (`vw_host::trust_store`).
fn system_trust_store(config: &std::path::Path) -> bool {
    std::fs::read_to_string(config)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|table| table.get("enable_system_trust_store")?.as_bool())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn network_probe_reads_only_an_explicit_system_trust_setting() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        assert!(!super::system_trust_store(&config));
        for (text, enabled) in [
            ("enable_system_trust_store = true", true),
            ("enable_system_trust_store = false", false),
            ("", false),
            ("[other]\nenable_system_trust_store = true", false),
            ("enable_system_trust_store = 'true'", false),
            ("[unterminated", false),
        ] {
            std::fs::write(&config, text).unwrap();
            assert_eq!(super::system_trust_store(&config), enabled, "{text:?}");
        }
    }

    #[test]
    fn network_failures_name_the_current_vibe_without_an_old_version() {
        assert_eq!(
            super::certificate_summary(None),
            "Vibe will refuse this certificate under Python's certificate checks."
        );
        assert_eq!(
            super::certificate_summary(Some("the issuer is not trusted")),
            "Vibe will refuse this certificate because the issuer is not trusted."
        );
        assert_eq!(
            super::unverified_summary(),
            "Vibe Work connected, but Vibe's connection could not be verified."
        );
    }
}
