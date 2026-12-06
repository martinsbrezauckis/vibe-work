//! "Remember this device", ShellX's scheme (the standalone Vault app has none), reproduced
//! exactly so ShellX and Vibe Work unlock each other's vault:
//! - a 32-byte random device secret, hex (`backend.rs:2360-2362` @ e38c2b5c), is stored in the OS
//!   credential store under an account
//!   `remembered-device-v1-<BLAKE3 hex of the profile folder path string>` (`:959-963,2349-2350`).
//!   ShellX's shared vault keeps ShellX's service `shellx-vault`; Vibe Work's own vaults and every other
//!   entry of the app use [`KEYRING_SERVICE`], and entries an older version kept under `shellx-vault`
//!   move there on first use (`remember_rename`);
//! - `rememberedKeyfileJson` in `profile.json` is the keyfile rewrapped under that secret
//!   (`Keyfile::rewrap(passphrase, device_secret)`, `:2364-2373`), so the secret unlocks the vault
//!   like a passphrase;
//! - a new secret is made on every passphrase unlock that keeps remembering, and turning it off
//!   deletes the entry (`:996-1024`).
//!
//! The OS entry naming of `keyring` 2.3.3 (ShellX) and `keyring-core` 1.0 stores is the same:
//! Windows target `<user>.<service>`, macOS login-keychain generic password (service, account),
//! Linux Secret Service attributes `service` + `username`.
//!
//! Windows wraps new values with a non-exportable per-user TPM key when available and migrates legacy values
//! on read; without a usable TPM it retains Credential Manager. ShellX can still open the vault with its password,
//! but does not understand these envelopes. The storage core and primary password keyfile remain compatible.
//!
//! Residual risk: Linux programs running as the same user can read the entry. Windows programs with the same
//! user token can operate the TPM key (this is NOT app binding). On macOS items receive the calling signed
//! app's trusted-app ACL at creation; old unbound items migrate once. Other binaries need Keychain consent.
//!
//! Linux: the Secret Service is a D-Bus service, and D-Bus can start one on request that then never answers. Every
//! call to it therefore runs with a deadline ([`bounded`]): opening the store [`CONNECT_TIMEOUT`] (no prompt can be
//! pending there), a read, write or delete [`CALL_TIMEOUT`] (the keyring may be showing its own unlock prompt). Past
//! the deadline the call fails with "the system keyring did not answer" and the app goes on without it.
//!
//! Depends on: keyring-core and the OS store crate, blake3, vault-core. Called by: `vault`, vw-keys (`existing`).
//! Invariant: secrets cross this module only as [`SecretString`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use vault_core::Keyfile;

use crate::error::VaultError;
use crate::secret::SecretString;

/// Longest wait for the OS store to open (Linux: the Secret Service's session; nothing asks the user there).
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Longest wait for one read, write or delete (Linux: it may wait for the keyring's own unlock prompt).
pub const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// What a call that ran out of time says.
pub const NO_ANSWER: &str = "the system keyring did not answer";

/// How long a keyring that did not answer is not asked again (Linux).
#[cfg(target_os = "linux")]
const SILENT_FOR: std::time::Duration = std::time::Duration::from_secs(30);
/// Why the app's fallback store keeps nothing (no OS credential store could be opened).
pub const NO_STORE: &str = "this computer has no system keyring";
/// What the person reads when the OS credential store itself failed (no Secret Service, no default collection, a
/// locked or refused store): the store by its name, never the store's own error text, which goes to the log.
#[cfg(target_os = "linux")]
pub const STORE_UNAVAILABLE: &str =
    "the system keyring (Secret Service) is not available or has no default keyring";
/// See the Linux text.
#[cfg(windows)]
pub const STORE_UNAVAILABLE: &str = "Windows Credential Manager is not available";
/// See the Linux text.
#[cfg(target_os = "macos")]
pub const STORE_UNAVAILABLE: &str = "the login keychain is not available";
/// See the Linux text.
#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub const STORE_UNAVAILABLE: &str = "the system keyring is not available";

/// A failure of the OS credential store as a [`VaultError::Remember`] in plain words: [`NO_ANSWER`] stays as it is,
/// anything else becomes [`STORE_UNAVAILABLE`] and the store's own text is logged.
#[must_use]
pub fn store_failure(raw: String) -> VaultError {
    if raw == NO_ANSWER {
        return VaultError::Remember(raw);
    }
    tracing::warn!(reason = %raw, "system credential store failed");
    VaultError::Remember(STORE_UNAVAILABLE.to_owned())
}

/// Runs `call` with a deadline on Linux (module doc); elsewhere it runs as it is. A call past the deadline keeps
/// its own thread until the store answers or the app quits; the caller gets [`NO_ANSWER`] at once.
///
/// # Errors
/// [`NO_ANSWER`] past `timeout`, or `call`'s own error.
pub fn bounded<T: Send + 'static>(
    timeout: std::time::Duration,
    call: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    if !cfg!(target_os = "linux") {
        return call();
    }
    let (sender, answer) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("os-credential-store".to_owned())
        .spawn(move || {
            let _ = sender.send(call());
        })
        .map_err(|error| error.to_string())?;
    answer
        .recv_timeout(timeout)
        .unwrap_or_else(|_| Err(NO_ANSWER.to_owned()))
}

