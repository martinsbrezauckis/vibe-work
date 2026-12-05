//! `WinHTTP`/IE proxy settings and native out-of-process PAC/WPAD. Called on a bounded worker.
//! Async callbacks use integer registry keys (never borrowed pointers), so timeouts cannot leave dangling contexts.
use crate::sync::LockRecover;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use windows::Win32::Foundation::{ERROR_IO_PENDING, GlobalFree, HGLOBAL};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ASYNC_RESULT, WINHTTP_AUTO_DETECT_TYPE_DHCP,
    WINHTTP_AUTO_DETECT_TYPE_DNS_A, WINHTTP_AUTOPROXY_AUTO_DETECT, WINHTTP_AUTOPROXY_CONFIG_URL,
    WINHTTP_AUTOPROXY_OPTIONS, WINHTTP_CALLBACK_FLAG_GETPROXYFORURL_COMPLETE,
    WINHTTP_CALLBACK_FLAG_REQUEST_ERROR, WINHTTP_CALLBACK_STATUS_GETPROXYFORURL_COMPLETE,
    WINHTTP_CALLBACK_STATUS_REQUEST_ERROR, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
    WINHTTP_FLAG_ASYNC, WINHTTP_INTERNET_SCHEME_HTTP, WINHTTP_INTERNET_SCHEME_HTTPS,
    WINHTTP_INTERNET_SCHEME_SOCKS, WINHTTP_PROXY_INFO, WINHTTP_PROXY_RESULT, WinHttpCloseHandle,
    WinHttpCreateProxyResolver, WinHttpFreeProxyResult, WinHttpGetDefaultProxyConfiguration,
    WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrlEx, WinHttpGetProxyResult,
    WinHttpOpen, WinHttpSetStatusCallback, WinHttpSetTimeouts,
};
use windows::core::{PCWSTR, PWSTR, w};

use super::state::{Discovery, Signals};
use super::windows_policy::{FAILED, Failure, Mode, Policy};

static POLICY: OnceLock<Policy> = OnceLock::new();
static SETTINGS_READ: Mutex<()> = Mutex::new(());
type Waiters = Mutex<HashMap<usize, mpsc::Sender<Result<(), Failure>>>>;
static WAITERS: OnceLock<Waiters> = OnceLock::new();
static NEXT: AtomicUsize = AtomicUsize::new(1);
struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned WinHTTP handle; no borrowed context is attached to it.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}
struct Ie(WINHTTP_CURRENT_USER_IE_PROXY_CONFIG);
impl Drop for Ie {
    fn drop(&mut self) {
        release(self.0.lpszAutoConfigUrl);
        release(self.0.lpszProxy);
        release(self.0.lpszProxyBypass);
    }
}
struct Info(WINHTTP_PROXY_INFO);
impl Drop for Info {
    fn drop(&mut self) {
        release(self.0.lpszProxy);
        release(self.0.lpszProxyBypass);
    }
}
fn release(value: PWSTR) {
    if !value.is_null() {
        // SAFETY: WinHTTP allocates these strings with GlobalAlloc and transfers ownership to the caller.
        unsafe {
            let _ = GlobalFree(Some(HGLOBAL(value.0.cast())));
        }
    }
}
fn string(value: PWSTR) -> Result<String, &'static str> {
    if value.is_null() {
        return Ok(String::new());
    }
    // SAFETY: WinHTTP-owned NUL-terminated UTF-16, copied before the owning config/result is freed.
    unsafe { value.to_string().map_err(|_| FAILED) }
}

fn fingerprint_string(value: PWSTR) -> Result<Option<Vec<u8>>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    // SAFETY: WinHTTP returned a NUL-terminated, owned UTF-16 string. Every index before its
    // terminator is inside that allocation; the cap rejects unusually long configuration values.
    let mut units = Vec::new();
    for index in 0..65_536 {
        let unit = unsafe { *value.0.add(index) };
        if unit == 0 {
            return String::from_utf16(&units)
                .map(|text| Some(text.into_bytes()))
                .map_err(|_| FAILED);
        }
        units.push(unit);
    }
    Err(FAILED)
}

struct Snapshot {
    fingerprint: super::ProxyFingerprint,
    signals: Signals,
    ie: Option<Ie>,
    default: Option<Info>,
}

