//! A local NTFS image held across Authenticode verification and probe process creation.

use super::{IdentityProvider, windows_identity};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
    process::CommandExt,
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, Command, Stdio};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Security::Cryptography::{
    CERT_NAME_STR_REVERSE_FLAG, CERT_SHA256_HASH_PROP_ID, CERT_STRING_TYPE, CERT_X500_NAME_STR,
    CertGetCertificateContextProperty, CertNameToStrW, X509_ASN_ENCODING,
};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
    WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain,
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
    VOLUME_NAME_GUID,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::PCWSTR;

fn denied(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn handle(file: &File) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

fn node(path: &Path, directory: bool, root: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT;
    if directory {
        flags |= FILE_FLAG_BACKUP_SEMANTICS;
    }
    let share = if root {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ
    };
    let file = OpenOptions::new()
        .read(true)
        .share_mode(share.0)
        .custom_flags(flags.0)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(denied("ShellX Cut needs a plain file and directory path"));
    }
    Ok(file)
}

fn local_ntfs_root(root: &File) -> io::Result<PathBuf> {
    let mut fs = [0; 16];
    // SAFETY: all buffers are writable for the supplied lengths and the directory handle stays open.
    unsafe { GetVolumeInformationByHandleW(handle(root), None, None, None, None, Some(&mut fs)) }?;
    if !fs.starts_with(&[78, 84, 70, 83, 0]) {
        return Err(denied("ShellX Cut needs a local NTFS volume"));
    }
    let mut path = [0; 128];
    // SAFETY: the root is held open and Win32 receives the whole output buffer.
    let length =
        unsafe { GetFinalPathNameByHandleW(handle(root), &mut path, VOLUME_NAME_GUID) } as usize;
    if length == 0 || length >= path.len() {
        return Err(denied(
            "the ShellX Cut volume could not be fixed for launch",
        ));
    }
    let mut path = OsString::from_wide(&path[..length]);
    if path
        .as_os_str()
        .encode_wide()
        .last()
        .is_none_or(|last| last != u16::from(b'\\'))
    {
        path.push("\\");
    }
    let path = PathBuf::from(path);
    if path.components().count() != 2
        || !path
            .as_os_str()
            .to_string_lossy()
            .starts_with(r"\\?\Volume{")
    {
        return Err(denied("ShellX Cut needs a local volume root"));
    }
    Ok(path)
}

struct Image {
    file: File,
    path: PathBuf,
    launch_path: PathBuf,
    drive: u8,
    _ancestors: Vec<File>,
}

fn system_directory() -> io::Result<PathBuf> {
    let mut buffer = [0; 260];
    // SAFETY: the OS writes only within the supplied UTF-16 output buffer.
    let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(denied("Windows has no usable system directory"));
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..length])))
}

fn system_drive(directory: &Path) -> io::Result<u8> {
    match directory.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Ok(letter),
            _ => Err(denied("The Windows system directory has no local drive")),
        },
        _ => Err(denied("The Windows system directory has no local drive")),
    }
}

impl Image {
    fn open(input: &Path) -> io::Result<Self> {
        if !input
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(denied("ShellX Cut needs a Windows executable image"));
        }
        let mut components = input.components();
        let Some(Component::Prefix(disk)) = components.next() else {
            return Err(denied("the ShellX Cut image needs an absolute local path"));
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = disk.kind() else {
            return Err(denied("ShellX Cut needs an ordinary local drive path"));
        };
        if components.next() != Some(Component::RootDir) {
            return Err(denied("the ShellX Cut image needs an absolute path"));
        }
        let root = PathBuf::from(format!("{}:\\", char::from(letter)));
        let root = node(&root, true, true)?;
        // Use the physical volume GUID after the initial drive lookup. A later drive-letter change cannot
        // redirect the calls beneath this point. Each parent is opened before the next component is traversed.
        let mut path = local_ntfs_root(&root)?;
        let mut launch_path = PathBuf::from(format!("\\\\?\\{}:\\", char::from(letter)));
        let mut ancestors = vec![root];
        let mut components = components.peekable();
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(denied("the ShellX Cut path has a relative component"));
            };
            if name.encode_wide().any(|unit| matches!(unit, 0 | 58)) {
                return Err(denied("the ShellX Cut path names an alternate stream"));
            }
            path.push(name);
            launch_path.push(name);
            let directory = components.peek().is_some();
            let file = node(&path, directory, false)?;
            if directory {
                ancestors.push(file);
            } else {
                return Ok(Self {
                    file,
                    path,
                    launch_path,
                    drive: letter,
                    _ancestors: ancestors,
                });
            }
        }
        Err(denied("no ShellX Cut image was selected"))
    }
}