/// OS credential store service name of every entry the app keeps (its bundle identifier).
pub const KEYRING_SERVICE: &str = "app.vibework.desktop";
/// ShellX's service name: its shared vault's remembered device, and where older versions kept every entry.
pub const SHELLX_KEYRING_SERVICE: &str = "shellx-vault";
/// Account prefix (ShellX's).
pub const ACCOUNT_PREFIX: &str = "remembered-device-v1";

/// The account for a profile folder, exactly as ShellX derives it.
#[must_use]
pub fn account_for(profile_dir: &Path) -> String {
    let raw = profile_dir.to_string_lossy();
    format!("{ACCOUNT_PREFIX}-{}", blake3::hash(raw.as_bytes()).to_hex())
}

/// Account prefix of Vibe Work's copy of its network-settings check key (an entry ShellX does not read).
pub const NETWORK_KEY_PREFIX: &str = "vibe-work-network-key-v1";

/// The account of that copy for a profile folder, derived as [`account_for`] derives the device secret's.
#[must_use]
pub fn network_key_account(profile_dir: &Path) -> String {
    let raw = profile_dir.to_string_lossy();
    format!(
        "{NETWORK_KEY_PREFIX}-{}",
        blake3::hash(raw.as_bytes()).to_hex()
    )
}

/// Account prefix for the app's long-lived Chrome owner identity and trusted policy.
pub const CHROME_OWNER_PREFIX: &str = "vibe-work-chrome-owner-v1";

/// The owner account for one app settings path, independent of the selected vault.
#[must_use]
pub fn chrome_owner_account(settings: &Path) -> String {
    format!(
        "{CHROME_OWNER_PREFIX}-{}",
        blake3::hash(settings.to_string_lossy().as_bytes()).to_hex()
    )
}

/// A fresh device secret: 32 random bytes, hex.
#[must_use]
pub fn new_device_secret() -> SecretString {
    let secret = SecretString::new(hex::encode(vault_core::random_bytes::<32>()));
    secret.register_named(
        vw_secrets::SecretKind::VaultValue,
        "remembered vault device",
    );
    secret
}

/// The keyfile rewrapped under the device secret, as pretty JSON (ShellX's format).
///
/// # Errors
/// [`VaultError::WrongPassphrase`] when `passphrase` does not open `primary`.
pub fn remembered_keyfile_json(
    primary: &Keyfile,
    passphrase: &SecretString,
    device_secret: &SecretString,
) -> Result<String, VaultError> {
    let rewrapped = primary
        .rewrap(passphrase.expose(), device_secret.expose())
        .map_err(|_| VaultError::WrongPassphrase)?;
    serde_json::to_string_pretty(&rewrapped).map_err(|e| VaultError::Corrupt(e.to_string()))
}

/// Where device secrets live. The product uses [`OsDeviceStore`]; tests and runs over SSH use
/// [`MemoryDeviceStore`] (Windows `CredRead` fails with 1312 without an interactive logon).
pub trait DeviceSecretStore: Send + Sync {
    /// The secret for `account`, if any.
    ///
    /// # Errors
    /// [`VaultError::Remember`] when the store fails.
    fn get(&self, account: &str) -> Result<Option<SecretString>, VaultError>;
    /// Stores or replaces the secret.
    ///
    /// # Errors
    /// [`VaultError::Remember`].
    fn set(&self, account: &str, secret: &SecretString) -> Result<(), VaultError>;
    /// Deletes it (absent is fine).
    ///
    /// # Errors
    /// [`VaultError::Remember`].
    fn delete(&self, account: &str) -> Result<(), VaultError>;
}

