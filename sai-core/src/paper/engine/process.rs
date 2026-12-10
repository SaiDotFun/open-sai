use std::{
    fs::{File, TryLockError},
    io::{self, BufReader, Write},
    process::{self, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
use rustix::{
    fs::{FlockOperation, fcntl_lock},
    io::Errno,
    process::{FlockType, Pid, Signal, fcntl_getlk, kill_process},
};
use serde::{Deserialize, Serialize};

use super::{PaperPaths, engine_error, journal, timestamp};
use crate::{errors::SaiError, paths as managed_paths, settings::Settings};

const POLL: Duration = Duration::from_millis(50);
const PROCESS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub pid: u32,
    pub version: String,
    pub started_at: String,
    pub heartbeat_at: String,
    pub last_write_block: Option<u64>,
    pub last_write_at: Option<String>,
    pub markets_watched: Vec<String>,
    pub open_orders: usize,
    pub open_positions: usize,
}

impl EngineStatus {
    pub(super) fn new(now: DateTime<Utc>, previous: Option<&Self>) -> Self {
        Self {
            pid: process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
            started_at: timestamp(now),
            heartbeat_at: timestamp(now),
            last_write_block: previous.and_then(|status| status.last_write_block),
            last_write_at: previous.and_then(|status| status.last_write_at.clone()),
            markets_watched: Vec::new(),
            open_orders: 0,
            open_positions: 0,
        }
    }

    pub(super) fn save(&self, paths: &PaperPaths) -> io::Result<()> {
        let mut file = crate::files::private_tempfile(&paths.engine, ".status-")?;
        serde_json::to_writer(&mut file, self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&paths.engine_status)?;
        Ok(())
    }
}

pub fn read_status(paths: &PaperPaths) -> io::Result<Option<EngineStatus>> {
    journal::open_if_present(&paths.engine_status)?
        .map(|file| serde_json::from_reader(BufReader::new(file)).map_err(Into::into))
        .transpose()
}

pub(super) fn try_lock(paths: &PaperPaths) -> io::Result<Option<File>> {
    managed_paths::managed(&paths.root)?;
    managed_paths::managed(&paths.engine)?;
    let file = journal::open_lock(&paths.engine_lock)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub fn is_running(paths: &PaperPaths) -> io::Result<bool> {
    Ok(try_lock(paths)?.is_none())
}

#[cfg(unix)]
fn owner_path(paths: &PaperPaths) -> PathBuf {
    paths.engine.join("owner.lock")
}

pub(super) struct EngineLock {
    // flock and POSIX locks can conflict on the same inode on macOS.
    #[cfg(unix)]
    _owner: File,
    _engine: File,
}

pub(super) fn register_owner(paths: &PaperPaths, engine: File) -> io::Result<EngineLock> {
    #[cfg(unix)]
    let owner = {
        let owner = journal::open_lock(&owner_path(paths))?;
        fcntl_lock(&owner, FlockOperation::NonBlockingLockExclusive)?;
        owner
    };
    #[cfg(windows)]
    drop(journal::open_lock(&stop_path(paths))?);
    Ok(EngineLock {
        #[cfg(unix)]
        _owner: owner,
        _engine: engine,
    })
}

#[cfg(unix)]
fn owner(file: &File) -> io::Result<Option<Pid>> {
    Ok(fcntl_getlk(file, &FlockType::WriteLock.into())?
        .and_then(|lock| lock.pid)
        .filter(|pid| pid.as_raw_pid() > 0))
}

#[cfg(unix)]
pub fn stop(paths: &PaperPaths) -> io::Result<()> {
    let Some(file) = journal::open_if_present(&paths.engine_lock)? else {
        return Ok(());
    };
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    let (identity, pid) = loop {
        if let Some(identity) = journal::open_if_present(&owner_path(paths))?
            && let Some(pid) = owner(&identity)?
        {
            break (identity, pid);
        }
        // An engine can be between taking flock and registering its PID.
        match file.try_lock_shared() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "paper engine owner unavailable",
            ));
        }
        thread::sleep(POLL);
    };
    #[cfg(target_os = "linux")]
    let pidfd = match rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()) {
        Ok(fd) => Some(fd),
        Err(Errno::SRCH) => return Ok(()),
        Err(Errno::NOSYS) => None,
        Err(error) => return Err(error.into()),
    };
    let send = |signal| -> io::Result<()> {
        if owner(&identity)? != Some(pid) {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        let result = if let Some(fd) = &pidfd {
            rustix::process::pidfd_send_signal(fd, signal)
        } else {
            kill_process(pid, signal)
        };
        #[cfg(not(target_os = "linux"))]
        let result = kill_process(pid, signal);
        match result {
            Ok(()) | Err(Errno::SRCH) => Ok(()),
            Err(error) => Err(error.into()),
        }
    };

    send(Signal::TERM)?;
    let graceful = (Instant::now() + Duration::from_secs(2)).min(deadline);
    let mut forced = false;
    while owner(&identity)? == Some(pid) {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "paper engine did not exit",
            ));
        }
        if !forced && Instant::now() >= graceful {
            // A synchronous journal wait can prevent the engine from handling TERM.
            send(Signal::KILL)?;
            forced = true;
        }
        thread::sleep(POLL);
    }
    Ok(())
}