impl Snapshot {
    fn mode(&self) -> Mode {
        Mode::from_settings(
            self.signals.discovery == Discovery::Unknown,
            self.signals.pac,
        )
    }
}

fn current_settings() -> Result<(Snapshot, Option<u64>), &'static str> {
    // Keep reading settings and binding them to a generation in the same order.
    // The lock is released before automatic work that can block on the network.
    let _settings_read = SETTINGS_READ.lock_or_recover();
    let snapshot = snapshot()?;
    let generation = (!snapshot.signals.unknown).then(|| {
        POLICY
            .get_or_init(Policy::default)
            .confirm_configuration(&snapshot.fingerprint)
    });
    Ok((snapshot, generation))
}

pub(super) fn fingerprint() -> Result<super::ProxyFingerprint, &'static str> {
    Ok(POLICY
        .get_or_init(Policy::default)
        .watcher_fingerprint(snapshot()?.fingerprint))
}

pub(super) fn observe() -> Result<super::ProxyObservation, &'static str> {
    let (snapshot, generation) = current_settings()?;
    let policy = POLICY.get_or_init(Policy::default);
    let (pool_eligible, route_revision) = policy.observation(generation);
    let discovery = if snapshot.signals.discovery == Discovery::Unknown {
        if pool_eligible && generation.is_some() {
            Discovery::AbsentFresh
        } else {
            Discovery::Unknown
        }
    } else {
        Discovery::Off
    };
    let global_direct = Signals {
        discovery,
        ..snapshot.signals
    }
    .global_direct();
    Ok(super::ProxyObservation {
        fingerprint: snapshot.fingerprint,
        global_direct,
        route_revision,
    })
}

fn snapshot() -> Result<Snapshot, &'static str> {
    // SAFETY: each WinHTTP call initializes its output; Ie and Info release all returned strings.
    unsafe {
        let mut ie = Ie(WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default());
        let got_ie = WinHttpGetIEProxyConfigForCurrentUser(&raw mut ie.0).is_ok();
        let mut info = Info(WINHTTP_PROXY_INFO::default());
        let got_default = WinHttpGetDefaultProxyConfiguration(&raw mut info.0).is_ok();
        if !got_ie && !got_default {
            return Err(FAILED);
        }
        let mut fields = vec![
            Some(vec![u8::from(got_ie)]),
            got_ie.then(|| vec![u8::from(ie.0.fAutoDetect.as_bool())]),
            if got_ie {
                fingerprint_string(ie.0.lpszAutoConfigUrl)?
            } else {
                None
            },
            if got_ie {
                fingerprint_string(ie.0.lpszProxy)?
            } else {
                None
            },
            if got_ie {
                fingerprint_string(ie.0.lpszProxyBypass)?
            } else {
                None
            },
            Some(vec![u8::from(got_default)]),
            got_default.then(|| info.0.dwAccessType.0.to_le_bytes().to_vec()),
            if got_default {
                fingerprint_string(info.0.lpszProxy)?
            } else {
                None
            },
            if got_default {
                fingerprint_string(info.0.lpszProxyBypass)?
            } else {
                None
            },
        ];
        let automatic = got_ie && (ie.0.fAutoDetect.as_bool() || !ie.0.lpszAutoConfigUrl.is_null());
        if automatic && got_default {
            // A visible adapter-address change discards any answer from the previous network.
            let mut addresses = crate::interface_addresses().map_err(|_| FAILED)?;
            addresses.sort_unstable();
            addresses.dedup();
            fields.extend(
                addresses
                    .into_iter()
                    .map(|address| Some(address.to_string().into_bytes())),
            );
        }
        if fields.iter().flatten().map(Vec::len).sum::<usize>() > 1024 * 1024 {
            return Err(FAILED);
        }
        let manual = got_ie && !ie.0.lpszProxy.is_null()
            || got_default
                && (info.0.dwAccessType != WINHTTP_ACCESS_TYPE_NO_PROXY
                    || !info.0.lpszProxy.is_null());
        Ok(Snapshot {
            fingerprint: super::ProxyFingerprint(fields),
            signals: Signals {
                manual,
                pac: got_ie && !ie.0.lpszAutoConfigUrl.is_null(),
                discovery: if got_ie && ie.0.fAutoDetect.as_bool() {
                    Discovery::Unknown
                } else {
                    Discovery::Off
                },
                unknown: !got_ie || !got_default,
            },
            ie: got_ie.then_some(ie),
            default: got_default.then_some(info),
        })
    }
}