struct Authenticode;

impl IdentityProvider<Image> for Authenticode {
    fn verify(&self, image: &Image) -> io::Result<()> {
        let name = wide(&image.path);
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let mut file = WINTRUST_FILE_INFO {
            cbStruct: u32::try_from(size_of::<WINTRUST_FILE_INFO>()).unwrap_or_default(),
            pcwszFilePath: PCWSTR(name.as_ptr()),
            hFile: handle(&image.file),
            ..Default::default()
        };
        let mut data = WINTRUST_DATA {
            cbStruct: u32::try_from(size_of::<WINTRUST_DATA>()).unwrap_or_default(),
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 {
                pFile: &raw mut file,
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
            ..Default::default()
        };
        // SAFETY: the populated WinTrust structures, image handle, and UTF-16 pathname remain live
        // until the verification state has been read and closed. This action never displays UI.
        let status =
            unsafe { WinVerifyTrust(HWND::default(), &raw mut action, (&raw mut data).cast()) };
        let subject = if status == 0 {
            signer_subject(data.hWVTStateData)
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Windows could not verify the ShellX Cut signature ({status:#x})"),
            ))
        };
        if !data.hWVTStateData.is_invalid() {
            data.dwStateAction = WTD_STATEACTION_CLOSE;
            // SAFETY: same verification data and action, now closing the provider's state.
            let _ =
                unsafe { WinVerifyTrust(HWND::default(), &raw mut action, (&raw mut data).cast()) };
        }
        if !windows_identity(true, &subject?) {
            return Err(denied("the signer is not the ShellX Cut publisher"));
        }
        Ok(())
    }
}

// Shared by the measured 0.6.201 and 0.6.202 chains. The short-lived leaves and the
// AOC issuing intermediates vary. This pins the Microsoft ID Verified Code Signing PCA 2021.
const WINDOWS_SIGNING_PCA: [u8; 32] = [
    0x3d, 0x29, 0x79, 0x8c, 0xc5, 0xd3, 0xf0, 0x64, 0x4a, 0x7e, 0x0d, 0xc9, 0xcb, 0x1c, 0xad, 0xe5,
    0x23, 0xea, 0x5e, 0xc8, 0x3b, 0x33, 0x51, 0x09, 0xb6, 0x05, 0xbf, 0xea, 0xa7, 0xd5, 0xf5, 0xc1,
];

fn signer_subject(state: HANDLE) -> io::Result<String> {
    if state.is_invalid() {
        return Err(denied("Windows returned no trusted publisher"));
    }
    // SAFETY: WinTrust owns these records until its caller closes the verified state. Each pointer
    // is checked before dereference, and only the accepted leaf at index zero is read.
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        if provider.is_null() {
            return Err(denied("Windows returned no signature provider"));
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, false, 0);
        if signer.is_null() {
            return Err(denied("Windows returned no signature signer"));
        }
        let chain_len = (*signer).csCertChain;
        let pinned = chain_len <= 16
            && (1..chain_len).any(|index| {
                let certificate = WTHelperGetProvCertFromChain(signer, index);
                let Some(provider) = certificate.as_ref() else {
                    return false;
                };
                if provider.pCert.is_null() {
                    return false;
                }
                let mut size = 32;
                let mut hash = [0; 32];
                CertGetCertificateContextProperty(
                    provider.pCert,
                    CERT_SHA256_HASH_PROP_ID,
                    Some(hash.as_mut_ptr().cast()),
                    &raw mut size,
                )
                .is_ok()
                    && size == 32
                    && hash == WINDOWS_SIGNING_PCA
            });
        if !pinned {
            return Err(denied(
                "Windows could not verify the ShellX Cut publisher's signing authority",
            ));
        }
        let leaf = WTHelperGetProvCertFromChain(signer, 0);
        let leaf = leaf
            .as_ref()
            .and_then(|leaf| leaf.pCert.as_ref())
            .and_then(|cert| cert.pCertInfo.as_ref())
            .ok_or_else(|| denied("Windows returned no signer certificate"))?;
        let flags = CERT_STRING_TYPE(CERT_X500_NAME_STR.0 | CERT_NAME_STR_REVERSE_FLAG);
        let mut name = [0; 512];
        let length = CertNameToStrW(
            X509_ASN_ENCODING,
            &raw const leaf.Subject,
            flags,
            Some(&mut name),
        ) as usize;
        if length <= 1 || length > name.len() || name[length - 1] != 0 {
            return Err(denied("Windows returned an unreadable publisher subject"));
        }
        String::from_utf16(&name[..length - 1]).map_err(|_| denied("invalid publisher subject"))
    }
}