#[cfg(windows)]
fn stop_path(paths: &PaperPaths) -> std::path::PathBuf {
    paths.engine.join("stop.lock")
}

#[cfg(windows)]
pub(super) fn stop_requested(paths: &PaperPaths) -> io::Result<bool> {
    let file = journal::open_lock(&stop_path(paths))?;
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(windows)]
pub fn stop(paths: &PaperPaths) -> io::Result<()> {
    if !is_running(paths)? {
        return Ok(());
    }
    // The engine observes this lock on its next tick. A crashed stopper
    // releases its request automatically.
    let request = journal::open_lock(&stop_path(paths))?;
    match request.try_lock() {
        Ok(()) | Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    while is_running(paths)? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "paper engine did not exit",
            ));
        }
        thread::sleep(POLL);
    }
    Ok(())
}

pub fn ensure_running(paths: &PaperPaths, settings: &Settings) -> Result<(), SaiError> {
    start(paths, settings).map_err(engine_error)
}

fn start(paths: &PaperPaths, settings: &Settings) -> io::Result<()> {
    if is_running(paths)? {
        return Ok(());
    }
    let output = journal::open_log(&paths.engine_log)?;
    let home = paths
        .root
        .parent()
        .ok_or_else(|| io::Error::other("missing SAI_HOME"))?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["--as", "local", "paper", "engine", "run"])
        .env("SAI_HOME", home)
        .env("SAI_ENDPOINT", settings.endpoint())
        .env("SAI_WS_ENDPOINT", settings.ws_endpoint())
        .env("SAI_LCD_ENDPOINT", settings.lcd_endpoint())
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output);
    detach(&mut command);
    let mut child = command.spawn()?;

    let deadline = Instant::now() + PROCESS_TIMEOUT;
    let result = loop {
        if let Some(exit) = child.try_wait()? {
            if exit.success() && is_running(paths)? {
                return Ok(());
            }
            return Err(io::Error::other(
                "paper engine exited during startup. See paper engine logs",
            ));
        }
        if is_running(paths)? && read_status(paths)?.is_some_and(|status| status.pid == child.id())
        {
            break Ok(());
        }
        if Instant::now() >= deadline {
            break Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "paper engine did not report startup. See paper engine logs",
            ));
        }
        thread::sleep(POLL);
    };
    // A long-lived caller such as MCP can outlive its engine.
    thread::Builder::new().spawn(move || child.wait())?;
    result
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    // SAFETY: setsid is the only operation in the child before exec.
    unsafe {
        command.pre_exec(|| rustix::process::setsid().map(drop).map_err(Into::into));
    }
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x00000008;
    command.creation_flags(DETACHED_PROCESS);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_lock_is_exclusive_per_home() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let paths = PaperPaths::new(home.path());
        let lock = try_lock(&paths).unwrap().unwrap();
        assert!(is_running(&paths).unwrap());
        assert!(!is_running(&PaperPaths::new(other.path())).unwrap());
        drop(lock);
        assert!(!is_running(&paths).unwrap());
    }

    #[test]
    fn status_survives_the_lock_holder() {
        let home = tempfile::tempdir().unwrap();
        let paths = PaperPaths::new(home.path());
        assert!(read_status(&paths).unwrap().is_none());
        let lock = try_lock(&paths).unwrap().unwrap();
        let now = Utc::now();
        let mut status = EngineStatus::new(now, None);
        status.last_write_block = Some(51_881_883);
        status.last_write_at = Some(timestamp(now));
        status.markets_watched = vec!["BTC".into(), "ETH".into()];
        status.open_orders = 1;
        status.save(&paths).unwrap();

        drop(lock);
        assert!(!is_running(&paths).unwrap());
        let stored = read_status(&paths).unwrap().unwrap();
        assert_eq!(stored.pid, process::id());
        assert_eq!(stored.heartbeat_at, timestamp(now));
        assert_eq!(stored.last_write_block, status.last_write_block);
        assert_eq!(stored.last_write_at, Some(timestamp(now)));
        assert_eq!(stored.markets_watched, status.markets_watched);
        assert_eq!(stored.open_orders, 1);
        assert_eq!(stored.open_positions, 0);
    }
}
