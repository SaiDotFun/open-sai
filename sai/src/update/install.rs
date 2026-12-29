#[cfg(unix)]
mod download;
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
use super::running;
#[cfg(unix)]
use super::state;
use super::{release::Releases, smoke};

#[cfg(windows)]
pub(super) use standalone::install_windows_launcher;

pub(super) type Result<T> = std::result::Result<T, String>;

#[cfg(unix)]
pub(super) const INSTALL_COMMAND: &str = "curl -fsSL https://raw.githubusercontent.com/SaiDotFun/open-sai/main/scripts/install.py | python3 - --native";
#[cfg(unix)]
pub(super) const OTHER_GUIDANCE: &str =
    "Another tool installed this sai. Update it with that tool, such as pip or uv.";
#[cfg(windows)]
pub(super) const OTHER_GUIDANCE: &str = "This sai.exe cannot update itself. Download the latest release and replace it: https://github.com/SaiDotFun/open-sai#install-or-update";

pub(super) enum Install {
    Standalone(standalone::Standalone),
    #[cfg(unix)]
    Download(download::Download),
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
        return match uv::unmanaged(&bin, _home, _web_base) {
            Some((prefix, kind)) => Self::Other(prefix, kind),
            None => Self::Download(download::Download::new(bin)),
        };
        #[cfg(windows)]
        Self::Other(bin.parent().unwrap_or(&bin).to_owned(), "other")
    }

    /// The managed install that replaced this download while it waited for the lock.
    #[cfg(unix)]
    pub(super) fn converted(&self) -> Option<Self> {
        match self {
            Self::Download(install) => {
                standalone::Standalone::at(install.launcher()).map(Self::Standalone)
            }
            _ => None,
        }
    }

    /// Whether this is an official release. Only a binary that the user placed
    /// needs a comparison, since `sai` verified every other one.
    pub(super) async fn is_release(
        &self,
        _releases: &Releases,
        _version: &Version,
    ) -> Result<bool> {
        #[cfg(unix)]
        {
            let copy = match self {
                Self::Download(install) => Some(install.launcher().to_owned()),
                Self::Standalone(install) => install.unverified_copy(),
                _ => None,
            };
            if let Some(copy) = copy {
                return standalone::Standalone::is_release(&copy, _releases, _version).await;
            }
        }
        Ok(true)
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
            Self::Download(install) => ("other", install.directory()),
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

    /// Whether updates come from the native archive instead of the Python wheel.
    pub(super) fn uses_archive(&self) -> bool {
        match self {
            Self::Standalone(_) => true,
            #[cfg(unix)]
            Self::Download(_) => self.owner(false).is_ok(),
            _ => false,
        }
    }

    pub(super) fn launcher(&self) -> Option<&Path> {
        match self {
            Self::Standalone(install) => Some(install.launcher()),
            #[cfg(unix)]
            Self::Download(install) => Some(install.launcher()),
            #[cfg(unix)]
            Self::Uv(install) => Some(install.launcher()),
            Self::Other(..) => None,
        }
    }

    pub(super) fn lock_path(&self) -> Option<PathBuf> {
        match self {
            Self::Standalone(install) => Some(install.lock_path()),
            #[cfg(unix)]
            Self::Download(install) => Some(install.lock_path()),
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
            return Err(OTHER_GUIDANCE.into());
        };
        #[cfg(unix)]
        if let Self::Download(install) = self {
            install.check()?;
        }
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
            Self::Download(_) => Ok(()),
            #[cfg(unix)]
            Self::Uv(install) => install.owner(pending),
            Self::Other(..) => unreachable!(),
        }
    }

    pub(super) fn version_without_recovery(&self) -> Result<Version> {
        match self {
            Self::Standalone(install) => install.version(),
            #[cfg(unix)]
            Self::Download(_) => Ok(running()),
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
            Self::Download(_) => Ok(running()),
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
        background: bool,
        allowed: impl Fn() -> bool,
    ) -> Change {
        // Typing `sai update` replaces any build. A background update only replaces
        // a confirmed release, never one that the user may have compiled.
        if background && !matches!(self.is_release(releases, installed).await, Ok(true)) {
            return Change::Available;
        }
        match self {
            Self::Standalone(install) => install.change(releases, installed, target, allowed).await,
            #[cfg(unix)]
            Self::Download(install) => {
                install
                    .change(releases, installed, target, background, allowed)
                    .await
            }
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
