//! Fake gh compiled by the integration harness; records invocations and deliberately echoes its fake token.
//! Depends only on std and test cwd files. No network or real login is used.

use std::{env, fs::OpenOptions, io::{self, Write}, process};

fn main() -> io::Result<()> {
    let argv: Vec<_> = env::args().skip(1).collect();
    writeln!(OpenOptions::new().create(true).append(true).open("runs")?, "{argv:?}")?;
    let token = env::var("GH_TOKEN").unwrap_or_default();
    println!("argv={argv:?}");
    println!("cwd={}", env::current_dir()?.display());
    println!("gh_token_set={}", !token.is_empty());
    let config = env::var("GH_CONFIG_DIR").unwrap_or_default();
    println!("config_empty={}", std::fs::read_dir(config)?.next().is_none());
    let inherited = ["GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GH_DEBUG", "GH_BROWSER", "GH_REPO"];
    println!("proxy={}", env::var("HTTPS_PROXY").unwrap_or_default());
    println!("cert={}", env::var("SSL_CERT_FILE").unwrap_or_default());
    println!("unexpected_env={}", inherited.iter().any(|key| env::var_os(key).is_some()));
    println!("token={token}/{token}");
    eprintln!("stderr-token={token}");
    io::stdout().write_all(b"binary=\xff\x00\n")?;
    // A `sleep-ms` file in the cwd makes this run take that long (a slow or stalled network call).
    if let Some(ms) = std::fs::read_to_string("sleep-ms").ok().and_then(|v| v.trim().parse().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    // A `hold` file in the cwd makes this run announce itself with a `held` file and wait (bounded) for a
    // `release` file: an ordering handshake that does not depend on how fast the host starts processes.
    if std::path::Path::new("hold").exists() {
        std::fs::write("held", "")?;
        let started = std::time::Instant::now();
        while !std::path::Path::new("release").exists() && started.elapsed() < std::time::Duration::from_secs(90) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let code = std::fs::read_to_string("exit-code").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    process::exit(code);
}
