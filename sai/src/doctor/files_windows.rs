use std::{
    fs::{File, Metadata, OpenOptions},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};

use sai_core::settings::Environment;
use serde_json::Value;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    GetFileInformationByHandle,
};

use super::Check;

pub(super) const SYMLINK_FIX: &str = "Replace the reparse point with a real file or directory";

fn reparse(info: &Metadata) -> bool {
    info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub(super) fn trader_links(home: &Path, files: &[&str]) -> Vec<PathBuf> {
    let root = home.join("trader");
    if home.symlink_metadata().is_ok_and(|info| reparse(&info))
        && !sai_core::files::windows::is_junction(home)
    {
        return vec![home.to_owned()];
    }
    if root.symlink_metadata().is_ok_and(|info| reparse(&info)) {
        return vec![root];
    }
    files
        .iter()
        .map(|name| root.join(name))
        .filter(|path| path.symlink_metadata().is_ok_and(|info| reparse(&info)))
        .collect()
}

pub(super) fn path_list(paths: &[PathBuf], separator: &str) -> String {
    paths
        .iter()
        .map(|path| path.to_string_lossy())
        .collect::<Vec<_>>()
        .join(separator)
}

pub(super) fn verify_profile_directory(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(info) if info.is_dir() && !reparse(&info) => Ok(()),
        Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidData, SYMLINK_FIX)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) fn verify_profile_owner(home: &Path) -> io::Result<()> {
    if !sai_core::files::windows::is_junction(home) {
        verify_profile_directory(home)?;
    }
    verify_profile_directory(&home.join("trader"))
}

pub(super) fn home_check(home: &Path, _fix: bool) -> Check {
    if verify_profile_owner(home).is_err() {
        return Check::new("home", "fail", "Sai profile directory is inaccessible")
            .fix(SYMLINK_FIX);
    }
    Check::new("home", "pass", "Sai profile paths are usable")
}

pub(super) fn logs_check(env: &Environment, _fix: bool, (on, _keep_days): (bool, Value)) -> Check {
    if !on {
        return Check::new("logs", "skipped", "Logging is disabled");
    }
    if verify_profile_directory(&env.home.join("logs")).is_err() {
        return Check::new("logs", "fail", "Sai log directory is inaccessible").fix(SYMLINK_FIX);
    }
    Check::new("logs", "pass", "Sai log directory is usable")
}

pub(super) fn open_regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || reparse(&info) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

pub(super) fn file_information(path: &Path) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let file = open_regular(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The file owns the handle until this synchronous call returns.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}
