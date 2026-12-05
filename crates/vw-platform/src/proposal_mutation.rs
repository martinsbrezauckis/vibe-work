//! Windows handle-relative mutations for protected file proposals.
//! Uses the NT directory-relative create and rename interfaces and Win32 handle disposition.

#![allow(unsafe_code)]

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::{Component, Path};

use crate::fs_no_replace::{NtCreateFile, ObjectAttributes, UnicodeString};
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt as _};
use windows::Win32::Foundation::{HANDLE, NTSTATUS, RtlNtStatusToDosError};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo,
    SetFileInformationByHandle,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSetInformationFile(
        file: HANDLE,
        status_block: *mut usize,
        information: *const c_void,
        length: u32,
        class: i32,
    ) -> NTSTATUS;
}

fn status_result(status: NTSTATUS) -> io::Result<()> {
    if status.0 >= 0 {
        return Ok(());
    }
    // SAFETY: this conversion takes a status value and does not access caller memory.
    let code = unsafe { RtlNtStatusToDosError(status) };
    Err(io::Error::from_raw_os_error(code.cast_signed()))
}

fn leaf_name(name: &OsStr) -> io::Result<Vec<u16>> {
    let path = Path::new(name);
    let mut components = path.components();
    let wide: Vec<u16> = name.encode_wide().collect();
    if !matches!(components.next(), Some(Component::Normal(part)) if part == name)
        || components.next().is_some()
        || wide.iter().any(|&character| matches!(character, 0 | 58))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected one file name",
        ));
    }
    Ok(wide)
}

/// Creates and opens a new directory relative to the already-open parent.
/// The returned handle denies deletion sharing while the proposal uses it.
///
/// # Errors
/// Returns an error for an occupied name, an invalid leaf, or an OS failure.
pub fn create_directory(parent: &Dir, name: &OsStr) -> io::Result<Dir> {
    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    const FILE_CREATE: u32 = 2;
    const FILE_DIRECTORY_FILE: u32 = 0x01;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    let wide = leaf_name(name)?;
    let length = u16::try_from(wide.len() * 2).map_err(io::Error::other)?;
    let mut name = UnicodeString {
        length,
        maximum_length: length,
        buffer: wide.as_ptr().cast_mut(),
    };
    let mut attributes = ObjectAttributes {
        length: u32::try_from(std::mem::size_of::<ObjectAttributes>()).map_err(io::Error::other)?,
        root: HANDLE(parent.as_raw_handle()),
        name: &raw mut name,
        attributes: OBJ_CASE_INSENSITIVE,
        security: std::ptr::null_mut(),
        qos: std::ptr::null_mut(),
    };
    let mut file = HANDLE::default();
    let mut status_block = [0_usize; 2];
    // SAFETY: the name and attributes refer to live buffers, the root handle is live and the
    // synchronous call initializes the output handle and status block before returning success.
    let status = unsafe {
        NtCreateFile(
            &raw mut file,
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            &raw mut attributes,
            status_block.as_mut_ptr(),
            std::ptr::null(),
            0,
            (FILE_SHARE_READ | FILE_SHARE_WRITE).0,
            FILE_CREATE,
            FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
            std::ptr::null(),
            0,
        )
    };
    status_result(status)?;
    // SAFETY: successful NtCreateFile above gives the caller exclusive ownership of this handle.
    Ok(Dir::from_std_file(unsafe { File::from_raw_handle(file.0) }))
}

/// Exclusively creates a temporary file relative to the held parent with rights to rename or delete it.
///
/// # Errors
/// Returns an error for an occupied name, invalid leaf, or an OS failure.
pub fn create_file(parent: &Dir, name: &OsStr) -> io::Result<File> {
    leaf_name(name)?;
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE).0)
        .share_mode(FILE_SHARE_READ.0)
        .follow(FollowSymlinks::No);
    parent
        .open_with(name, &options)
        .map(cap_std::fs::File::into_std)
}

/// Opens an ordinary leaf for reading and handle deletion, denying concurrent write and delete opens.
///
/// # Errors
/// Returns an error for an invalid leaf, a linked or nonregular entry, or an OS failure.
pub fn open_for_removal(parent: &Dir, name: &OsStr) -> io::Result<File> {
    leaf_name(name)?;
    let mut options = OpenOptions::new();
    options
        .access_mode((FILE_GENERIC_READ | DELETE).0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .follow(FollowSymlinks::No);
    let file = parent.open_with(name, &options)?.into_std();
    let meta = file.metadata()?;
    if !meta.is_file() || crate::link_entry::is_link(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an ordinary file",
        ));
    }
    Ok(file)
}

/// Renames the open source file to one name in the held parent. `replace` allows replacing that name.
///
/// # Errors
/// Returns an error for an invalid leaf, unavailable destination, or an OS failure.
pub fn rename_file(parent: &Dir, source: &File, name: &OsStr, replace: bool) -> io::Result<()> {
    const FILE_RENAME_INFORMATION: i32 = 10;
    let name = leaf_name(name)?;
    let name_bytes = name.len() * 2;
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = (offset + name_bytes).max(std::mem::size_of::<FILE_RENAME_INFO>());
    let length = u32::try_from(size).map_err(io::Error::other)?;
    let name_length = u32::try_from(name_bytes).map_err(io::Error::other)?;
    let mut storage = vec![0_u64; size.div_ceil(std::mem::size_of::<u64>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    let mut status_block = [0_usize; 2];
    // SAFETY: storage is aligned and initialized, with room for the header and complete UTF-16
    // name. Both file handles and the status block remain live throughout this synchronous call.
    let status = unsafe {
        (*info).Anonymous.ReplaceIfExists = replace;
        (*info).RootDirectory = HANDLE(parent.as_raw_handle());
        (*info).FileNameLength = name_length;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast::<u16>(),
            name.len(),
        );
        NtSetInformationFile(
            HANDLE(source.as_raw_handle()),
            status_block.as_mut_ptr(),
            info.cast(),
            length,
            FILE_RENAME_INFORMATION,
        )
    };
    status_result(status)
}

/// Marks the exact opened file for deletion when its handle closes.
///
/// # Errors
/// Returns an OS error when the handle lacks delete access or the entry cannot be removed.
pub fn delete_file(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    let length = u32::try_from(std::mem::size_of_val(&info)).map_err(io::Error::other)?;
    // SAFETY: the handle is live, and the structure and byte length match FileDispositionInfo.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const info).cast(),
            length,
        )
    }
    .map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))
}
