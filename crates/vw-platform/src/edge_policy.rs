//! Local managed Edge policy sources. Read only; used by the optional browser setup diagnostics.
use serde_json::Value;

#[cfg(target_os = "linux")]
/// Reads local managed Edge policies without modifying them. Missing/unreadable sources are omitted.
#[must_use]
pub fn read() -> Vec<Value> {
    read_dir(std::path::Path::new("/etc/opt/edge/policies/managed"))
}

#[cfg(target_os = "linux")]
fn read_dir(path: &std::path::Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    let mut merged = serde_json::Map::new();
    for path in paths {
        if std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= 1024 * 1024)
            && let Ok(bytes) = std::fs::read(path)
            && let Ok(Value::Object(values)) = serde_json::from_slice::<Value>(&bytes)
        {
            merged.extend(values);
        }
    }
    vec![Value::Object(merged)]
}

#[cfg(target_os = "macos")]
/// Reads local managed Edge policies without modifying them. Missing/unreadable sources are omitted.
#[must_use]
pub fn read() -> Vec<Value> {
    let mut paths = vec![std::path::PathBuf::from(
        "/Library/Managed Preferences/com.microsoft.Edge.plist",
    )];
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(
            std::path::PathBuf::from(home)
                .join("Library/Managed Preferences/com.microsoft.Edge.plist"),
        );
    }
    read_plists(
        std::path::Path::new("/usr/bin/plutil"),
        paths,
        POLICY_READ_DEADLINE,
    )
}

