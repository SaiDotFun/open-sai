use std::{
    fs,
    io::{self, Cursor, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

use semver::Version;

use super::{Change, Releases, Result, smoke};
use crate::update::{RUNNING, release, state};

const MANAGED: &str = ".sai-windows-install";
const BACKUP: &str = ".sai.exe.previous";
const MAX_BINARY: u64 = 96 << 20;
const REPARSE_POINT: u32 = 0x400;

pub(in crate::update) struct Standalone {
    launcher: PathBuf,
}

impl Standalone {
    pub(super) fn discover(executable: &Path) -> Option<Self> {
        let install = Self {
            launcher: executable.to_owned(),
        };
        install.owner().ok()?;
        Some(install)
    }

    pub(super) fn owner(&self) -> Result<()> {
        let regular = |path: &Path| {
            path.symlink_metadata()
                .is_ok_and(|info| info.is_file() && info.file_attributes() & REPARSE_POINT == 0)
        };
        if self
            .launcher
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("sai.exe"))
            && regular(&self.launcher)
            && regular(&self.root().join(MANAGED))
        {
            Ok(())
        } else {
            Err("The Windows Sai launcher is not managed by the installer.".into())
        }
    }

    pub(super) fn launcher(&self) -> &Path {
        &self.launcher
    }

    pub(super) fn root(&self) -> &Path {
        self.launcher
            .parent()
            .expect("managed launcher has a parent")
    }

    pub(super) fn lock_path(&self) -> PathBuf {
        self.root().join(state::LAUNCHER_LOCK)
    }

    pub(super) fn recover_staged_launcher(&self) -> Result<()> {
        self.owner()
    }

    pub(super) fn version(&self) -> Result<Version> {
        release::version(RUNNING).ok_or_else(|| "Invalid installed Sai version.".into())
    }

    pub(super) fn recover(&self) -> Result<Version> {
        self.version()
    }

    pub(super) async fn change(
        &self,
        releases: &Releases,
        installed: &Version,
        target: &Version,
        allowed: impl Fn() -> bool,
    ) -> Change {
        let stage = async {
            let name = release::archive_name(target).ok_or("No Windows archive for this target")?;
            let (asset, _) = releases
                .verified(target, &name)
                .await
                .map_err(|error| error.to_string())?;
            let stage = tempfile::tempdir_in(self.root()).map_err(message)?;
            let binary = stage.path().join("sai.exe");
            extract(&asset, &binary).map_err(message)?;
            let profile = tempfile::tempdir().map_err(message)?;
            smoke::verify(&binary, profile.path(), target, None).await?;
            Ok::<_, String>((stage, binary, profile))
        };
        let (_stage_dir, binary, profile) = match stage.await {
            Ok(staged) => staged,
            Err(error) => return Change::unchanged(error, installed),
        };
        if !allowed() {
            return Change::Available;
        }
        if let Err(error) = self.owner() {
            return Change::unchanged(error, installed);
        }

        match replace_launcher(&binary, &self.launcher, profile.path(), target).await {
            Ok(()) => Change::Updated,
            Err((reason, rolled_back)) => Change::Failed {
                reason,
                rolled_back,
            },
        }
    }
}

// The caller holds the launcher lock and checks ownership of any existing file.
pub(in crate::update) async fn install_windows_launcher(
    launcher: &Path,
    uv_prefix: Option<&Path>,
    home: &Path,
) -> Result<()> {
    let root = launcher
        .parent()
        .filter(|path| launcher.is_absolute() && path.is_dir())
        .ok_or("The launcher needs an existing absolute directory")?;
    if !launcher
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("sai.exe"))
    {
        return Err("The Windows launcher must be named sai.exe".into());
    }
    let stage = tempfile::tempdir_in(root).map_err(message)?;
    let binary = stage.path().join("sai.exe");
    fs::copy(std::env::current_exe().map_err(message)?, &binary).map_err(message)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&binary)
        .and_then(|file| file.sync_all())
        .map_err(message)?;
    let profile = tempfile::tempdir().map_err(message)?;
    let version = release::version(RUNNING).ok_or("Invalid Sai version")?;
    smoke::verify(&binary, profile.path(), &version, None).await?;

    sai_core::storage::Storage::new(home)
        .restrict_session_files()
        .map_err(message)?;
    // uv uninstall and upgrade read the receipt under this same tool-directory lock.
    let _uv_lock = if let Some(prefix) = uv_prefix {
        let tools = prefix
            .parent()
            .filter(|_| prefix.is_absolute() && prefix.ends_with("sai-cli"))
            .ok_or("Invalid uv tool directory")?;
        Some(
            state::lock(&tools.join(".lock"), Duration::from_secs(30))
                .await
                .map_err(message)?
                .ok_or("The uv tool directory is busy")?,
        )
    } else {
        None
    };
    let marker = root.join(MANAGED);
    if let Some(prefix) = uv_prefix
        && launcher.is_file()
        && !marker.is_file()
    {
        let source = fs::read(prefix.join("Scripts/sai.exe")).map_err(message)?;
        if source != fs::read(launcher).map_err(message)? {
            return Err("The public launcher changed before migration".into());
        }
    }
    let receipt = uv_prefix
        .map(|prefix| retire_receipt_entry(prefix, launcher))
        .transpose()?
        .flatten();
    let new_marker = match fs::File::create_new(&marker) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => {
            restore_receipt(receipt)?;
            return Err(message(error));
        }
    };
    match replace_launcher(&binary, launcher, profile.path(), &version).await {
        Ok(()) => Ok(()),
        Err((error, rolled_back)) => {
            if rolled_back || binary.exists() {
                restore_receipt(receipt)?;
            }
            if new_marker {
                let _ = fs::remove_file(marker);
            }
            Err(error)
        }
    }
}

