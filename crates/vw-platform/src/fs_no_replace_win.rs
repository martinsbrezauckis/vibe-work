//! Windows handle-bound no-replace rename and handle-disposition delete operations.
//!
//! Depends on: `windows` Win32/NT file APIs, `cap_std::fs::Dir`, `final_path`. Called by: `fs_no_replace`.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt as _};
use windows::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, HANDLE, NTSTATUS,
    RtlNtStatusToDosError,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_DISPOSITION_INFO_EX_FLAGS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES, FileBasicInfo,
    FileDispositionInfo, FileDispositionInfoEx, GetFileInformationByHandle,
    SetFileInformationByHandle,
};

/// File identity and metadata snapshot for re-verifying a Windows held entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryStat {
    volume: u64,
    index: u64,
    nlink: u64,
    size: u64,
    change_time: i64,
    symlink: bool,
}

impl EntryStat {
    /// Identifies the symlink itself in this no-follow metadata snapshot.
    #[must_use]
    pub fn symlink_identity(self) -> Option<(u64, u64)> {
        self.symlink.then_some((self.volume, self.index))
    }
}

#[repr(C)]
pub(crate) struct UnicodeString {
    pub(crate) length: u16,
    pub(crate) maximum_length: u16,
    pub(crate) buffer: *mut u16,
}

#[repr(C)]
pub(crate) struct ObjectAttributes {
    pub(crate) length: u32,
    pub(crate) root: HANDLE,
    pub(crate) name: *mut UnicodeString,
    pub(crate) attributes: u32,
    pub(crate) security: *mut std::ffi::c_void,
    pub(crate) qos: *mut std::ffi::c_void,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    pub(crate) fn NtCreateFile(
        handle: *mut HANDLE,
        access: u32,
        attributes: *mut ObjectAttributes,
        status: *mut usize,
        allocation: *const i64,
        file_attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const std::ffi::c_void,
        ea_len: u32,
    ) -> NTSTATUS;

    fn NtSetInformationFile(
        file: HANDLE,
        status_block: *mut usize,
        information: *const std::ffi::c_void,
        length: u32,
        class: i32,
    ) -> NTSTATUS;
}

pub(super) fn rename(dir: &Dir, from: &OsStr, to: &OsStr) -> io::Result<()> {
    let source = open_relative(dir, from, 0x0011_0000, 7)?;
    rename_handle(dir, &source, to)
}

pub(super) fn rename_handle(dir: &Dir, source: &File, to: &OsStr) -> io::Result<()> {
    let name: Vec<u16> = to.encode_wide().collect();
    let name_bytes = name
        .len()
        .checked_mul(2)
        .ok_or_else(|| io::Error::other("file name too long"))?;
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = offset
        .checked_add(name_bytes)
        .and_then(|n| n.checked_add(2))
        .ok_or_else(|| io::Error::other("file name too long"))?
        .max(std::mem::size_of::<FILE_RENAME_INFO>());
    let size_u32 = u32::try_from(size).map_err(|_| io::Error::other("file name too long"))?;
    let mut storage = vec![0_u64; size.div_ceil(std::mem::size_of::<u64>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: storage is aligned, zero-initialized, and large enough for the fixed header and UTF-16 name.
    // Both handles stay open for the duration of the call; ReplaceIfExists remains false.
    unsafe {
        (*info).RootDirectory = HANDLE(dir.as_raw_handle());
        (*info).FileNameLength =
            u32::try_from(name_bytes).map_err(|_| io::Error::other("file name too long"))?;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            name.len(),
        );
        let mut status_block = [0_usize; 2];
        let status = NtSetInformationFile(
            HANDLE(source.as_raw_handle()),
            status_block.as_mut_ptr(),
            info.cast(),
            size_u32,
            10,
        );
        if status.0 >= 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(status).cast_signed(),
            ))
        }
    }
}

pub(super) fn delete_handle(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(
            FILE_DISPOSITION_FLAG_DELETE.0
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
        ),
    };
    // SAFETY: the file owns this live handle; info is initialized for FileDispositionInfoEx and its exact size is passed.
    let res = unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfoEx,
            (&raw const info).cast(),
            u32::try_from(std::mem::size_of_val(&info)).map_err(io::Error::other)?,
        )
    }
    .map_err(|error| win32_error(&error));
    match res {
        Ok(()) => Ok(()),
        Err(error) if unsupported(&error) => delete_legacy(file),
        Err(error) => Err(error),
    }
}