/// In-memory store (tests, SSH runs).
#[derive(Default)]
pub struct MemoryDeviceStore(Mutex<HashMap<String, SecretString>>, bool);

impl MemoryDeviceStore {
    /// The app's fallback when the OS store could not be opened: it keeps nothing. Every write is refused with the
    /// reason, so nothing reports itself kept across starts: the vault stays "not remembered" (the setup result says
    /// the password is needed at the next start) and Chrome Control's long-lived identity fails instead of pretending.
    #[must_use]
    pub fn temporary() -> Self {
        Self(Mutex::default(), true)
    }
}

impl DeviceSecretStore for MemoryDeviceStore {
    fn get(&self, account: &str) -> Result<Option<SecretString>, VaultError> {
        // The fallback never held Chrome Control's identity: its absence is the missing keyring, not a lost credential.
        if self.1 && account.starts_with(CHROME_OWNER_PREFIX) {
            return Err(VaultError::Remember(NO_STORE.to_owned()));
        }
        Ok(self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(account)
            .cloned())
    }

    fn set(&self, account: &str, secret: &SecretString) -> Result<(), VaultError> {
        if self.1 {
            return Err(VaultError::Remember(
                if account.starts_with(CHROME_OWNER_PREFIX) {
                    "Chrome Control needs the OS credential store"
                } else {
                    NO_STORE
                }
                .to_owned(),
            ));
        }
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account.to_owned(), secret.clone());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), VaultError> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(account);
        Ok(())
    }
}

/// The OS credential store (Windows Credential Manager, macOS login keychain, Linux Secret Service), with the
/// move of older entries to [`KEYRING_SERVICE`].
pub struct OsDeviceStore(crate::remember_rename::Renamed<OsNamedStore>);

/// The platform store addressed by service name.
pub(crate) struct OsNamedStore {
    #[cfg(not(target_os = "macos"))]
    store: Arc<keyring_core::api::CredentialStore>,
}

fn remember_error(error: &keyring_core::Error) -> VaultError {
    store_failure(error.to_string())
}

/// The platform's credential store (shared with vw-keys, which reads Vibe's own key entry for
/// the import offer).
///
/// # Errors
/// [`VaultError::Remember`] when the platform has no usable store (e.g. no Secret Service session
/// on Linux).
pub fn os_credential_store() -> Result<Arc<keyring_core::api::CredentialStore>, VaultError> {
    // Linux: a store that did not answer is not waited for again for a while (the app opens it twice at start); a
    // later open (a keyring set up while the app runs, `remember_late`) tries again.
    #[cfg(target_os = "linux")]
    static SILENT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    #[cfg(target_os = "linux")]
    if SILENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some_and(|at| at.elapsed() < SILENT_FOR)
    {
        return Err(VaultError::Remember(NO_ANSWER.to_owned()));
    }
    #[cfg(target_os = "linux")]
    let store: Arc<keyring_core::api::CredentialStore> = bounded(CONNECT_TIMEOUT, || {
        zbus_secret_service_keyring_store::Store::new()
            .map(|store| -> Arc<keyring_core::api::CredentialStore> { store })
            .map_err(|e| e.to_string())
    })
    .map_err(|error| {
        if error == NO_ANSWER {
            *SILENT.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(std::time::Instant::now());
        }
        store_failure(error)
    })?;
    #[cfg(windows)]
    let store: Arc<keyring_core::api::CredentialStore> =
        windows_native_keyring_store::Store::new().map_err(|e| remember_error(&e))?;
    #[cfg(target_os = "macos")]
    let store: Arc<keyring_core::api::CredentialStore> =
        apple_native_keyring_store::keychain::Store::new().map_err(|e| remember_error(&e))?;
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    return Err(VaultError::Remember(
        "no credential store on this platform".to_owned(),
    ));
    #[cfg(any(target_os = "linux", windows, target_os = "macos"))]
    Ok(store)
}

impl OsDeviceStore {
    /// Opens the platform store.
    ///
    /// # Errors
    /// [`VaultError::Remember`] when the platform has no usable store (e.g. no Secret Service
    /// session on Linux).
    pub fn new() -> Result<Self, VaultError> {
        Ok(Self(crate::remember_rename::Renamed::new(OsNamedStore {
            #[cfg(not(target_os = "macos"))]
            store: os_credential_store()?,
        })))
    }