/// The two approved ShellX Cut roles.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A locally installed stdio sidecar.
    Sidecar,
    /// An interactive installer supplied by the approved release fixture.
    Installer,
}

/// The exact held executable checked against the compiled Cut publisher.
/// Verification binds the permitted role and version to these bytes.
pub struct CutImage {
    image: Image,
    purpose: Purpose,
    version: [u16; 4],
}

impl CutImage {
    /// Opens an executable and verifies its publisher while the image and its ancestors are held.
    /// # Errors
    /// The path cannot be fixed in place, or Windows refuses its signing identity.
    pub fn verify(path: &Path, purpose: Purpose) -> io::Result<Self> {
        let image = Image::open(path)?;
        if !image
            .drive
            .eq_ignore_ascii_case(&system_drive(&system_directory()?)?)
        {
            return Err(denied(
                "The verified ShellX Cut launch needs the Windows system drive",
            ));
        }
        Authenticode.verify(&image)?;
        let version = super::pe_role::version(&image.file, purpose)?;
        Ok(Self {
            image,
            purpose,
            version,
        })
    }

    /// Returns the same file that `WinTrust` verified, for exact artifact/role comparisons.
    #[must_use]
    pub fn file(&self) -> &File {
        &self.image.file
    }

    /// The fixed version from the authenticated PE resource for this role.
    #[must_use]
    pub const fn version(&self) -> [u16; 4] {
        self.version
    }

    /// Starts a verified installer as the desktop user, holding the image through process creation.
    /// # Errors
    /// The image has a different role or Windows cannot create the setup process.
    pub fn start(self) -> io::Result<Child> {
        if self.purpose != Purpose::Installer {
            return Err(denied("ShellX Cut setup needs a verified installer"));
        }
        let (mut command, _launch) = self.command()?;
        command.spawn()
    }

    /// Starts the verified Cut MCP sidecar with owned pipes and kill-on-drop.
    /// # Errors
    /// The image has a different role or Windows cannot create the tool server.
    pub fn start_sidecar(self) -> io::Result<tokio::process::Child> {
        if self.purpose != Purpose::Sidecar {
            return Err(denied("ShellX Cut tools need a verified tool server"));
        }
        let (mut command, _launch) = self.command()?;
        command
            .creation_flags(CREATE_NO_WINDOW.0)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
    }

    fn command(&self) -> io::Result<(Command, File)> {
        let system = system_directory()?;
        let drive = system_drive(&system)?;
        if !self.image.drive.eq_ignore_ascii_case(&drive) {
            return Err(denied(
                "The verified ShellX Cut launch needs the Windows system drive",
            ));
        }
        // CreateProcessW refused a volume GUID name on the native guest. Only use the system's
        // existing drive letter, which an ordinary account cannot shadow or redefine. All directory
        // components remain pinned by their GUID-path handles, and the DOS spelling must resolve to
        // the same held file. See Microsoft's "Defining an MS-DOS Device Name".
        let launch = node(&self.image.launch_path, false, false)?;
        if crate::final_path::identity(&launch)?.0
            != crate::final_path::identity(&self.image.file)?.0
        {
            return Err(denied("The verified ShellX Cut image path changed"));
        }
        let windows = system
            .parent()
            .ok_or_else(|| denied("Windows has no system root"))?;
        let search_path = if self.purpose == Purpose::Installer {
            // Cut's interactive installer uses the system Windows PowerShell for its engine check.
            std::env::join_paths([
                system.clone(),
                system.join("WindowsPowerShell").join("v1.0"),
            ])
            .map_err(io::Error::other)?
        } else {
            system.as_os_str().to_owned()
        };
        let mut command = Command::new(&self.image.launch_path);
        command
            .current_dir(&system)
            .env_clear()
            .env("SystemRoot", windows)
            .env("WINDIR", windows)
            .env("SystemDrive", format!("{}:", char::from(drive)))
            .env("ComSpec", system.join("cmd.exe"))
            .env("Path", search_path);
        for name in ["LOCALAPPDATA", "APPDATA", "USERPROFILE", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        Ok((command, launch))
    }
}

/// A private app-owned staging location. Its lease excludes other app instances through setup exit.
pub struct CutStage {
    directory: PathBuf,
    file: PathBuf,
    _lease: File,
}

fn stage_root(app_data: &Path) -> io::Result<PathBuf> {
    if !app_data.is_absolute() {
        return Err(denied("ShellX Cut needs the app's absolute data path"));
    }
    let base = app_data.join("cut-installers");
    crate::private_file::ensure_private_dir(&base).map_err(io::Error::other)?;
    if std::fs::symlink_metadata(&base)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(denied("ShellX Cut needs a plain staging directory"));
    }
    Ok(base)
}