fn delete_legacy(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if meta.permissions().readonly() {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file owns this live handle and info is a writable buffer of the required type.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &raw mut info) }
            .map_err(|error| win32_error(&error))?;
        if info.nNumberOfLinks != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot delete a read-only file with multiple hard links",
            ));
        }
        let attributes = info.dwFileAttributes & !FILE_ATTRIBUTE_READONLY.0;
        let info = FILE_BASIC_INFO {
            FileAttributes: if attributes == 0 {
                FILE_ATTRIBUTE_NORMAL.0
            } else {
                attributes
            },
            ..FILE_BASIC_INFO::default()
        };
        // SAFETY: the live handle has FILE_WRITE_ATTRIBUTES; zero timestamps leave them unchanged.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileBasicInfo,
                (&raw const info).cast(),
                u32::try_from(std::mem::size_of_val(&info)).map_err(io::Error::other)?,
            )
        }
        .map_err(|error| win32_error(&error))?;
    }
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the live handle has DELETE access; info and its size match FileDispositionInfo.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const info).cast(),
            u32::try_from(std::mem::size_of_val(&info)).map_err(io::Error::other)?,
        )
    }
    .map_err(|error| win32_error(&error))
}

pub(super) fn stat_handle(file: &File) -> io::Result<EntryStat> {
    let (id, nlink) = crate::final_path::identity(file)?;
    let (volume, index) = id.components();
    let metadata = file.metadata()?;
    let change_time = crate::final_path::change_time(file)?;
    Ok(EntryStat {
        volume,
        index,
        nlink,
        size: metadata.len(),
        change_time,
        symlink: metadata.file_type().is_symlink(),
    })
}

pub(super) fn stat_entry(dir: &Dir, name: &OsStr) -> io::Result<EntryStat> {
    // 0x0010_0080 = SYNCHRONIZE | FILE_READ_ATTRIBUTES; share 7 permits inspection alongside our held handle.
    let file = open_relative(dir, name, 0x0010_0080, 7)?;
    stat_handle(&file)
}

pub(super) fn open_held_file(dir: &Dir, name: &OsStr) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .access_mode((FILE_GENERIC_READ | DELETE | FILE_WRITE_ATTRIBUTES).0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .follow(FollowSymlinks::No);
    dir.open_with(name, &options)
        .map(cap_std::fs::File::into_std)
}

pub(super) fn verify_entry_matches(
    dir: &Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    name: &OsStr,
) -> io::Result<()> {
    if let Some(file) = handle
        && stat_handle(file)? != *expected
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "held file handle metadata changed",
        ));
    }
    if stat_entry(dir, name)? != *expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "held directory entry changed",
        ));
    }
    Ok(())
}

pub(super) fn place_verified(
    dir: &Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    from: &OsStr,
    to: &OsStr,
) -> io::Result<()> {
    verify_entry_matches(dir, handle, expected, from)?;
    if let Some(file) = handle {
        return rename_handle(dir, file, to);
    }
    let opened = open_relative(dir, from, 0x0011_0080, 7)?;
    if stat_handle(&opened)? != *expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "held directory entry changed",
        ));
    }
    rename_handle(dir, &opened, to)
}

pub(super) fn unlink_verified(
    dir: &Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    name: &OsStr,
) -> io::Result<()> {
    verify_entry_matches(dir, handle, expected, name)?;
    if let Some(file) = handle {
        return delete_handle(file);
    }
    let opened = open_relative(
        dir,
        name,
        (DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES).0,
        7,
    )?;
    if stat_handle(&opened)? != *expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "held directory entry changed",
        ));
    }
    delete_handle(&opened)
}

fn open_relative(dir: &Dir, name: &OsStr, access: u32, share: u32) -> io::Result<File> {
    nt_open_entry(dir, name, access, share, 1, 0x0020_0020, 0)
}

/// Opens or exclusively creates one entry directly under an already opened parent.
fn nt_open_entry(
    dir: &Dir,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
    attributes: u32,
) -> io::Result<File> {
    let mut components = std::path::Path::new(name).components();
    if !matches!(components.next(), Some(std::path::Component::Normal(_)))
        || components.next().is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected one file name",
        ));
    }
    let mut utf16: Vec<u16> = name.encode_wide().collect();
    let bytes = u16::try_from(
        utf16
            .len()
            .checked_mul(2)
            .ok_or_else(|| io::Error::other("file name too long"))?,
    )
    .map_err(|_| io::Error::other("file name too long"))?;
    let mut unicode = UnicodeString {
        length: bytes,
        maximum_length: bytes,
        buffer: utf16.as_mut_ptr(),
    };
    let mut object_attributes = ObjectAttributes {
        length: u32::try_from(std::mem::size_of::<ObjectAttributes>())
            .map_err(|_| io::Error::other("invalid attributes"))?,
        root: HANDLE(dir.as_raw_handle()),
        name: &raw mut unicode,
        attributes: 0x40,
        security: std::ptr::null_mut(),
        qos: std::ptr::null_mut(),
    };
    let mut raw = HANDLE(std::ptr::null_mut());
    let mut status_block = [0_usize; 2];
    // SAFETY: parent handle, relative UTF-16 name, object attributes and status block stay live.
    let status = unsafe {
        NtCreateFile(
            &raw mut raw,
            access,
            &raw mut object_attributes,
            status_block.as_mut_ptr(),
            std::ptr::null(),
            attributes,
            share,
            disposition,
            options,
            std::ptr::null(),
            0,
        )
    };
    if status.0 < 0 {
        // SAFETY: translating an NT status has no pointer arguments.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) }.cast_signed(),
        ));
    }
    // SAFETY: successful NtCreateFile returns an owned live handle.
    Ok(unsafe { File::from_raw_handle(raw.0) })
}