pub(super) fn resolve(url: &str) -> Result<Vec<String>, &'static str> {
    let (snapshot, generation) = current_settings()?;
    let mode = snapshot.mode();
    let Some(generation) = generation else {
        // A complete manual IE proxy is usable without consulting the machine default.
        if mode == Mode::Manual
            && snapshot
                .ie
                .as_ref()
                .is_some_and(|ie| !ie.0.lpszProxy.is_null())
        {
            return manual_or_default(url, &snapshot);
        }
        return Err(FAILED);
    };
    POLICY.get_or_init(Policy::default).resolve_scoped(
        url,
        generation,
        mode,
        || confirmed_automatic(url, &snapshot, generation),
        || manual_or_default(url, &snapshot),
    )
}

fn confirmed_automatic(
    url: &str,
    snapshot: &Snapshot,
    generation: u64,
) -> Result<Vec<String>, Failure> {
    let ie = snapshot.ie.as_ref().ok_or(Failure::Internal)?;
    let result = automatic(url, &ie.0);
    let (_, after) = current_settings().map_err(|_| Failure::Internal)?;
    if after != Some(generation) {
        return Err(Failure::Internal);
    }
    result
}

pub(super) fn refresh_discovery_if_due(hold: impl FnMut(bool), revoke: impl FnMut()) -> bool {
    POLICY.get_or_init(Policy::default).refresh_with_hold(
        || {
            let (snapshot, generation) = current_settings().map_err(|_| Failure::Internal)?;
            let generation = generation.ok_or(Failure::Internal)?;
            if snapshot.mode() != Mode::Discover {
                return Err(Failure::Internal);
            }
            confirmed_automatic(
                "https://api.mistral.ai/v1/chat/completions",
                &snapshot,
                generation,
            )
        },
        hold,
        revoke,
    )
}

fn manual_or_default(url: &str, snapshot: &Snapshot) -> Result<Vec<String>, &'static str> {
    if let Some(ie) = snapshot.ie.as_ref().filter(|ie| !ie.0.lpszProxy.is_null()) {
        return super::manual::routes(
            url,
            &string(ie.0.lpszProxy)?,
            &string(ie.0.lpszProxyBypass)?,
        );
    }
    let info = &snapshot.default.as_ref().ok_or(FAILED)?.0;
    if info.dwAccessType == WINHTTP_ACCESS_TYPE_NO_PROXY {
        return Ok(vec!["direct://".to_owned()]);
    }
    super::manual::routes(
        url,
        &string(info.lpszProxy)?,
        &string(info.lpszProxyBypass)?,
    )
}

unsafe extern "system" fn callback(
    _: *mut c_void,
    context: usize,
    status: u32,
    information: *mut c_void,
    information_len: u32,
) {
    if !matches!(
        status,
        WINHTTP_CALLBACK_STATUS_GETPROXYFORURL_COMPLETE | WINHTTP_CALLBACK_STATUS_REQUEST_ERROR
    ) {
        return;
    }
    if let Some(waiters) = WAITERS.get()
        && let Some(sender) = waiters.lock_or_recover().get(&context)
    {
        let result = if status == WINHTTP_CALLBACK_STATUS_GETPROXYFORURL_COMPLETE {
            Ok(())
        } else if !information.is_null()
            && information_len as usize >= size_of::<WINHTTP_ASYNC_RESULT>()
        {
            // SAFETY: REQUEST_ERROR carries WINHTTP_ASYNC_RESULT, valid only during this callback.
            // Copy dwError, never retain the native pointer or credential-bearing diagnostic strings.
            let error =
                unsafe { information.cast::<WINHTTP_ASYNC_RESULT>().read_unaligned() }.dwError;
            Err(Failure::WinHttp(error))
        } else {
            Err(Failure::Internal)
        };
        let _ = sender.send(result);
    }
}

