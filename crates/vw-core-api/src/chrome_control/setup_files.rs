//! Checked registration I/O for setup and repair. Directory handles pin every ancestor; reads refuse links
//! and reparse points, and writes use fresh temporary files followed by a same-directory rename.
use super::ChromeControlConfig;
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::fs::{Dir, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path};

#[path = "setup_files_retry.rs"]
mod retry;

/// One operation on a file a Windows scanner may hold for a moment: waits for it (bounded), like the replacing rename.
fn busy<T>(op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry::busy(cfg!(windows), op, std::thread::sleep)
}

#[cfg(all(test, windows))]
#[path = "setup_files_busy_tests.rs"]
mod busy_tests;

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "Browser setup path is not a plain file or folder",
    )
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn parent(config: &ChromeControlConfig, path: &Path, create: bool) -> io::Result<Dir> {
    parent_with(config, path, create, true)
}

fn parent_with(
    config: &ChromeControlConfig,
    path: &Path,
    create: bool,
    record_access: bool,
) -> io::Result<Dir> {
    let folder = path.parent().ok_or_else(refused)?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if config.is_macos()
        && folder
            .file_name()
            .is_some_and(|name| name == "NativeMessagingHosts")
    {
        return native_host_parent(config, folder, create, record_access);
    }
    if !folder.is_absolute() {
        return Err(refused());
    }
    let mut root = std::path::PathBuf::new();
    let mut parts = folder.components().peekable();
    while matches!(
        parts.peek(),
        Some(Component::Prefix(_) | Component::RootDir)
    ) {
        root.push(parts.next().ok_or_else(refused)?.as_os_str());
    }
    let mut current = root.clone();
    if record_access {
        access(config, Access::ReadDir, &current)?;
    }
    let mut dir = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(refused());
        };
        current.push(name);
        if create {
            if record_access {
                access(config, Access::CreateDir, &current)?;
            }
            match dir.create_dir(name) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        if record_access {
            access(config, Access::ReadDir, &current)?;
        }
        let meta = dir.symlink_metadata(name)?;
        if linked(&meta) || !meta.is_dir() {
            return Err(refused());
        }
        dir = dir.open_dir_nofollow(name)?;
        if linked(&dir.dir_metadata()?) {
            return Err(refused());
        }
    }
    Ok(dir)
}

/// The volume and file id of a file, as Windows and Unix give them.
type Id = vw_platform::final_path::FileIdentity;

fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "Browser setup file changed while it was in use",
    )
}

/// The file one checked operation met first at its name. While the operation waits for a scanner (Windows only),
/// every later attempt must meet that same file, so the wait never lets another file take its place.
#[derive(Default)]
struct FirstMet(Option<Id>);

