//! Reads the Cut role and numeric version from the held PE's own resources, without MUI lookup.

use std::io::{self, Read, Seek, SeekFrom};

use super::windows::Purpose;

const MAX_RESOURCE_BYTES: u32 = 4 * 1024 * 1024;
const NSIS_MARKER: &[u8] = b"\xef\xbe\xad\xdeNullsoftInst";

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_at(file: &mut (impl Read + Seek), offset: u64, buf: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

struct Section {
    start: u32,
    rva: u32,
    size: u32,
}

fn role_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "The signed file is not the expected ShellX Cut program.",
    )
}

pub(super) fn version(mut file: impl Read + Seek, purpose: Purpose) -> io::Result<[u16; 4]> {
    let mut dos = [0; 64];
    read_at(&mut file, 0, &mut dos)?;
    let pe = u64::from(u32_at(&dos, 0x3c).ok_or_else(role_error)?);
    let mut header = [0; 24];
    read_at(&mut file, pe, &mut header)?;
    if !dos.starts_with(b"MZ") || !header.starts_with(b"PE\0\0") {
        return Err(role_error());
    }
    let machine = u16_at(&header, 4).ok_or_else(role_error)?;
    let sections = usize::from(u16_at(&header, 6).ok_or_else(role_error)?);
    let optional_size = usize::from(u16_at(&header, 20).ok_or_else(role_error)?);
    if !(1..=96).contains(&sections) || !(96..=512).contains(&optional_size) {
        return Err(role_error());
    }
    let mut tables = vec![0; optional_size + sections * 40];
    read_at(&mut file, pe + 24, &mut tables)?;
    let (optional, entries) = tables.split_at(optional_size);
    let directories = match (purpose, machine, u16_at(optional, 0)) {
        (Purpose::Installer, 0x014c, Some(0x10b)) => 96,
        (Purpose::Sidecar, 0x8664, Some(0x20b)) => 112,
        _ => return Err(role_error()),
    };
    let (resource_rva, resource_size, certificate) =
        resource_table(optional, directories).ok_or_else(role_error)?;
    let certificate = u64::from(certificate);
    let header_end = pe + 24 + tables.len() as u64;
    let mut resource = None;
    let mut overlay = header_end;
    for entry in entries.as_chunks::<40>().0 {
        let section = Section {
            rva: u32_at(entry, 12).ok_or_else(role_error)?,
            size: u32_at(entry, 16).ok_or_else(role_error)?,
            start: u32_at(entry, 20).ok_or_else(role_error)?,
        };
        if section.size == 0 {
            continue;
        }
        let start = u64::from(section.start);
        let end = start + u64::from(section.size);
        if start < header_end || end > certificate {
            return Err(role_error());
        }
        overlay = overlay.max(end);
        if let Some(offset) = resource_rva.checked_sub(section.rva)
            && offset <= section.size
            && resource_size <= section.size - offset
            && resource.replace(start + u64::from(offset)).is_some()
        {
            return Err(role_error());
        }
    }
    if purpose == Purpose::Installer {
        // The published x64 installer uses an x86 NSIS stub. The authenticated overlay starts
        // with the NSIS first header; an ordinary signed Cut app is a different role.
        let mut signature = [0; 16];
        if overlay + 20 > certificate {
            return Err(role_error());
        }
        read_at(&mut file, overlay + 4, &mut signature)?;
        if signature != NSIS_MARKER {
            return Err(role_error());
        }
    }
    let mut bytes = vec![0; resource_size as usize];
    read_at(&mut file, resource.ok_or_else(role_error)?, &mut bytes)?;
    let version = version_bytes(&bytes, resource_rva).ok_or_else(role_error)?;
    version_role(version, purpose).ok_or_else(role_error)
}

fn resource_table(optional: &[u8], directories: usize) -> Option<(u32, u32, u32)> {
    let count = u32_at(optional, directories - 4)?;
    let rva = u32_at(optional, directories + 16)?;
    let size = u32_at(optional, directories + 20)?;
    let certificate = u32_at(optional, directories + 32)?;
    (count >= 5 && rva > 0 && (1..=MAX_RESOURCE_BYTES).contains(&size) && certificate > 0)
        .then_some((rva, size, certificate))
}

fn directory(bytes: &[u8], offset: usize) -> Option<impl Iterator<Item = (u32, u32)> + '_> {
    let header = bytes.get(offset..offset.checked_add(16)?)?;
    let named = usize::from(u16_at(header, 12)?);
    let ids = usize::from(u16_at(header, 14)?);
    let start = offset.checked_add(16 + named * 8)?;
    let end = start.checked_add(ids * 8)?;
    Some(
        bytes
            .get(start..end)?
            .as_chunks::<8>()
            .0
            .iter()
            .filter_map(|row| Some((u32_at(row, 0)?, u32_at(row, 4)?))),
    )
}