fn win32_error(error: &windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0 & 0xffff)
}

/// Native Windows symbolic-link creation failed and the new placeholder could not be removed.
#[derive(Debug)]
pub struct LinkCleanupFailure;

impl std::fmt::Display for LinkCleanupFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("link placeholder could not be removed")
    }
}

impl std::error::Error for LinkCleanupFailure {}

/// Creates a Windows symbolic link under an open parent and returns the live link entry handle.
pub(super) fn create_link(
    dir: &Dir,
    name: &OsStr,
    target: &std::path::Path,
    directory: bool,
) -> io::Result<File> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            handle: HANDLE,
            code: u32,
            input: *const c_void,
            input_len: u32,
            output: *mut c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }

    let data = link_reparse_data(target)?;
    let len = u32::try_from(data.len()).map_err(io::Error::other)?;
    // FILE_CREATE and FILE_OPEN_REPARSE_POINT create one new entry without following or replacing another.
    // Share reads only while this handle owns the temporary entry, preventing rename or replacement.
    let options = 0x0020_0020 | if directory { 1 } else { 0x40 };
    let attributes = if directory { 0x10 } else { 0x80 };
    let file = nt_open_entry(
        dir,
        name,
        0x4011_0080,
        FILE_SHARE_READ.0,
        2,
        options,
        attributes,
    )?;
    let mut returned = 0_u32;
    // SAFETY: the live link entry handle and reparse input remain valid through this synchronous call.
    let ok = unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            0x0009_00A4, // FSCTL_SET_REPARSE_POINT
            data.as_ptr().cast(),
            len,
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        if delete_handle(&file).is_err() {
            return Err(io::Error::other(LinkCleanupFailure));
        }
        return Err(error);
    }
    Ok(file)
}

fn link_reparse_data(target: &std::path::Path) -> io::Result<Vec<u8>> {
    use std::path::{Component, Prefix};

    let text = target.as_os_str().to_string_lossy().replace('/', "\\");
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "unsupported link target");
    let (substitute, flags) = match target.components().next() {
        Some(Component::Prefix(prefix)) if target.is_absolute() => {
            let path = match prefix.kind() {
                Prefix::Disk(_) => format!(r"\??\{text}"),
                Prefix::UNC(_, _) => format!(r"\??\UNC\{}", &text[2..]),
                Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _) => {
                    format!(r"\??\{}", &text[4..])
                }
                _ => return Err(invalid()),
            };
            (path, 0_u32)
        }
        Some(Component::Normal(_) | Component::CurDir | Component::ParentDir) => (text.clone(), 1),
        _ => return Err(invalid()),
    };
    if text.contains('\0') {
        return Err(invalid());
    }
    let sub: Vec<u16> = substitute.encode_utf16().collect();
    let print: Vec<u16> = text.encode_utf16().collect();
    let too_long = || io::Error::new(io::ErrorKind::InvalidInput, "link target too long");
    let sub_len = u16::try_from(sub.len().saturating_mul(2)).map_err(|_| too_long())?;
    let print_len = u16::try_from(print.len().saturating_mul(2)).map_err(|_| too_long())?;
    let data_len = 16 + usize::from(sub_len) + usize::from(print_len);
    if data_len + 8 > 16 * 1024 {
        return Err(too_long());
    }
    let data_len = u16::try_from(data_len).map_err(|_| too_long())?;
    let mut data = Vec::with_capacity(8 + usize::from(data_len));
    data.extend_from_slice(&0xA000_000C_u32.to_le_bytes()); // IO_REPARSE_TAG_SYMLINK
    data.extend_from_slice(&data_len.to_le_bytes());
    data.extend_from_slice(&0_u16.to_le_bytes());
    data.extend_from_slice(&0_u16.to_le_bytes());
    data.extend_from_slice(&sub_len.to_le_bytes());
    data.extend_from_slice(&(sub_len + 2).to_le_bytes());
    data.extend_from_slice(&print_len.to_le_bytes());
    data.extend_from_slice(&flags.to_le_bytes());
    for unit in sub.into_iter().chain([0]).chain(print).chain([0]) {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(data)
}

fn unsupported(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        [
            ERROR_INVALID_FUNCTION,
            ERROR_INVALID_PARAMETER,
            ERROR_NOT_SUPPORTED,
        ]
        .iter()
        .any(|unsupported| i32::try_from(unsupported.0).ok() == Some(code))
    })
}
