//! Files and folders that let in the current user alone.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use std::ptr::null_mut;
use winapi::shared::minwindef::{DWORD, FALSE};
use winapi::shared::sddl::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use winapi::shared::winerror::ERROR_SUCCESS;
use winapi::um::accctrl::SE_FILE_OBJECT;
use winapi::um::aclapi::SetNamedSecurityInfoW;
use winapi::um::fileapi::{
    CreateDirectoryW, CreateFileW, GetVolumeInformationByHandleW, SetFileInformationByHandle,
    CREATE_NEW, FILE_DISPOSITION_INFO,
};
use winapi::um::handleapi::{CloseHandle, INVALID_HANDLE_VALUE};
use winapi::um::minwinbase::{FileDispositionInfo, SECURITY_ATTRIBUTES};
use winapi::um::processthreadsapi::{GetCurrentProcess, OpenProcessToken};
use winapi::um::securitybaseapi::{GetSecurityDescriptorDacl, GetTokenInformation};
use winapi::um::winbase::LocalFree;
use winapi::um::winnt::{
    TokenUser, DACL_SECURITY_INFORMATION, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_PERSISTENT_ACLS,
    FILE_READ_ATTRIBUTES, GENERIC_WRITE, HANDLE, PACL, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
};

/// The current user's SID, as text, from the process's token.
fn user_sid() -> io::Result<String> {
    let last_error = io::Error::last_os_error;
    // SAFETY: each call gets pointers to values that live past it, and the token is closed and
    // the text let go of once they were read.
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == FALSE {
            return Err(last_error());
        }
        let mut len: DWORD = 0;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
        // u64s, so that the TOKEN_USER read from it is aligned.
        let mut buffer = vec![0u64; (len as usize + 7) / 8 + 1];
        let read = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as DWORD,
            &mut len,
        );
        let read_error = last_error();
        CloseHandle(token);
        if read == FALSE {
            return Err(read_error);
        }
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == FALSE {
            return Err(last_error());
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(sid)
    }
}

/// What a new file or folder is made with to let in the current user alone: a protected DACL,
/// which takes nothing from the folder it goes in.
struct OwnerAlone(PSECURITY_DESCRIPTOR);

impl OwnerAlone {
    /// `goes_on` says to what is made in a folder it goes on, in SDDL's flags.
    fn new(goes_on: &str) -> io::Result<Self> {
        let sid = user_sid()?;
        let sddl: Vec<u16> = format!("O:{sid}D:P(A;{goes_on};FA;;;{sid})")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: the text ends in a NUL, and both pointers are to values that live past the call.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1 as DWORD,
                &mut descriptor,
                null_mut(),
            )
        };
        match made {
            FALSE => Err(io::Error::last_os_error()),
            _ => Ok(Self(descriptor)),
        }
    }

    /// Good for as long as this is.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as DWORD,
            lpSecurityDescriptor: self.0,
            bInheritHandle: FALSE,
        }
    }
}

impl Drop for OwnerAlone {
    fn drop(&mut self) {
        // SAFETY: it was allocated by the call that made it, for this to let go of.
        unsafe { LocalFree(self.0.cast()) };
    }
}

/// `path` as Windows takes it, a NUL after it.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in file path",
        ));
    }
    wide.push(0);
    Ok(wide)
}