/// Browser setup waits at most this long, in total, for the managed Edge policy. A slow or hung policy source is
/// treated like a missing one so setup can continue.
#[cfg(target_os = "macos")]
const POLICY_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// Converts each plist to JSON with `program`, all within one shared deadline. A source that is missing, malformed,
/// not JSON, or still running at the deadline (the converter is then killed and reaped) is omitted.
#[cfg(any(target_os = "macos", all(unix, test)))]
fn read_plists(
    program: &std::path::Path,
    paths: Vec<std::path::PathBuf>,
    deadline: std::time::Duration,
) -> Vec<Value> {
    let end = std::time::Instant::now() + deadline;
    paths
        .into_iter()
        .filter_map(|path| plist_json(program, &path, end))
        .collect()
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn plist_json(
    program: &std::path::Path,
    path: &std::path::Path,
    end: std::time::Instant,
) -> Option<Value> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    // A managed policy plist is small; the cap bounds a converter that never stops writing.
    const MAX_OUTPUT: u64 = 1024 * 1024;
    if end <= std::time::Instant::now() {
        return None;
    }
    let mut child = Command::new(program)
        .args(["-convert", "json", "-o", "-"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(MAX_OUTPUT).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    // After the exit or the kill the pipe closes, so the reader ends.
    let bytes = reader.join().ok().flatten();
    status
        .filter(std::process::ExitStatus::success)
        .and(bytes)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

#[cfg(any(windows, test))]
enum RegistryValue {
    Dword(u32),
    String(String),
    Other,
}

#[cfg(any(windows, test))]
fn registry_policy(
    value: impl Fn(&str) -> Option<RegistryValue>,
    list: impl Fn(&str) -> Vec<RegistryValue>,
) -> Value {
    let mut values = serde_json::Map::new();
    if let Some(RegistryValue::Dword(value)) = value("NativeMessagingUserLevelHosts") {
        values.insert(
            "NativeMessagingUserLevelHosts".into(),
            Value::Bool(value != 0),
        );
    }
    if let Some(RegistryValue::String(text)) = value("ExtensionSettings")
        && let Ok(value) = serde_json::from_str(&text)
    {
        values.insert("ExtensionSettings".into(), value);
    }
    for name in [
        "NativeMessagingBlocklist",
        "NativeMessagingAllowlist",
        "ExtensionInstallBlocklist",
        "ExtensionInstallAllowlist",
    ] {
        let entries: Vec<_> = list(name)
            .into_iter()
            .filter_map(|value| match value {
                RegistryValue::String(text) => Some(Value::String(text.trim().to_owned())),
                _ => None,
            })
            .collect();
        if !entries.is_empty() {
            values.insert(name.into(), Value::Array(entries));
        }
    }
    Value::Object(values)
}

#[cfg(windows)]
fn registry_value(raw: &winreg::RegValue) -> RegistryValue {
    use winreg::{
        enums::{REG_DWORD, REG_SZ},
        types::FromRegValue,
    };
    match raw.vtype {
        REG_DWORD => u32::from_reg_value(raw).map_or(RegistryValue::Other, RegistryValue::Dword),
        REG_SZ => String::from_reg_value(raw).map_or(RegistryValue::Other, RegistryValue::String),
        _ => RegistryValue::Other,
    }
}

#[cfg(windows)]
fn read_key(root: &winreg::RegKey) -> Value {
    registry_policy(
        |name| {
            root.get_raw_value(name)
                .ok()
                .map(|raw| registry_value(&raw))
        },
        |name| {
            root.open_subkey(name).ok().map_or_else(Vec::new, |key| {
                key.enum_values()
                    .filter_map(Result::ok)
                    .map(|(_, raw)| registry_value(&raw))
                    .collect()
            })
        },
    )
}

#[cfg(windows)]
/// Reads local managed Edge policies without modifying them. Missing/unreadable sources are omitted.
#[must_use]
pub fn read() -> Vec<Value> {
    [winreg::HKLM, winreg::HKCU]
        .into_iter()
        .filter_map(|hive| {
            hive.open_subkey(r"Software\Policies\Microsoft\Edge")
                .ok()
                .map(|key| read_key(&key))
        })
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
/// Reads local managed Edge policies without modifying them. Missing/unreadable sources are omitted.
#[must_use]
pub fn read() -> Vec<Value> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn registry_values_keep_types_unicode_and_only_recognized_lists() {
        let values = |name: &str| match name {
            "NativeMessagingUserLevelHosts" => Some(RegistryValue::Dword(0)),
            "ExtensionSettings" => Some(RegistryValue::String(
                r#"{"*":{"installation_mode":"blocked"}}"#.into(),
            )),
            _ => None,
        };
        let lists = |name: &str| match name {
            "NativeMessagingAllowlist" => vec![
                RegistryValue::String("host.Vārtiņš ; $`&".into()),
                RegistryValue::Other,
            ],
            "ExtensionInstallBlocklist" => vec![RegistryValue::String("  *  ".into())],
            _ => Vec::new(),
        };
        assert_eq!(
            registry_policy(values, lists),
            json!({
                "NativeMessagingUserLevelHosts":false,
                "ExtensionSettings":{"*":{"installation_mode":"blocked"}},
                "NativeMessagingAllowlist":["host.Vārtiņš ; $`&"],
                "ExtensionInstallBlocklist":["*"]
            })
        );
        assert_eq!(
            registry_policy(|_| Some(RegistryValue::Other), |_| Vec::new()),
            json!({})
        );
        assert_eq!(
            registry_policy(
                |name| (name == "NativeMessagingUserLevelHosts").then_some(RegistryValue::Dword(2)),
                |_| Vec::new()
            ),
            json!({"NativeMessagingUserLevelHosts":true})
        );
        assert_eq!(
            registry_policy(
                |_| Some(RegistryValue::String("invalid JSON".into())),
                |_| Vec::new()
            ),
            json!({})
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_registry_reader_uses_utf16_and_ignores_other_value_types() {
        struct Scratch(String);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = winreg::HKCU.delete_subkey_all(&self.0);
            }
        }
        let scratch = Scratch(format!(
            r"Software\VibeWorkTests\EdgePolicy-{}",
            std::process::id()
        ));
        let (key, _) = winreg::HKCU.create_subkey(&scratch.0).unwrap();
        key.set_value("NativeMessagingUserLevelHosts", &0u32)
            .unwrap();
        key.set_value(
            "ExtensionSettings",
            &r#"{"*":{"installation_mode":"blocked"}}"#,
        )
        .unwrap();
        let (list, _) = key.create_subkey("NativeMessagingAllowlist").unwrap();
        list.set_value("1", &"host.Vārtiņš ; $`&").unwrap();
        list.set_value("2", &1u32).unwrap();
        assert_eq!(
            read_key(&key),
            json!({
                "NativeMessagingUserLevelHosts":false,
                "ExtensionSettings":{"*":{"installation_mode":"blocked"}},
                "NativeMessagingAllowlist":["host.Vārtiņš ; $`&"]
            })
        );
        key.set_value("ExtensionSettings", &vec!["wrong", "type"])
            .unwrap();
        key.set_value("NativeMessagingUserLevelHosts", &"0")
            .unwrap();
        assert_eq!(
            read_key(&key),
            json!({"NativeMessagingAllowlist":["host.Vārtiņš ; $`&"]})
        );
    }

    /// A converter script the tests can run at once. It is written through one handle that is made executable,
    /// synced and closed before anything runs it, and a first start proves it runs: another test thread that forks
    /// while the file is open for writing leaves a copy of that handle in the child until the child execs, and an
    /// exec of the script fails with "text file busy" until then. `plist_json` answers a failed start with an
    /// omitted source, which these tests would read as "malformed" or "slow" and pass or fail for the wrong reason.
    #[cfg(unix)]
    fn converter(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        file.set_permissions(std::fs::Permissions::from_mode(0o755))
            .unwrap();
        file.sync_all().unwrap();
        drop(file);
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let started = std::process::Command::new(&path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            match started {
                Ok(mut child) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return path;
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && std::time::Instant::now() < give_up =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => panic!(
                    "the test converter {} cannot be started: {error}",
                    path.display()
                ),
            }
        }
    }

    /// A managed policy read that never answers must not hold browser setup: both sources end at the one shared
    /// deadline and nothing is returned for them.
    #[cfg(unix)]
    #[test]
    fn a_slow_policy_converter_ends_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let slow = converter(dir.path(), "slow", "exec sleep 6");
        let started = std::time::Instant::now();
        let read = read_plists(
            &slow,
            vec!["/one.plist".into(), "/two.plist".into()],
            std::time::Duration::from_millis(400),
        );
        assert_eq!(read, Vec::<serde_json::Value>::new());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    /// Fast, missing and malformed sources keep their meaning: only a JSON value from a converter that exits
    /// successfully is a policy; the others are omitted.
    #[cfg(unix)]
    #[test]
    fn missing_and_malformed_policy_sources_are_omitted_and_good_ones_kept() {
        let dir = tempfile::tempdir().unwrap();
        let good = converter(
            dir.path(),
            "good",
            "echo '{\"NativeMessagingUserLevelHosts\":false}'",
        );
        let garbage = converter(dir.path(), "garbage", "echo 'not json'");
        let failing = converter(dir.path(), "failing", "echo '{}'; exit 1");
        let deadline = std::time::Duration::from_secs(5);
        assert_eq!(
            read_plists(&good, vec!["/a.plist".into()], deadline),
            vec![json!({"NativeMessagingUserLevelHosts":false})]
        );
        assert_eq!(
            read_plists(&garbage, vec!["/a.plist".into()], deadline),
            Vec::<serde_json::Value>::new()
        );
        assert_eq!(
            read_plists(&failing, vec!["/a.plist".into()], deadline),
            Vec::<serde_json::Value>::new()
        );
        let missing = dir.path().join("missing");
        assert_eq!(
            read_plists(&missing, vec!["/a.plist".into()], deadline),
            Vec::<serde_json::Value>::new()
        );
    }
}