fn write_receipt(path: &Path, contents: &str) -> Result<()> {
    let parent = path.parent().ok_or("Missing uv receipt directory")?;
    let mut staged = sai_core::files::private_tempfile(parent, ".uv-receipt-").map_err(message)?;
    staged.write_all(contents.as_bytes()).map_err(message)?;
    staged.as_file().sync_all().map_err(message)?;
    staged.persist(path).map_err(|error| message(error.error))?;
    Ok(())
}

fn retire_receipt_entry(prefix: &Path, launcher: &Path) -> Result<Option<(PathBuf, String)>> {
    let path = prefix.join("uv-receipt.toml");
    let original = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(message(error)),
    };
    let mut receipt = original
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| error.to_string())?;
    let entries = receipt
        .get_mut("tool")
        .and_then(|tool| tool.get_mut("entrypoints"))
        .and_then(toml_edit::Item::as_array_mut)
        .ok_or("The uv receipt has no entrypoint list")?;
    let parent = launcher
        .parent()
        .expect("launcher has a parent")
        .canonicalize()
        .map_err(message)?;
    let mut stale = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let path = entry
            .as_inline_table()
            .and_then(|entry| entry.get("install-path"))
            .and_then(toml_edit::Value::as_str)
            .map(Path::new)
            .ok_or("The uv receipt has an invalid entrypoint")?;
        // A receipt can include other executables. Retire only Sai's public path.
        if path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("sai.exe"))
            && path
                .parent()
                .and_then(|path| path.canonicalize().ok())
                .as_ref()
                == Some(&parent)
        {
            stale.push(index);
        }
    }
    if stale.is_empty() {
        return Ok(None);
    }
    for index in stale.into_iter().rev() {
        entries.remove(index);
    }
    write_receipt(&path, &receipt.to_string())?;
    Ok(Some((path, original)))
}

fn restore_receipt(receipt: Option<(PathBuf, String)>) -> Result<()> {
    if let Some((path, original)) = receipt {
        write_receipt(&path, &original)?;
    }
    Ok(())
}

async fn replace_launcher(
    binary: &Path,
    launcher: &Path,
    profile: &Path,
    version: &Version,
) -> std::result::Result<(), (String, bool)> {
    let backup = launcher.with_file_name(BACKUP);
    let had_launcher = match launcher.symlink_metadata() {
        Ok(info) if info.is_file() && info.file_attributes() & REPARSE_POINT == 0 => true,
        Ok(_) => {
            return Err(("The launcher is not a regular file".into(), false));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err((message(error), false)),
    };
    // Windows keeps the running image open. Move it aside and retain it until
    // the next update, when the preceding process will normally have exited.
    if had_launcher {
        fs::rename(launcher, &backup).map_err(|error| (message(error), false))?;
    }
    let changed = async {
        fs::rename(binary, launcher).map_err(message)?;
        smoke::verify(launcher, profile, version, None).await
    }
    .await;
    if let Err(reason) = changed {
        if had_launcher {
            return Err(match fs::rename(&backup, launcher) {
                Ok(()) => (reason, true),
                Err(error) => (
                    format!(
                        "{reason}. Restore {} to {}: {error}",
                        backup.display(),
                        launcher.display()
                    ),
                    false,
                ),
            });
        }
        let _ = fs::remove_file(launcher);
        return Err((reason, false));
    }
    Ok(())
}

fn message(error: io::Error) -> String {
    error.to_string()
}

fn extract(asset: &[u8], destination: &Path) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(asset))?;
    if archive.len() != 1 {
        return Err(io::Error::other(
            "The Windows archive must contain one sai.exe",
        ));
    }
    let mut entry = archive.by_index(0)?;
    if entry.name()? != "sai.exe"
        || !entry.is_file()
        || entry.is_symlink()
        || !(1..=MAX_BINARY).contains(&entry.size())
    {
        return Err(io::Error::other(
            "The Windows archive has an invalid sai.exe entry",
        ));
    }
    let mut file = fs::File::create_new(destination)?;
    let size = entry.size();
    let copied = io::copy(&mut io::Read::take(&mut entry, MAX_BINARY + 1), &mut file)?;
    if copied != size {
        return Err(io::Error::other(
            "The Windows executable has an invalid length",
        ));
    }
    file.sync_all()
}