/// Creates a new folder with a protected DACL granting only the current user full access, to it
/// and to all that is made in it. The folder it goes in is to be there.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let owner = OwnerAlone::new("OICI")?;
    let wide = wide(path)?;
    let mut attributes = owner.attributes();
    // SAFETY: the path ends in a NUL, and it and the attributes live past the call.
    match unsafe { CreateDirectoryW(wide.as_ptr(), &mut attributes) } {
        FALSE => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Gives a folder that is there already the protected DACL [`create_private_dir`] makes one with,
/// and what is in it the rights it takes from that.
pub fn make_dir_private(path: &Path) -> io::Result<()> {
    let owner = OwnerAlone::new("OICI")?;
    let mut wide = wide(path)?;
    let (mut present, mut defaulted) = (FALSE, FALSE);
    let mut list: PACL = null_mut();
    // SAFETY: the path ends in a NUL; it, the list, which is a part of `owner`, and what the
    // first call writes to live past both calls.
    let code = unsafe {
        if GetSecurityDescriptorDacl(owner.0, &mut present, &mut list, &mut defaulted) == FALSE {
            return Err(io::Error::last_os_error());
        }
        // To set none would let in everyone.
        if present == FALSE || list.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "no list of rights",
            ));
        }
        SetNamedSecurityInfoW(
            wide.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            list,
            null_mut(),
        )
    };
    match code {
        ERROR_SUCCESS => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// Creates a new file with a protected DACL granting only the current user full access.
pub fn create_private_file(path: &Path) -> io::Result<std::fs::File> {
    let last_error = io::Error::last_os_error;
    let owner = OwnerAlone::new("")?;
    let wide = wide(path)?;
    let mut attributes = owner.attributes();
    // SAFETY: the path ends in a NUL, and it and the attributes live past the call; the handle
    // is good while `file`, which owns it, is.
    unsafe {
        let handle = CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE,
            0,
            &mut attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let file = std::fs::File::from_raw_handle(handle.cast());
        let mut flags = 0;
        let queried = GetVolumeInformationByHandleW(
            handle,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        );
        let error = if queried == FALSE {
            last_error()
        } else if flags & FILE_PERSISTENT_ACLS == 0 {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "the filesystem cannot protect private keys with an ACL",
            )
        } else {
            return Ok(file);
        };
        // Remove the still-empty file by its exclusive handle on close.
        let mut disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        if SetFileInformationByHandle(
            handle,
            FileDispositionInfo,
            (&mut disposition as *mut FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of_val(&disposition) as DWORD,
        ) == FALSE
        {
            return Err(io::Error::new(
                error.kind(),
                format!("{error}. Could not remove the empty file: {}", last_error()),
            ));
        }
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The entries of the list of who may open `path`.
    fn let_in(path: &Path) -> Vec<String> {
        let said = std::process::Command::new("icacls")
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&said.stdout)
            .lines()
            .filter(|line| line.contains(":("))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_private_folder_and_what_is_made_in_it_let_in_one_alone() {
        let dir = std::env::temp_dir().join(format!("filedescriptor-{}", std::process::id()));
        create_private_dir(&dir).unwrap();
        assert_eq!(
            create_private_dir(&dir).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let (plain, inner, private) = (dir.join("plain"), dir.join("inner"), dir.join("private"));
        std::fs::write(&plain, "said").unwrap();
        std::fs::create_dir(&inner).unwrap();
        drop(create_private_file(&private).unwrap());
        let lists: Vec<_> = [&dir, &plain, &inner, &private]
            .map(|path| let_in(path))
            .into();
        let read = std::fs::read_to_string(&plain);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(lists.iter().all(|list| list.len() == 1), "{:?}", lists);
        assert_eq!(read.unwrap(), "said");
    }

    #[test]
    fn a_folder_that_let_in_others_is_closed_to_them_with_what_is_in_it() {
        let dir = std::env::temp_dir().join(format!("filedescriptor-open-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        // Everyone, by its SID: the name is another in each language.
        let opened = std::process::Command::new("icacls")
            .arg(&dir)
            .args(["/grant", "*S-1-1-0:(OI)(CI)R"])
            .output()
            .unwrap();
        assert!(opened.status.success(), "{:?}", opened);
        let (file, inner) = (dir.join("file"), dir.join("inner"));
        std::fs::write(&file, "said").unwrap();
        std::fs::create_dir(&inner).unwrap();
        let before = let_in(&file).len();
        let made = make_dir_private(&dir);
        let lists: Vec<_> = [&dir, &file, &inner].map(|path| let_in(path)).into();
        let read = std::fs::read_to_string(&file);
        std::fs::remove_dir_all(&dir).unwrap();
        made.unwrap();
        assert!(before > 1, "{}", before);
        assert!(lists.iter().all(|list| list.len() == 1), "{:?}", lists);
        assert_eq!(read.unwrap(), "said");
    }
}