fn lookup(bytes: &[u8], offset: usize, id: u32) -> Option<u32> {
    let mut matches = directory(bytes, offset)?.filter(|(candidate, _)| *candidate == id);
    let (_, found) = matches.next()?;
    matches.next().is_none().then_some(found)
}

fn subdir(value: u32) -> Option<usize> {
    (value >> 31 == 1).then_some((value & 0x7fff_ffff) as usize)
}

fn version_bytes(bytes: &[u8], base: u32) -> Option<&[u8]> {
    let kind = subdir(lookup(bytes, 0, 16)?)?;
    let names = subdir(lookup(bytes, kind, 1)?)?;
    let mut languages = directory(bytes, names)?;
    let (_, entry) = languages.next()?;
    if languages.next().is_some() || entry >> 31 != 0 {
        return None;
    }
    let entry = entry as usize;
    let offset = u32_at(bytes, entry)?.checked_sub(base)? as usize;
    let size = u32_at(bytes, entry + 4)? as usize;
    bytes.get(offset..offset.checked_add(size)?)
}

struct Block<'a> {
    key: String,
    value: &'a [u8],
    children: &'a [u8],
}

impl<'a> Block<'a> {
    fn parse(bytes: &'a [u8]) -> Option<(Self, usize)> {
        let len = usize::from(u16_at(bytes, 0)?);
        let bytes = bytes.get(..len)?;
        let units = usize::from(u16_at(bytes, 2)?);
        let width = match u16_at(bytes, 4)? {
            0 => 1,
            1 => 2,
            _ => return None,
        };
        let mut end = 6;
        while u16_at(bytes, end)? != 0 {
            end += 2;
        }
        let key = utf16(bytes.get(6..end)?)?;
        let start = (end + 2).next_multiple_of(4).min(len);
        let end = start + units * width;
        let value = bytes.get(start..end)?;
        let children = bytes.get(end.next_multiple_of(4).min(len)..)?;
        Some((
            Self {
                key,
                value,
                children,
            },
            len.next_multiple_of(4),
        ))
    }

    fn each(&self, mut visit: impl FnMut(Self) -> Option<()>) -> Option<()> {
        let mut children = self.children;
        while children.len() >= 6 {
            let (block, stride) = Self::parse(children)?;
            visit(block)?;
            children = &children[stride.min(children.len())..];
        }
        children.iter().all(|byte| *byte == 0).then_some(())
    }
}

fn utf16(bytes: &[u8]) -> Option<String> {
    let (units, tail) = bytes.as_chunks::<2>();
    let text: Result<String, _> =
        char::decode_utf16(units.iter().copied().map(u16::from_le_bytes)).collect();
    tail.is_empty().then_some(text.ok()?)
}

fn version_role(bytes: &[u8], purpose: Purpose) -> Option<[u16; 4]> {
    let (root, _) = Block::parse(bytes)?;
    if root.key != "VS_VERSION_INFO" || u32_at(root.value, 0)? != 0xfeef_04bd {
        return None;
    }
    let mut tables = 0;
    root.each(|child| {
        if child.key == "StringFileInfo" {
            child.each(|table| {
                tables += 1;
                matching_strings(&table, purpose)
            })?;
        }
        Some(())
    })?;
    (tables > 0).then_some([
        u16_at(root.value, 10)?,
        u16_at(root.value, 8)?,
        u16_at(root.value, 14)?,
        u16_at(root.value, 12)?,
    ])
}

fn matching_strings(table: &Block<'_>, purpose: Purpose) -> Option<()> {
    let expected = match purpose {
        Purpose::Installer => [
            ("ProductName", "ShellX Cut"),
            ("FileDescription", "ShellX Cut"),
            ("OriginalFilename", ""),
            ("InternalName", ""),
        ],
        Purpose::Sidecar => [
            ("ProductName", "ShellX Cut"),
            ("OriginalFilename", "cutd.exe"),
            ("InternalName", "cutd"),
            ("FileDescription", ""),
        ],
    };
    let mut found = [false; 4];
    table.each(|field| {
        if let Some(index) = expected.iter().position(|(key, _)| *key == field.key) {
            let value = expected[index].1;
            if value.is_empty() {
                return (purpose == Purpose::Sidecar).then_some(());
            }
            let actual = utf16(field.value)?;
            if found[index] || actual.strip_suffix('\0')? != value {
                return None;
            }
            found[index] = true;
        }
        Some(())
    })?;
    expected
        .iter()
        .zip(found)
        .all(|((_, value), found)| value.is_empty() || found)
        .then_some(())
}
