#[cfg_attr(windows, path = "install/windows.rs")]
mod standalone;
#[cfg(unix)]
mod uv;

use std::ffi::OsStr;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

use semver::Version;
use serde::Serialize;

#[cfg(unix)]
use super::state;
use super::{release::Releases, smoke};

#[cfg(windows)]
pub(super) use standalone::install_windows_launcher;

pub(super) type Result<T> = std::result::Result<T, String>;

pub(super) enum Install {
    Standalone(standalone::Standalone),
    #[cfg(unix)]
    Uv(uv::Uv),
    Other(PathBuf, &'static str),
}

#[derive(Serialize)]
pub(super) struct InstallReport<'a> {
    kind: &'static str,
    prefix: std::borrow::Cow<'a, str>,
    url: Option<&'static str>,
    commit: Option<&'static str>,
    requested: Option<&'static str>,
}

pub(super) enum Change {
    Updated,
    Available,
    #[cfg(unix)]
    Unsupported(String),
    Failed {
        reason: String,
        rolled_back: bool,
    },
}

pub(crate) fn mcp_repair_launcher(
    executable: &Path,
    _profile: &Path,
    runs_executable: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    // macOS can report the public symlink as the current executable.
    let executable = executable.canonicalize().ok()?;
    if let Some(install) = standalone::Standalone::discover(&executable) {
        install.owner().ok()?;
        return runs_executable(install.launcher()).then(|| install.launcher().to_owned());
    }
    #[cfg(unix)]
    return uv::Uv::shim_launcher(&executable, _profile);
    #[cfg(windows)]
    None
}

impl Change {
    fn unchanged(reason: impl Into<String>, installed: &Version) -> Self {
        Self::Failed {
            reason: format!("{}. sai {installed} is unchanged.", reason.into()),
            rolled_back: false,
        }
    }
}

impl Install {
    pub(super) fn discover(_home: &Path, _web_base: &str) -> Self {
        let bin = env::current_exe()
            .and_then(fs::canonicalize)
            .unwrap_or_default();
        if let Some(install) = standalone::Standalone::discover(&bin) {
            return Self::Standalone(install);
        }
        #[cfg(unix)]
        if let Some(install) = uv::Uv::discover(&bin, _home, _web_base) {
            return Self::Uv(install);
        }
        #[cfg(unix)]
        return uv::unmanaged(&bin, _home, _web_base).map_or_else(
            || Self::Other(bin.parent().unwrap_or(&bin).to_owned(), "other"),
            |(prefix, kind)| Self::Other(prefix, kind),
        );
        #[cfg(windows)]
        Self::Other(bin.parent().unwrap_or(&bin).to_owned(), "other")
    }

    pub(super) async fn discover_recovery(_web_base: &str) -> Result<Self> {
        #[cfg(unix)]
        return uv::Uv::discover_recovery(_web_base).await.map(Self::Uv);
        #[cfg(windows)]
        Err("No pending uv installation needs recovery.".into())
    }

    pub(super) fn require_pending_uv_recovery(&self) -> Result<()> {
        match self {
            #[cfg(unix)]
            Self::Uv(install) => install.require_pending(),
            _ => Err("No pending uv installation needs recovery.".into()),
        }
    }

    pub(super) fn report(&self) -> InstallReport<'_> {
        let (kind, prefix) = match self {
            Self::Standalone(install) => ("standalone", install.root()),
            #[cfg(unix)]
            Self::Uv(install) => (install.kind(), install.prefix()),
            Self::Other(prefix, kind) => (*kind, prefix.as_path()),
        };
        InstallReport {
            kind,
            prefix: prefix.to_string_lossy(),
            url: None,
            commit: None,
            requested: None,
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        self.report().kind
    }

    pub(super) fn launcher(&self) -> Option<&Path> {
        match self {
            Self::Standalone(install) => Some(install.launcher()),
            #[cfg(unix)]
            Self::Uv(install) => Some(install.launcher()),
            Self::Other(..) => None,
        }
    }

    pub(super) fn lock_path(&self) -> Option<PathBuf> {
        match self {
            Self::Standalone(install) => Some(install.lock_path()),
            #[cfg(unix)]
            Self::Uv(install) => Some(install.lock_path()),
            Self::Other(..) => None,
        }
    }

    pub(super) fn uv_launcher_lock_path(&self) -> Option<PathBuf> {
        match self {
            #[cfg(unix)]
            Self::Uv(install) => Some(install.launcher().with_file_name(state::LAUNCHER_LOCK)),
            _ => None,
        }
    }

    pub(super) fn recover_staged_launcher(&self) -> Result<()> {
        match self {
            Self::Standalone(install) => install.recover_staged_launcher(),
            _ => Ok(()),
        }
    }

    pub(super) fn owner(&self, _recover: bool) -> Result<()> {
        let Some(launcher) = self.launcher() else {
            return Err(
                "This launcher is managed outside sai. Use its installer to update.".into(),
            );
        };
        let pending = match self {
            #[cfg(unix)]
            Self::Uv(install) => install.authorized(_recover)?,
            _ => false,
        };
        // When a recorded launcher is missing, PATH may fall through to
        // another install. The pending record limits which path can be restored.
        let missing = pending
            && launcher
                .metadata()
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound);
        if !missing
            && let Some(on_path) = smoke::find_executable(OsStr::new("sai"))
            && launcher_path(&on_path).as_deref() != Some(launcher)
        {
            return Err(format!(
                "PATH launches {}, which shadows {}.",
                on_path.display(),
                launcher.display()
            ));
        }
        match self {
            Self::Standalone(install) => install.owner(),
            #[cfg(unix)]
            Self::Uv(install) => install.owner(pending),
            Self::Other(..) => unreachable!(),
        }
    }

    pub(super) fn version_without_recovery(&self) -> Result<Version> {
        match self {
            Self::Standalone(install) => install.version(),
            #[cfg(unix)]
            Self::Uv(install) => Ok(install.version()),
            Self::Other(..) => unreachable!(),
        }
    }

    pub(super) async fn recover_and_version(
        &self,
        _home: &Path,
        allowed: impl Fn() -> bool,
    ) -> Result<Version> {
        match self {
            Self::Standalone(install) if allowed() => install.recover(),
            Self::Standalone(install) => install.version(),
            #[cfg(unix)]
            Self::Uv(install) => install.recover(_home, allowed).await,
            Self::Other(..) => unreachable!(),
        }
    }

    pub(super) async fn change(
        &self,
        releases: &Releases,
        installed: &Version,
        target: &Version,
        _profile: &Path,
        allowed: impl Fn() -> bool,
    ) -> Change {
        match self {
            Self::Standalone(install) => install.change(releases, installed, target, allowed).await,
            #[cfg(unix)]
            Self::Uv(install) => {
                install
                    .change(releases, installed, target, _profile, allowed)
                    .await
            }
            Self::Other(..) => unreachable!(),
        }
    }
}

fn launcher_path(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?.canonicalize().ok()?;
    Some(parent.join(path.file_name()?))
}

#[cfg(unix)]
fn io(error: std::io::Error) -> String {
    error.to_string()
}

#[cfg(unix)]
fn remove_record(path: &Path) -> Result<()> {
    fs::remove_file(path).map_err(io)?;
    state::sync_dir(path.parent().expect("install record has a parent")).map_err(io)
}
