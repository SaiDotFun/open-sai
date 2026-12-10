use std::{
    ffi::{OsStr, c_void},
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
    sync::OnceLock,
};

use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED,
        SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    },
    Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileAttributeTagInfo, GetFileInformationByHandleEx, READ_CONTROL,
        WRITE_DAC, WRITE_OWNER,
    },
    System::{
        SystemServices::IO_REPARSE_TAG_MOUNT_POINT,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: Win32 allocated this pointer with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<_> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    wide.push(0);
    Ok(wide)
}

fn user_sid() -> io::Result<String> {
    static SID: OnceLock<String> = OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid.clone());
    }
    let mut token = null_mut();
    // SAFETY: The out pointer and resulting handle are valid for their documented lifetimes.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut size = 0;
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size) };
    if (size as usize) < size_of::<TOKEN_USER>() {
        return Err(io::Error::last_os_error());
    }
    let mut data = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    let mut sid = null_mut();
    // SAFETY: data is aligned for TOKEN_USER and is sized by GetTokenInformation.
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            size,
            &mut size,
        ) == 0
            || ConvertSidToStringSidW((*data.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut sid) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    let _sid = Local(sid.cast());
    // SAFETY: ConvertSidToStringSidW returned a NUL-terminated UTF-16 SID.
    let sid = unsafe {
        let length = (0..).find(|&i| *sid.add(i) == 0).unwrap();
        String::from_utf16_lossy(std::slice::from_raw_parts(sid, length))
    };
    let _ = SID.set(sid.clone());
    Ok(sid)
}

fn owner_only(directory: bool) -> io::Result<Local> {
    let sid = user_sid()?;
    let inherit = if directory { "OICI" } else { "" };
    let sddl = wide(OsStr::new(&format!("O:{sid}D:P(A;{inherit};FA;;;{sid})")))?;
    let mut descriptor = null_mut();
    // SAFETY: sddl is NUL-terminated and descriptor receives the allocation.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Local(descriptor))
}

fn create(path: &Path, access: u32, descriptor: &Local) -> io::Result<File> {
    let path = wide(std::path::absolute(path)?.as_os_str())?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: Both pointers remain valid during the call. The returned handle belongs to File.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_handle(handle) })
    }
}

fn existing(path: &Path, access: u32, flags: u32) -> io::Result<File> {
    let file = File::options()
        .access_mode(access)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | flags)
        .open(path)?;
    let info = file.metadata()?;
    if info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || if flags == FILE_FLAG_BACKUP_SEMANTICS {
            !info.is_dir()
        } else {
            !info.is_file()
        }
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

fn restrict(path: &Path, access: u32, directory: bool, descriptor: &Local) -> io::Result<File> {
    let flags = if directory {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        0
    };
    let access = access | READ_CONTROL | WRITE_DAC;
    let mut file = existing(path, access, flags)?;
    let mut current = null_mut();
    let mut current_owner = null_mut();
    // SAFETY: file and descriptor remain live while their handles and pointers are used.
    unsafe {
        let code = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut current_owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut current,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let _current = Local(current);
        let mut owner = null_mut();
        let mut dacl = null_mut();
        let mut present = 0;
        let mut defaulted = 0;
        if GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted) == 0
            || GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) == 0
        {
            return Err(io::Error::last_os_error());
        }
        if current_owner.is_null() || owner.is_null() || dacl.is_null() || present == 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut mask = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        if EqualSid(current_owner, owner) == 0 {
            file = existing(path, access | WRITE_OWNER, flags)?;
            mask |= OWNER_SECURITY_INFORMATION;
        } else {
            owner = null_mut();
        }
        let code = SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            mask,
            owner,
            null_mut(),
            dacl,
            null_mut(),
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
    }
    Ok(file)
}

pub fn create_private(path: &Path) -> io::Result<File> {
    create(
        path,
        GENERIC_READ | GENERIC_WRITE | WRITE_DAC,
        &owner_only(false)?,
    )
}

pub fn read_private(path: &Path) -> io::Result<File> {
    restrict(path, GENERIC_READ, false, &owner_only(false)?)
}

pub fn open_private(path: &Path, append: bool) -> io::Result<File> {
    let access = GENERIC_READ
        | if append {
            FILE_APPEND_DATA
        } else {
            GENERIC_WRITE
        };
    let descriptor = owner_only(false)?;
    match create(path, access, &descriptor) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            restrict(path, access, false, &descriptor)
        }
        result => result,
    }
}

pub fn restrict_directory(path: &Path) -> io::Result<()> {
    restrict(path, FILE_READ_ATTRIBUTES, true, &owner_only(true)?).map(drop)
}

/// Carry forward a file's DACL and inheritance setting before publishing a replacement.
pub fn copy_dacl(source: &Path, destination: &File) -> io::Result<()> {
    let source = existing(source, READ_CONTROL, 0)?;
    let mut descriptor = null_mut();
    let mut dacl = null_mut();
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: The handles remain live throughout. The DACL belongs to the returned descriptor.
    unsafe {
        let code = GetSecurityInfo(
            source.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let descriptor = Local(descriptor);
        if GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) == 0 {
            return Err(io::Error::last_os_error());
        }
        let inheritance = if control & SE_DACL_PROTECTED != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        let code = SetSecurityInfo(
            destination.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | inheritance,
            null_mut(),
            null_mut(),
            dacl,
            null_mut(),
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
    }
    Ok(())
}

/// Recognize only a directory junction at the profile root.
pub fn is_junction(path: &Path) -> bool {
    let Ok(file) = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return false;
    };
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: info has the size and alignment required by FileAttributeTagInfo.
    let found = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    found != 0 && info.ReparseTag == IO_REPARSE_TAG_MOUNT_POINT && path.is_dir()
}