fn automatic(url: &str, ie: &WINHTTP_CURRENT_USER_IE_PROXY_CONFIG) -> Result<Vec<String>, Failure> {
    // SAFETY: inputs live through the lookup; WinHTTP's async completion carries only a numeric registry ID.
    // WinHttpGetProxyForUrlEx is the out-of-process version of GetProxyForUrl and preserves ordered DIRECT entries.
    unsafe {
        let session = Handle(WinHttpOpen(
            w!("Vibe Work"),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            WINHTTP_FLAG_ASYNC,
        ));
        if session.0.is_null() {
            return Err(Failure::Internal);
        }
        WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 5000).map_err(|_| Failure::Internal)?;
        let previous = WinHttpSetStatusCallback(
            session.0,
            Some(callback),
            WINHTTP_CALLBACK_FLAG_REQUEST_ERROR | WINHTTP_CALLBACK_FLAG_GETPROXYFORURL_COMPLETE,
            0,
        );
        if previous.is_some_and(|f| f as usize == usize::MAX) {
            return Err(Failure::Internal);
        }
        let mut resolver = Handle(std::ptr::null_mut());
        if WinHttpCreateProxyResolver(session.0, &raw mut resolver.0) != 0 {
            return Err(Failure::Internal);
        }
        let options = WINHTTP_AUTOPROXY_OPTIONS {
            dwFlags: if ie.lpszAutoConfigUrl.is_null() {
                WINHTTP_AUTOPROXY_AUTO_DETECT
            } else {
                WINHTTP_AUTOPROXY_CONFIG_URL
            },
            dwAutoDetectFlags: if ie.lpszAutoConfigUrl.is_null() {
                WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A
            } else {
                0
            },
            lpszAutoConfigUrl: PCWSTR(ie.lpszAutoConfigUrl.0),
            // Never send logged-in Windows credentials to a discovered PAC server automatically.
            fAutoLogonIfChallenged: false.into(),
            ..Default::default()
        };
        let wide: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
        let id = next_id().map_err(|_| Failure::Internal)?;
        let (sender, receiver) = mpsc::channel();
        let waiters = WAITERS.get_or_init(Mutex::default);
        waiters.lock_or_recover().insert(id, sender);
        let pending = WinHttpGetProxyForUrlEx(
            resolver.0,
            PCWSTR(wide.as_ptr()),
            &raw const options,
            Some(id),
        );
        let completion = if pending == ERROR_IO_PENDING.0 {
            receiver
                .recv_timeout(std::time::Duration::from_secs(12))
                .unwrap_or_else(|error| {
                    Err(match error {
                        mpsc::RecvTimeoutError::Timeout => Failure::Timeout,
                        mpsc::RecvTimeoutError::Disconnected => Failure::Internal,
                    })
                })
        } else {
            Err(Failure::WinHttp(pending))
        };
        waiters.lock_or_recover().remove(&id);
        completion?;
        let mut result = WINHTTP_PROXY_RESULT::default();
        if WinHttpGetProxyResult(resolver.0, &raw mut result) != 0 {
            return Err(Failure::Internal);
        }
        let out = entries(&result);
        WinHttpFreeProxyResult(&raw mut result);
        out.map_err(|_| Failure::Internal)
    }
}

fn entries(result: &WINHTTP_PROXY_RESULT) -> Result<Vec<String>, &'static str> {
    if result.cEntries == 0 || result.cEntries > 32 || result.pEntries.is_null() {
        return Err(FAILED);
    }
    // SAFETY: WinHttpGetProxyResult allocated exactly cEntries items; caller retains it until this copy returns.
    let entries = unsafe { std::slice::from_raw_parts(result.pEntries, result.cEntries as usize) };
    entries
        .iter()
        .map(|entry| {
            if !entry.fProxy.as_bool() || entry.fBypass.as_bool() {
                return Ok("direct://".to_owned());
            }
            let scheme = match entry.ProxyScheme {
                WINHTTP_INTERNET_SCHEME_HTTP => "http",
                WINHTTP_INTERNET_SCHEME_HTTPS => "https",
                WINHTTP_INTERNET_SCHEME_SOCKS => "socks4a",
                _ => return Err(FAILED),
            };
            let host = string(entry.pwszProxy)?;
            super::manual::endpoint(scheme, &host, entry.ProxyPort, None, None)
        })
        .collect()
}

fn next_id() -> Result<usize, &'static str> {
    let mut current = NEXT.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(1).ok_or(FAILED)?;
        match NEXT.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(current),
            Err(actual) => current = actual,
        }
    }
}