impl FirstMet {
    fn meet(&mut self, now: Option<Id>) -> io::Result<()> {
        match (self.0, now) {
            (Some(first), Some(now)) if first != now => Err(changed()),
            (None, Some(now)) => {
                self.0 = Some(now);
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Identity of the entry at `path`, from an open that asks for no access, so it works while a scanner holds the file.
/// Windows only: elsewhere nothing waits, so one inspection and one open stay as they were.
#[cfg(windows)]
fn entry_id(path: &Path) -> io::Result<Option<Id>> {
    let entry = vw_platform::final_path::open_metadata_no_follow(path)?;
    Ok(Some(vw_platform::final_path::identity(&entry)?.0))
}

#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)]
fn entry_id(_: &Path) -> io::Result<Option<Id>> {
    Ok(None)
}

/// Windows: the folder `path` names is the very folder `dir` pins, so an identity read through the path is the pinned
/// entry's identity. Elsewhere nothing waits and the open stays as it was.
#[cfg(windows)]
fn same_folder(dir: &Dir, path: &Path) -> io::Result<()> {
    let folder = path.parent().ok_or_else(refused)?;
    let pinned = vw_platform::final_path::identity(&dir.try_clone()?.into_std_file())?.0;
    let named = vw_platform::final_path::open_metadata_no_follow(folder)?;
    if vw_platform::final_path::identity(&named)?.0 == pinned {
        Ok(())
    } else {
        Err(changed())
    }
}

#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)]
fn same_folder(_: &Dir, _: &Path) -> io::Result<()> {
    Ok(())
}

fn handle_id(file: &cap_std::fs::File) -> io::Result<Id> {
    let plain = file.try_clone()?.into_std();
    Ok(vw_platform::final_path::identity(&plain)?.0)
}

/// One attempt to inspect the entry `name` (inside `dir`, whose full path is `path`) and open it: the inspection and
/// the open are one unit. On Windows the opened handle must be the very file inspected, and the file `pin` met on an
/// earlier attempt of the same operation.
fn open_once(
    dir: &Dir,
    path: &Path,
    name: &Path,
    pin: &mut FirstMet,
) -> io::Result<Option<cap_std::fs::File>> {
    let meta = match dir.symlink_metadata(name) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if linked(&meta) || !meta.is_file() {
        return Err(refused());
    }
    same_folder(dir, path)?;
    // The pinned folder just showed this entry: if the path no longer shows it, the entry changed, it is not absent.
    let entry = match entry_id(path) {
        Ok(entry) => entry,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(changed()),
        Err(e) => return Err(e),
    };
    pin.meet(entry)?;
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let file = dir.open_with(name, &options)?;
    let meta = file.metadata()?;
    if linked(&meta) || !meta.is_file() {
        return Err(refused());
    }
    if let Some(entry) = entry
        && handle_id(&file)? != entry
    {
        return Err(changed());
    }
    Ok(Some(file))
}

/// [`open_once`], waiting out a scanner's hold: each wait starts the whole inspect-and-open unit again.
fn open_at(dir: &Dir, path: &Path, name: &Path) -> io::Result<Option<cap_std::fs::File>> {
    let mut pin = FirstMet::default();
    busy(|| open_once(dir, path, name, &mut pin))
}

/// One attempt to read the entry's bytes (at most `limit`); `None` when there is no such file.
fn read_once(
    dir: &Dir,
    path: &Path,
    name: &Path,
    limit: usize,
    pin: &mut FirstMet,
) -> io::Result<Option<Vec<u8>>> {
    let Some(file) = open_once(dir, path, name, pin)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other("Browser setup file is too large"));
    }
    Ok(Some(bytes))
}

fn read_at(dir: &Dir, path: &Path, name: &Path, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut pin = FirstMet::default();
    busy(|| read_once(dir, path, name, limit, &mut pin))
}

pub(super) fn plain_file(config: &ChromeControlConfig, path: &Path) -> io::Result<bool> {
    let dir = parent(config, path, false)?;
    Ok(open_at(&dir, path, Path::new(path.file_name().ok_or_else(refused)?))?.is_some())
}

/// Compares binary payloads through the checked parent without the registration JSON size limit.
pub(in crate::chrome_control) fn matches(
    config: &ChromeControlConfig,
    path: &Path,
    expected: &[u8],
) -> io::Result<bool> {
    let dir = parent(config, path, false)?;
    let Some(mut file) = open_at(&dir, path, Path::new(path.file_name().ok_or_else(refused)?))?
    else {
        return Ok(false);
    };
    if file.metadata()?.len() != expected.len() as u64 {
        return Ok(false);
    }
    let mut offset = 0;
    let mut chunk = [0; 8192];
    loop {
        let count = file.read(&mut chunk)?;
        if count == 0 {
            return Ok(offset == expected.len());
        }
        if expected.get(offset..offset + count) != Some(&chunk[..count]) {
            return Ok(false);
        }
        offset += count;
    }
}

pub(super) fn read(config: &ChromeControlConfig, path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_with(config, path, true)
}

/// Passive read-only manifest read that still pins ancestors and refuses links without firing test access hooks.
pub(super) fn read_passive(
    config: &ChromeControlConfig,
    path: &Path,
) -> io::Result<Option<Vec<u8>>> {
    read_with(config, path, false)
}

fn read_with(
    config: &ChromeControlConfig,
    path: &Path,
    record_access: bool,
) -> io::Result<Option<Vec<u8>>> {
    let dir = match parent_with(config, path, false, record_access) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    read_at(
        &dir,
        path,
        Path::new(path.file_name().ok_or_else(refused)?),
        1024 * 1024,
    )
}

/// Rechecks inspected contents immediately before replacement; creation never replaces an existing entry.
pub(in crate::chrome_control) fn write(
    config: &ChromeControlConfig,
    path: &Path,
    before: Option<&[u8]>,
    bytes: &[u8],
) -> io::Result<()> {
    let dir = parent(config, path, true)?;
    let name = Path::new(path.file_name().ok_or_else(refused)?);
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
    let temp = format!(".browser-host-{:032x}.new", u128::from_le_bytes(random));
    let result = (|| {
        let mut file = dir.open_with(&temp, OpenOptions::new().write(true).create_new(true))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // Before EVERY attempt: the destination still holds what was inspected, and is still the file first met.
        let mut pin = FirstMet::default();
        let unchanged = || {
            let limit = before.map_or(1024 * 1024, <[u8]>::len);
            if read_once(&dir, path, name, limit, &mut pin)?.as_deref() != before {
                return Err(refused());
            }
            Ok(())
        };
        if before.is_none() {
            // On Windows a fresh manifest published by hard link and unlink can resist replacement
            // immediately afterward. Publish into the vacant name with one no-replace rename.
            #[cfg(windows)]
            let publish =
                || vw_platform::fs_no_replace::rename(&dir, temp.as_ref(), name.as_os_str());
            #[cfg(not(windows))]
            let publish = || dir.hard_link(&temp, &dir, name);
            retry::replace(cfg!(windows), unchanged, publish, std::thread::sleep)?;
            #[cfg(not(windows))]
            dir.remove_file(&temp)?;
            Ok(())
        } else {
            retry::replace(
                cfg!(windows),
                unchanged,
                || dir.rename(&temp, &dir, name),
                std::thread::sleep,
            )
        }
    })();
    if result.is_err() {
        let _ = dir.remove_file(&temp);
    }
    result
}

/// Removes only an unchanged plain file through its checked parent.
pub(super) fn remove(config: &ChromeControlConfig, path: &Path, expected: &[u8]) -> io::Result<()> {
    remove_with(config, path, expected, || {})
}

/// [`remove`], calling `between` after each check and before the unlink it guards: the seam of the race tests.
fn remove_with(
    config: &ChromeControlConfig,
    path: &Path,
    expected: &[u8],
    mut between: impl FnMut(),
) -> io::Result<()> {
    let dir = match parent(config, path, false) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let name = Path::new(path.file_name().ok_or_else(refused)?);
    // Before EVERY attempt, also after a wait for a scanner: the entry is still the file first met and still holds
    // the expected bytes. Only then is the name removed. A name that was absent at the check removes nothing, as
    // before: a file another installation created there since is not judged by this call, so it is not deleted.
    let mut pin = FirstMet::default();
    let absent = std::cell::Cell::new(false);
    retry::replace(
        cfg!(windows),
        || match read_once(&dir, path, name, expected.len(), &mut pin)? {
            Some(bytes) if bytes != expected => Err(refused()),
            found => {
                absent.set(found.is_none());
                Ok(())
            }
        },
        || {
            between();
            if absent.get() {
                return Ok(());
            }
            dir.remove_file(name)
        },
        std::thread::sleep,
    )
}

/// Operations observed by the permission fixture before reaching the operating system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::chrome_control) enum Access {
    ReadDir,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Traverse,
    CreateDir,
}
#[cfg(test)]
pub(in crate::chrome_control) type AccessCheck =
    std::sync::Arc<dyn Fn(Access, &Path) -> io::Result<()> + Send + Sync>;

// The injected permission boundary can fail; the production no-op keeps the same signature.
#[allow(clippy::unnecessary_wraps)]
pub(in crate::chrome_control) fn access(
    config: &ChromeControlConfig,
    op: Access,
    path: &Path,
) -> io::Result<()> {
    #[cfg(test)]
    if let Some(check) = &config.file_access {
        return check(op, path);
    }
    let _ = (config, op, path);
    Ok(())
}

/// Firefox on macOS reads per-user hosts from `~/Library/Application Support/Mozilla/NativeMessagingHosts`, but
/// Firefox itself keeps its data under `…/Firefox` and never makes the `Mozilla` folder. Create only that folder
/// (owner-only) inside an existing Application Support; an existing entry, link or not, is left to the checked
/// open that follows, which refuses links.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn mozilla_folder(config: &ChromeControlConfig, data: &Path) -> io::Result<()> {
    use rustix::fs::Mode;
    let Some(support) = data
        .parent()
        .filter(|_| data.file_name().is_some_and(|name| name == "Mozilla"))
        .filter(|support| support.ends_with("Library/Application Support"))
    else {
        return Ok(());
    };
    access(config, Access::Traverse, support)?;
    let support = vw_platform::search_directory::open(support)?;
    access(config, Access::CreateDir, data)?;
    match rustix::fs::mkdirat(&support, "Mozilla", Mode::RWXU) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn native_host_parent(
    config: &ChromeControlConfig,
    folder: &Path,
    create: bool,
    record_access: bool,
) -> io::Result<Dir> {
    use rustix::fs::{Mode, OFlags};
    if !folder.is_absolute()
        || folder
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(refused());
    }
    let data = folder.parent().ok_or_else(refused)?;
    // Search-only is essential: a read handle to Chrome itself triggers app-data protection.
    // The kernel rejects links in every ancestor, so mkdirat cannot be redirected elsewhere.
    if create {
        mozilla_folder(config, data)?;
    }
    if record_access {
        access(config, Access::Traverse, data)?;
    }
    let parent = vw_platform::search_directory::open(data).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound
            && let Some(browser) = super::places::browser_of(data)
        {
            return io::Error::new(
                io::ErrorKind::NotFound,
                format!("Open {browser} once, then retry Connect."),
            );
        }
        error
    })?;
    if create {
        if record_access {
            access(config, Access::CreateDir, folder)?;
        }
        match rustix::fs::mkdirat(&parent, "NativeMessagingHosts", Mode::RWXU) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
    }
    if record_access {
        access(config, Access::ReadDir, folder)?;
    }
    let host = rustix::fs::openat(
        &parent,
        "NativeMessagingHosts",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    Ok(Dir::from_std_file(std::fs::File::from(host)))
}
