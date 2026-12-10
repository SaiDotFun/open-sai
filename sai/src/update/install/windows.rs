use std::{
    fs,
    io::{self, Cursor},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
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
pub(in crate::update) async fn install_windows_launcher(launcher: &Path) -> Result<()> {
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

    let marker = root.join(MANAGED);
    let new_marker = match fs::File::create_new(&marker) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(message(error)),
    };
    match replace_launcher(&binary, launcher, profile.path(), &version).await {
        Ok(()) => Ok(()),
        Err((error, _)) => {
            if new_marker {
                let _ = fs::remove_file(marker);
            }
            Err(error)
        }
    }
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
    if entry.name() != "sai.exe"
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
