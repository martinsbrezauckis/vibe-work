//! The ShellX Cut download policy. The generic Marketplace never follows these redirects.

use reqwest::{Client, Response, StatusCode, Url};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};

#[cfg(all(windows, target_arch = "x86_64"))]
mod windows;
#[cfg(all(windows, target_arch = "x86_64", feature = "cut-trust-probe"))]
pub use windows::prepare_published_fixture;
#[cfg(all(windows, target_arch = "x86_64"))]
pub use windows::{PendingInstaller, RunningInstaller, prepare_windows_installer};

#[cfg(all(windows, target_arch = "x86_64"))]
const ORIGIN: &str = "https://theshellx.com/download/cut/windows";
const ASSET_PATH: &str = "/martinsbrezauckis/shellx-cut/releases/download/v";
const STEP_TIMEOUT: Duration = Duration::from_secs(120);

fn download_client(
    settings: &vw_mistral::network::NetworkSettings,
    builder: reqwest::ClientBuilder,
) -> Result<Client, String> {
    settings
        .apply(builder)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.without_url().to_string())
}

fn asset_version(path: &str) -> Option<[u16; 3]> {
    let (version, file) = path.strip_prefix(ASSET_PATH)?.split_once('/')?;
    if !version
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
        || file
            .strip_prefix("ShellX.Cut_")?
            .strip_suffix("_x64-setup.exe")?
            != version
    {
        return None;
    }
    let mut parts = version.split('.');
    let result = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(result)
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn installer_version_supported(signed: [u16; 3], advertised: Option<[u16; 3]>) -> bool {
    // The first native-qualified release sets the floor. Newer signed releases remain eligible.
    const MINIMUM: [u16; 3] = [0, 6, 202];
    signed >= MINIMUM && advertised.is_none_or(|version| version == signed)
}

fn redirect_target(hop: usize, status: StatusCode, location: &str) -> Option<Url> {
    if status != StatusCode::FOUND || location.len() > 8192 {
        return None;
    }
    let url = Url::parse(location).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    match (hop, url.host_str()) {
        (0, Some("github.com")) if url.query().is_none() => {
            asset_version(url.path())?;
        }
        (1, Some("release-assets.githubusercontent.com")) => {
            let (repository, asset) = url
                .path()
                .strip_prefix("/github-production-release-asset/")?
                .split_once('/')?;
            if repository.is_empty()
                || !repository.bytes().all(|byte| byte.is_ascii_digit())
                || asset.is_empty()
                || !asset
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            {
                return None;
            }
        }
        _ => return None,
    }
    Some(url)
}

async fn send(client: &Client, url: Url) -> Result<Response, String> {
    tokio::time::timeout(STEP_TIMEOUT, client.get(url).send())
        .await
        .map_err(|_| "The ShellX Cut download did not answer in time.".to_owned())?
        .map_err(|error| error.without_url().to_string())
}

async fn response(
    client: &Client,
    mut url: Url,
    mut allowed_hop: impl FnMut(usize, StatusCode, &str) -> Option<Url>,
) -> Result<(Response, Option<[u16; 3]>), String> {
    let mut advertised = None;
    for hop in 0..=2 {
        let answer = send(client, url).await?;
        let status = answer.status();
        if status == StatusCode::OK && hop != 1 {
            return Ok((answer, advertised));
        }
        if !status.is_redirection() {
            return Err(format!(
                "The ShellX Cut download returned {}.",
                status.as_u16()
            ));
        }
        if hop == 2 {
            break;
        }
        let mut locations = answer.headers().get_all(reqwest::header::LOCATION).iter();
        url = locations
            .next()
            .filter(|_| locations.next().is_none())
            .and_then(|location| location.to_str().ok())
            .and_then(|location| allowed_hop(hop, status, location))
            .ok_or_else(|| {
                "The ShellX Cut download pointed outside its approved release location.".to_owned()
            })?;
        if hop == 0 {
            advertised = asset_version(url.path());
        }
    }
    Err("The ShellX Cut download redirected too many times.".to_owned())
}

async fn stream(
    mut answer: Response,
    file: &mut (impl AsyncWrite + Unpin),
    cap: u64,
) -> Result<[u8; 32], String> {
    let expected = answer.content_length();
    if expected.is_some_and(|length| length == 0 || length > cap) {
        return Err("The ShellX Cut download has an invalid size.".to_owned());
    }
    let mut length = 0;
    let mut hash = Sha256::new();
    loop {
        let chunk = tokio::time::timeout(STEP_TIMEOUT, answer.chunk())
            .await
            .map_err(|_| "The ShellX Cut download stalled.".to_owned())?
            .map_err(|error| error.without_url().to_string())?;
        let Some(chunk) = chunk else { break };
        let bytes = u64::try_from(chunk.len()).map_err(|error| error.to_string())?;
        if cap - length < bytes {
            return Err("The ShellX Cut download exceeded its size limit.".to_owned());
        }
        file.write_all(&chunk)
            .await
            .map_err(|error| error.to_string())?;
        hash.update(&chunk);
        length += bytes;
    }
    if length == 0 || expected.is_some_and(|expected| expected != length) {
        return Err("The ShellX Cut download was incomplete.".to_owned());
    }
    Ok(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_installer_accepts_new_signed_versions_and_refuses_rollback() {
        let current = [0, 6, 202];
        let next = [0, 6, 203];
        let older = [0, 6, 201];
        let next_asset = "/martinsbrezauckis/shellx-cut/releases/download/v0.6.203/ShellX.Cut_0.6.203_x64-setup.exe";
        assert_eq!(asset_version(next_asset), Some(next));
        assert!(installer_version_supported(current, Some(current)));
        assert!(installer_version_supported(next, asset_version(next_asset)));
        assert!(installer_version_supported(next, None));
        assert!(!installer_version_supported(older, Some(older)));
        assert!(!installer_version_supported(older, None));
        assert!(!installer_version_supported(current, Some(next)));
    }

    #[test]
    fn allows_only_the_reviewed_cut_release_targets() {
        let asset = "https://github.com/martinsbrezauckis/shellx-cut/releases/download/v0.6.202/ShellX.Cut_0.6.202_x64-setup.exe";
        assert_eq!(
            redirect_target(0, StatusCode::FOUND, asset)
                .as_ref()
                .map(Url::as_str),
            Some(asset)
        );
        for refused in [
            asset.replace("github.com", "example.invalid"),
            asset.replace("github.com", "github.com@other.invalid"),
            asset.replace("github.com", "github.com:8443"),
            asset.replace("https://", "http://"),
            asset.replace("shellx-cut", "other-product"),
            asset.replace("_x64-setup.exe", "_aarch64.dmg"),
            asset.replace("0.6.202_x64", "0.6.203_x64"),
            format!("{asset}?query=1"),
            format!("{asset}#fragment"),
        ] {
            assert!(redirect_target(0, StatusCode::FOUND, &refused).is_none());
        }
        assert!(redirect_target(0, StatusCode::TEMPORARY_REDIRECT, asset).is_none());
        let bytes = "https://release-assets.githubusercontent.com/github-production-release-asset/42/cccc-5?ticket=test";
        assert_eq!(
            redirect_target(1, StatusCode::FOUND, bytes)
                .as_ref()
                .map(Url::as_str),
            Some(bytes)
        );
        assert!(redirect_target(0, StatusCode::FOUND, bytes).is_none());
        assert!(redirect_target(2, StatusCode::FOUND, bytes).is_none());
        assert!(redirect_target(1, StatusCode::FOUND, asset).is_none());
        for refused in [
            bytes.replace(
                "release-assets.githubusercontent.com",
                "objects.githubusercontent.com",
            ),
            bytes.replace("github-production-release-asset", "other-assets"),
            bytes.replace("/42/", "/42/other/"),
            bytes.replace("https://", "http://"),
            format!("{bytes}#fragment"),
        ] {
            assert!(redirect_target(1, StatusCode::FOUND, &refused).is_none());
        }
    }
}

#[cfg(test)]
#[path = "cut_installer_fixture_tests.rs"]
mod fixture;
