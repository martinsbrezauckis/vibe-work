//! The requests whose decision must never change: one per way `decide_for` answers, with the exact answer today.
//! Depends on the public decision API only. Called by `decide_matrix` and `declined_kinds`.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::io;
use std::net::{IpAddr, SocketAddr};
use vw_netguard::decide::{Scope, ScopeFuture};
use vw_netguard::ip::classify;
use vw_netguard::{Resolve, ResolveFuture};

/// Answers by name: `gone.test` fails, `empty.test` has no address, `inside.test` is private, `slow.test` never
/// answers, anything else is public.
pub struct Names;

impl Resolve for Names {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        let at = move |ip: &str| SocketAddr::new(ip.parse::<IpAddr>().unwrap(), port);
        match host {
            "gone.test" => Box::pin(async { Err(io::Error::other("boom")) }),
            "empty.test" => Box::pin(async { Ok(Vec::new()) }),
            "inside.test" => Box::pin(async move { Ok(vec![at("10.0.0.1")]) }),
            "slow.test" => Box::pin(async {
                std::future::pending::<()>().await;
                Ok(Vec::new())
            }),
            _ => Box::pin(async move { Ok(vec![at("93.184.216.34")]) }),
        }
    }
}

/// An ordinary page scope (no local rights) and a browser scope whose local questions are refused.
pub struct Scopes {
    pub browser: bool,
}

impl Scope for Scopes {
    fn browser_addresses(&self) -> bool {
        self.browser
    }
    fn loopback(&self, _: u16) -> ScopeFuture<'_> {
        Box::pin(async { Err("no loopback for the test".to_owned()) })
    }
    fn local_access<'a>(&'a self, _: &'a vw_netguard::LocalRequest<'a>) -> ScopeFuture<'a> {
        Box::pin(async { Err("local access refused for the test".to_owned()) })
    }
}

/// The class words of an address, as the refusal text writes them.
pub fn describe(ip: &str) -> String {
    classify(ip.parse().unwrap()).describe().to_owned()
}

/// (label, browser scope, host, expected answer: Ok(first address) or Err(text)).
pub fn cases() -> Vec<(&'static str, bool, &'static str, Result<String, String>)> {
    vec![
        ("public literal", false, "93.184.216.34", Ok("93.184.216.34:443".into())),
        ("public name", false, "ok.test", Ok("93.184.216.34:443".into())),
        (
            "loopback without rights",
            false,
            "127.0.0.1",
            Err("no loopback for the test".into()),
        ),
        (
            "other loopback spelling",
            false,
            "127.0.0.2",
            Err("127.0.0.2 is not a spelling of this computer that is opened (only 127.0.0.1, [::1] and localhost)".into()),
        ),
        (
            "private literal",
            false,
            "10.0.0.5",
            Err(format!("10.0.0.5 is {}", describe("10.0.0.5"))),
        ),
        (
            "link-local literal",
            false,
            "169.254.1.1",
            Err(format!("169.254.1.1 is {}", describe("169.254.1.1"))),
        ),
        (
            "localhost with a trailing dot",
            false,
            "localhost.",
            Err("localhost is reserved for this computer".into()),
        ),
        ("empty host", false, "", Err("the host name is not valid".into())),
        (
            "private answer",
            false,
            "inside.test",
            Err(format!("inside.test resolves to 10.0.0.1, {}", describe("10.0.0.1"))),
        ),
        (
            "name lookup failed",
            false,
            "gone.test",
            Err("gone.test could not be resolved (boom)".into()),
        ),
        (
            "name without an address",
            false,
            "empty.test",
            Err("empty.test has no address".into()),
        ),
        (
            "name lookup timed out",
            false,
            "slow.test",
            Err("slow.test did not resolve within 5 s".into()),
        ),
        (
            "browser: private literal asks and is refused",
            true,
            "10.0.0.5",
            Err("local access refused for the test".into()),
        ),
        (
            "browser: name lookup failed",
            true,
            "gone.test",
            Err("gone.test could not be resolved (boom)".into()),
        ),
        (
            "browser: name lookup timed out",
            true,
            "slow.test",
            Err("slow.test did not resolve within 5 s".into()),
        ),
    ]
}