fn stage_lease(base: &Path) -> io::Result<File> {
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(base.join("staging.lock"))?;
    let metadata = lease.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(denied("ShellX Cut needs a plain staging lock"));
    }
    Ok(lease)
}

fn clean_stage(directory: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(denied("ShellX Cut staging is not a plain directory"));
    }
    let handle = cap_std::fs::Dir::from_std_file(node(directory, true, false)?);
    match handle.remove_file("setup.exe") {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    drop(handle);
    std::fs::remove_dir(directory)
}

fn recover_stages(base: &Path, _lease: &File) -> io::Result<()> {
    for entry in std::fs::read_dir(base)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_prefix("installer-"))
        else {
            continue;
        };
        if id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            // A setup process can outlive a crashed app. If Windows still holds the image,
            // leave it in place and retry on the next launch or download.
            let _ = clean_stage(&entry.path());
        }
    }
    Ok(())
}

impl CutStage {
    /// Recovers abandoned stages on desktop startup, using the same lease as new downloads.
    /// # Errors
    /// The app data is unavailable or another app instance owns a live stage.
    pub fn recover(app_data: &Path) -> io::Result<()> {
        match std::fs::symlink_metadata(app_data.join("cut-installers")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        let base = stage_root(app_data)?;
        let lease = stage_lease(&base)?;
        recover_stages(&base, &lease)
    }

    /// Exclusively creates a stage under the desktop's protected app-data root.
    /// # Errors
    /// The path is not private, a stage is already in use, or the files cannot be created.
    pub fn new(app_data: &Path) -> io::Result<(Self, File)> {
        let base = stage_root(app_data)?;
        let lease = stage_lease(&base)?;
        recover_stages(&base, &lease)?;
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let directory = base.join(format!("installer-{:032x}", u128::from_ne_bytes(random)));
        std::fs::create_dir(&directory)?;
        let stage = Self {
            file: directory.join("setup.exe"),
            directory,
            _lease: lease,
        };
        crate::private_file::ensure_private_dir(&stage.directory).map_err(io::Error::other)?;
        let file =
            crate::private_file::create_private_new(&stage.file).map_err(io::Error::other)?;
        Ok((stage, file))
    }

    /// Path of the one file owned by this stage.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for CutStage {
    fn drop(&mut self) {
        let _ = clean_stage(&self.directory);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_only_abandoned_installer_stages() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (live, file) = CutStage::new(temp.path())?;
        assert!(CutStage::recover(temp.path()).is_err());
        assert!(live.path().is_file());
        drop(file);
        drop(live);
        let root = temp.path().join("cut-installers");
        let stale = root.join("installer-00000000000000000000000000000001");
        let other = root.join("not-an-installer");
        std::fs::create_dir(&stale)?;
        std::fs::create_dir(&other)?;
        std::fs::write(stale.join("setup.exe"), b"incomplete download")?;
        std::fs::write(other.join("setup.exe"), b"unrelated")?;
        CutStage::recover(temp.path())?;
        assert!(!stale.exists());
        assert!(other.join("setup.exe").is_file());
        Ok(())
    }

    #[test]
    fn holds_the_native_file_and_parent_across_a_replacement_attempt() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().join("parent");
        let file = parent.join("image.exe");
        std::fs::create_dir(&parent)?;
        std::fs::write(&file, b"owned fixture")?;
        let held = Image::open(&file)?;
        let launch = node(&held.launch_path, false, false)?;
        assert_eq!(
            crate::final_path::identity(&launch)?.0,
            crate::final_path::identity(&held.file)?.0
        );
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    assert!(std::fs::rename(&file, parent.join("new.exe")).is_err());
                    assert!(std::fs::rename(&parent, temp.path().join("new-parent")).is_err());
                    assert!(
                        OpenOptions::new()
                            .write(true)
                            .truncate(true)
                            .open(&file)
                            .is_err()
                    );
                })
                .join()
                .map_err(|_| io::Error::other("replacement control failed"))
        })?;
        assert_eq!(std::fs::read(&held.path)?, b"owned fixture");
        drop(launch);
        drop(held);
        std::fs::rename(&file, parent.join("new.exe"))?;
        std::fs::rename(&parent, temp.path().join("new-parent"))?;
        Ok(())
    }
}
