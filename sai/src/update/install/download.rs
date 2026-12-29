use std::{
    env,
    ffi::OsStr,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use semver::Version;

use crate::update::{release::Releases, smoke, state};

use super::{Change, INSTALL_COMMAND, Result, io, standalone::Standalone};

/// A `sai` binary that the user put on `PATH` themselves.
pub(in crate::update) struct Download {
    launcher: PathBuf,
}

impl Download {
    pub(super) fn new(launcher: PathBuf) -> Self {
        Self { launcher }
    }

    pub(super) fn launcher(&self) -> &Path {
        &self.launcher
    }

    pub(super) fn directory(&self) -> &Path {
        self.launcher.parent().unwrap_or(&self.launcher)
    }

    pub(super) fn lock_path(&self) -> PathBuf {
        self.launcher.with_file_name(state::LAUNCHER_LOCK)
    }

    /// Explain why this copy can't be replaced, before touching the network or disk.
    pub(super) fn check(&self) -> Result<()> {
        let launcher = self.launcher.display();
        if let Some(manager) = package_manager(&self.launcher) {
            return Err(format!(
                "{manager} installed {launcher}. Update sai with {manager}."
            ));
        }
        if self.launcher.file_name() != Some(OsStr::new("sai"))
            || smoke::find_executable(OsStr::new("sai")).is_none()
        {
            return Err(format!(
                "{launcher} is not on your PATH as `sai`. Move it to a directory on your PATH, then run `sai update`."
            ));
        }
        let user = rustix::process::geteuid();
        for path in [self.launcher.as_path(), self.directory()] {
            if fs::metadata(path).map_err(io)?.uid() != user.as_raw() {
                return Err(format!(
                    "Your user does not own {}, so `sai update` cannot replace {launcher}. Remove that copy, then run: {INSTALL_COMMAND}",
                    path.display()
                ));
            }
        }
        // Managed files are private to their owner, so a shared copy would stop
        // working for everyone else.
        if !in_home(&self.launcher) {
            return Err(format!(
                "{launcher} is outside your home directory, where other users may rely on it. To get a copy that updates itself, remove that one, then run: {INSTALL_COMMAND}"
            ));
        }
        Ok(())
    }

    pub(super) async fn change(
        &self,
        releases: &Releases,
        installed: &Version,
        target: &Version,
        background: bool,
        allowed: impl Fn() -> bool,
    ) -> Change {
        // Typing `sai update` replaces any build. A background update must not
        // silently replace one that the user compiled.
        if background {
            match Standalone::is_release(&self.launcher, releases, installed).await {
                Ok(true) => {}
                Ok(false) => {
                    return Change::Unsupported(format!(
                        "{} is not an official release. Run `sai update` to replace it.",
                        self.launcher.display()
                    ));
                }
                Err(reason) => return Change::unchanged(reason, installed),
            }
        }
        if !allowed() {
            return Change::Available;
        }
        match Standalone::adopt(&self.launcher, installed).await {
            Ok(install) => install.change(releases, installed, target, allowed).await,
            Err(reason) => Change::unchanged(reason, installed),
        }
    }
}

fn package_manager(path: &Path) -> Option<&'static str> {
    let path = path.to_string_lossy();
    [
        ("/mise/installs/", "mise"),
        ("/.asdf/installs/", "asdf"),
        ("/Cellar/", "Homebrew"),
        ("/nix/store/", "Nix"),
    ]
    .into_iter()
    .find_map(|(directory, name)| path.contains(directory).then_some(name))
}

fn in_home(path: &Path) -> bool {
    env::var_os("HOME")
        .and_then(|home| fs::canonicalize(home).ok())
        .is_some_and(|home| home.parent().is_some() && path.starts_with(home))
}
