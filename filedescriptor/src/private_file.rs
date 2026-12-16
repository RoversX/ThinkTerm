/// Creates a new file with a protected DACL granting only the current user full access.
pub fn create_private_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::null_mut;
    use winapi::shared::minwindef::{DWORD, FALSE};
    use winapi::shared::sddl::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use winapi::um::fileapi::{
        CreateFileW, GetVolumeInformationByHandleW, SetFileInformationByHandle, CREATE_NEW,
        FILE_DISPOSITION_INFO,
    };
    use winapi::um::handleapi::{CloseHandle, INVALID_HANDLE_VALUE};
    use winapi::um::minwinbase::{FileDispositionInfo, SECURITY_ATTRIBUTES};
    use winapi::um::processthreadsapi::{GetCurrentProcess, OpenProcessToken};
    use winapi::um::securitybaseapi::GetTokenInformation;
    use winapi::um::winbase::LocalFree;
    use winapi::um::winnt::{
        TokenUser, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_PERSISTENT_ACLS, FILE_READ_ATTRIBUTES,
        GENERIC_WRITE, HANDLE, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
    };

    let last_error = || std::io::Error::last_os_error();
    // The user's SID, as text, from the process's token.
    let sid = unsafe {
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
        sid
    };
    let sddl: Vec<u16> = format!("O:{sid}D:P(A;;FA;;;{sid})")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "NUL in file path",
        ));
    }
    wide.push(0);
    unsafe {
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1 as DWORD,
            &mut descriptor,
            null_mut(),
        ) == FALSE
        {
            return Err(last_error());
        }
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as DWORD,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: FALSE,
        };
        let handle = CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE,
            0,
            &mut attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        let create_error = last_error();
        LocalFree(descriptor.cast());
        if handle == INVALID_HANDLE_VALUE {
            return Err(create_error);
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
            std::io::Error::new(
                std::io::ErrorKind::Unsupported,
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
            return Err(std::io::Error::new(
                error.kind(),
                format!("{error}. Could not remove the empty file: {}", last_error()),
            ));
        }
        Err(error)
    }
}
