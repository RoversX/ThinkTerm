//! Open a chat file below a local volume or a share authorized by reach().
//! Resolving a link just to check its destination could already sign in to
//! another server. Ask Windows to stop at the first reparse point instead.

use ntapi::ntioapi::{NtOpenFile, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT};
use ntapi::ntrtl::RtlNtStatusToDosError;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;
use winapi::shared::ntdef::{
    OBJECT_ATTRIBUTES, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, UNICODE_STRING,
};
use winapi::um::fileapi::QueryDosDeviceW;
use winapi::um::winbase::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
use winapi::um::winnt::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
};

/// A drive letter can itself be a network mapping. Inspect the local DOS
/// device namespace before attempting any filesystem operation on it.
fn local_drive(letter: u8) -> bool {
    let name = [u16::from(letter), b':' as u16, 0];
    let mut buffer = [0u16; 1024];
    // SAFETY: name is NUL-terminated and the size is in UTF-16 units.
    let count = unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    let first = buffer[..count as usize]
        .split(|&c| c == 0)
        .next()
        .unwrap_or_default();
    let device = String::from_utf16_lossy(first);
    [
        r"\Device\HarddiskVolume",
        r"\Device\CdRom",
        r"\Device\Floppy",
    ]
    .iter()
    .any(|prefix| {
        device
            .strip_prefix(prefix)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

pub(super) fn open(path: &Path, read: bool) -> io::Result<File> {
    let denied = || io::Error::from(ErrorKind::PermissionDenied);
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(denied());
    };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) if local_drive(letter) => {}
        Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {} // authorized in reach()
        _ => return Err(denied()),
    }
    let mut relative = PathBuf::new();
    for part in parts {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => relative.push(name),
            Component::ParentDir if relative.pop() => {}
            _ => return Err(denied()),
        }
    }
    // Only the root uses a Win32 path. All subsequent lookup is relative
    // to this handle, under OBJ_DONT_REPARSE, including the parent folders.
    let mut root = PathBuf::from(prefix.as_os_str());
    root.push(r"\");
    let directory = OpenOptions::new()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root)?;
    if directory.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied());
    }
    if relative.as_os_str().is_empty() {
        return Ok(directory);
    }
    if !relative.is_relative() || relative.has_root() {
        return Err(denied());
    }
    let mut wide: Vec<_> = relative.as_os_str().encode_wide().collect();
    if wide.contains(&0) || wide.contains(&(b':' as u16)) {
        return Err(denied());
    }
    let length = u16::try_from(wide.len() * 2).map_err(|_| denied())?;
    let mut name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide.as_mut_ptr(),
    };
    let mut attributes = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: directory.as_raw_handle().cast(),
        ObjectName: &mut name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: null_mut(),
        SecurityQualityOfService: null_mut(),
    };
    let mut handle = null_mut();
    let mut status = std::mem::MaybeUninit::uninit();
    let access = FILE_READ_ATTRIBUTES | SYNCHRONIZE | if read { FILE_READ_DATA } else { 0 };
    // SAFETY: directory, attributes and the counted name live through the
    // synchronous open. A successful call gives File ownership of the handle.
    let file = unsafe {
        let result = NtOpenFile(
            &mut handle,
            access,
            &mut attributes,
            status.as_mut_ptr(),
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
        );
        if result < 0 {
            return Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(result) as i32
            ));
        }
        if handle.is_null() {
            return Err(denied());
        }
        File::from_raw_handle(handle.cast())
    };
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied());
    }
    Ok(file)
}