    /// Keeps the remembered device of ShellX's shared vault at `profile_dir` under ShellX's service name, where
    /// ShellX reads and writes it.
    #[must_use]
    pub fn sharing_with_shellx(self, profile_dir: &Path) -> Self {
        Self(self.0.sharing(account_for(profile_dir)))
    }
}

impl DeviceSecretStore for OsDeviceStore {
    fn get(&self, account: &str) -> Result<Option<SecretString>, VaultError> {
        let found = self.0.get(account)?;
        if let Some(secret) = &found {
            secret.register_named(
                vw_secrets::SecretKind::VaultValue,
                "remembered vault device",
            );
        }
        Ok(found)
    }

    fn set(&self, account: &str, secret: &SecretString) -> Result<(), VaultError> {
        self.0.set(account, secret)
    }

    fn delete(&self, account: &str) -> Result<(), VaultError> {
        self.0.delete(account)
    }
}

impl OsNamedStore {
    #[cfg(not(target_os = "macos"))]
    fn entry(&self, service: &str, account: &str) -> Result<keyring_core::Entry, VaultError> {
        self.store
            .build(service, account, None)
            .map_err(|e| remember_error(&e))
    }
}

impl crate::remember_rename::NamedStore for OsNamedStore {
    fn read(&self, service: &str, account: &str) -> Result<Option<SecretString>, VaultError> {
        #[cfg(target_os = "macos")]
        let found = vw_platform::vault_keychain::get(
            service,
            account,
            vw_vocabulary::label("vaultKinds", "vibeWork"),
        )
        .map_err(store_failure)?
        .map(|bytes| {
            std::str::from_utf8(&bytes)
                .map(SecretString::new)
                .map_err(|_| VaultError::Remember("Keychain secret is not UTF-8".to_owned()))
        })
        .transpose()?;
        #[cfg(not(target_os = "macos"))]
        let entry = self.entry(service, account)?;
        #[cfg(not(target_os = "macos"))]
        let found = bounded(CALL_TIMEOUT, move || match entry.get_password() {
            Ok(secret) => Ok(Some(SecretString::new(secret))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.to_string()),
        })
        .map_err(store_failure)?;
        #[cfg(windows)]
        let found = match found {
            Some(stored) => {
                if let Some(secret) = crate::stored_secret::unprotect(account, &stored)? {
                    Some(secret)
                } else {
                    // Migrate the same value, including Chrome identity/policy; never regenerate an owner key.
                    crate::remember_rename::NamedStore::write(self, service, account, &stored)?;
                    Some(stored)
                }
            }
            None => None,
        };
        if let Some(secret) = &found {
            secret.register_named(
                vw_secrets::SecretKind::VaultValue,
                "remembered vault device",
            );
        }
        Ok(found)
    }

    fn write(&self, service: &str, account: &str, secret: &SecretString) -> Result<(), VaultError> {
        #[cfg(target_os = "macos")]
        return vw_platform::vault_keychain::set(
            service,
            account,
            vw_vocabulary::label("vaultKinds", "vibeWork"),
            secret.expose().as_bytes(),
        )
        .map_err(store_failure);
        #[cfg(not(target_os = "macos"))]
        {
            let entry = self.entry(service, account)?;
            #[cfg(windows)]
            let secret = crate::stored_secret::protect(account, secret)?;
            #[cfg(not(windows))]
            let secret = secret.clone();
            bounded(CALL_TIMEOUT, move || {
                entry
                    .set_password(secret.expose())
                    .map_err(|e| e.to_string())
            })
            .map_err(store_failure)
        }
    }

    fn remove(&self, service: &str, account: &str) -> Result<(), VaultError> {
        #[cfg(target_os = "macos")]
        return vw_platform::vault_keychain::delete(service, account).map_err(store_failure);
        #[cfg(not(target_os = "macos"))]
        {
            let entry = self.entry(service, account)?;
            bounded(CALL_TIMEOUT, move || match entry.delete_credential() {
                Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
                Err(error) => Err(error.to_string()),
            })
            .map_err(store_failure)
        }
    }
}

#[cfg(test)]
#[path = "remember_store_tests.rs"]
mod store_tests;
