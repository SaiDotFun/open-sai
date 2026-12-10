use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, BufReader, Write},
    process::{self, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{PaperPaths, engine_error, timestamp};
use crate::{errors::SaiError, settings::Settings};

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
            last_write_block: previous
                .and_then(|status| status.last_write_block),
            last_write_at: previous
                .and_then(|status| status.last_write_at.clone()),
            markets_watched: Vec::new(),
            open_orders: 0,
            open_positions: 0,
        }
    }

    pub(super) fn save(&self, paths: &PaperPaths) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&paths.engine)?;
        serde_json::to_writer(&mut file, self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&paths.engine_status)?;
        Ok(())
    }
}

pub fn read_status(paths: &PaperPaths) -> io::Result<Option<EngineStatus>> {
    match File::open(&paths.engine_status) {
        Ok(file) => Ok(Some(serde_json::from_reader(BufReader::new(file))?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn try_lock(paths: &PaperPaths) -> io::Result<Option<File>> {
    fs::create_dir_all(&paths.engine)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&paths.engine_lock)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub fn is_running(paths: &PaperPaths) -> io::Result<bool> {
    Ok(try_lock(paths)?.is_none())
}

/// A stop request writes to the engine's lock file. Only the current lock
/// holder acts on it, so stopping an engine never signals a reused PID.
pub fn stop(paths: &PaperPaths) -> io::Result<()> {
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    while is_running(paths)? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "paper engine did not exit",
            ));
        }
        OpenOptions::new()
            .append(true)
            .open(&paths.engine_lock)?
            .write_all(b"\n")?;
        thread::sleep(POLL);
    }
    Ok(())
}

pub fn ensure_running(
    paths: &PaperPaths,
    settings: &Settings,
) -> Result<(), SaiError> {
    start(paths, settings).map_err(engine_error)
}

fn start(paths: &PaperPaths, settings: &Settings) -> io::Result<()> {
    if is_running(paths)? {
        return Ok(());
    }
    let output = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.engine_log)?;
    let home = paths
        .root
        .parent()
        .ok_or_else(|| io::Error::other("missing SAI_HOME"))?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["paper", "engine", "run"])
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
        if is_running(paths)?
            && read_status(paths)?.is_some_and(|status| status.pid == child.id())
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
        command.pre_exec(|| {
            rustix::process::setsid().map(drop).map_err(Into::into)
        });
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
