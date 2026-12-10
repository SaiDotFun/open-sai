use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

#[cfg(unix)]
use rustix::fs::{Mode, OFlags, open};
use serde::Serialize;

use super::events::{self, Event, EventKind, VERSION};
use crate::{paths, settings::repr};

#[derive(Clone, Debug)]
pub struct PaperPaths {
    pub root: PathBuf,
    pub journal: PathBuf,
    pub journal_lock: PathBuf,
    pub prices: PathBuf,
    pub engine: PathBuf,
    pub engine_lock: PathBuf,
    pub engine_status: PathBuf,
    pub engine_log: PathBuf,
}

impl PaperPaths {
    pub fn new(home: &Path) -> Self {
        let root = home.join("paper");
        let engine = root.join("engine");
        Self {
            journal: root.join("journal.jsonl"),
            journal_lock: root.join("journal.lock"),
            prices: root.join("prices"),
            engine_lock: engine.join("engine.lock"),
            engine_status: engine.join("status.json"),
            engine_log: engine.join("engine.log"),
            root,
            engine,
        }
    }
}

pub fn read(paths: &PaperPaths) -> io::Result<Vec<Event>> {
    // The first writer creates the lock before opening the journal.
    let Some(file) = open_if_present(&paths.journal)? else {
        return Ok(Vec::new());
    };
    let lock = open_if_present(&paths.journal_lock)?;
    if let Some(lock) = &lock {
        lock.lock_shared()?;
    }
    Ok(read_lines(&file)?.0)
}

pub fn append(paths: &PaperPaths, events: &[Event]) -> io::Result<()> {
    update(paths, |_| Ok((events.to_vec(), ())))
}

/// Hold the journal lock from the state read through validation and append.
pub fn update<T>(
    paths: &PaperPaths,
    change: impl FnOnce(&[Event]) -> io::Result<(Vec<Event>, T)>,
) -> io::Result<T> {
    paths::managed_durable(&paths.root)?;
    let lock = open_lock(&paths.journal_lock)?;
    lock.lock()?;

    let existing = open_if_present(&paths.journal)?;
    let (events, complete_len) = existing
        .as_ref()
        .map(read_lines)
        .transpose()?
        .unwrap_or_default();
    let (new_events, result) = change(&events)?;
    if new_events.is_empty() {
        return Ok(result);
    }

    let mut bytes = Vec::new();
    let batch_size = new_events.len();
    for (index, event) in new_events.iter().enumerate() {
        if event.v != VERSION || matches!(event.kind, EventKind::Unknown) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot append an unsupported event",
            ));
        }
        let start = bytes.len();
        if index == 0 && batch_size > 1 {
            #[derive(Serialize)]
            struct BatchHead<'a> {
                #[serde(flatten)]
                event: &'a Event,
                #[serde(rename = "batchSize")]
                size: usize,
            }
            serde_json::to_writer(
                &mut bytes,
                &BatchHead {
                    event,
                    size: batch_size,
                },
            )?;
        } else {
            serde_json::to_writer(&mut bytes, event)?;
        }
        events::decode(&bytes[start..], |_| {})?;
        bytes.push(b'\n');
    }

    let mut file = open_for_append(&paths.journal)?;
    if file.metadata()?.len() != complete_len {
        // Discard any trailing line or batch that was never committed.
        file.set_len(complete_len)?;
    }
    seek_append(&mut file)?;
    let written = file
        .write(&bytes)
        .and_then(|len| {
            if len != bytes.len() {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short paper journal append",
                ));
            }
            file.sync_all()
        })
        .and_then(|()| {
            if complete_len == 0 {
                paths::sync_parent(&paths.journal)?;
                paths::sync_parent(&paths.root)?;
                // The log thread can create the profile before the journal opens it.
                if let Some(profile) = paths
                    .root
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                {
                    paths::sync_parent(profile)?;
                }
            }
            Ok(())
        });
    if let Err(error) = written {
        file.set_len(complete_len)?;
        file.sync_all()?;
        return Err(error);
    }
    Ok(result)
}

pub(super) fn open_lock(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    return open_file(path, OFlags::RDWR | OFlags::CREATE);
    #[cfg(windows)]
    return open_windows(path, true, false);
}

pub(super) fn open_for_append(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    return open_file(path, OFlags::RDWR | OFlags::APPEND | OFlags::CREATE);
    #[cfg(windows)]
    // Windows append-only handles cannot truncate a torn write.
    return open_windows(path, true, false);
}

pub(super) fn seek_append(_file: &mut File) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::io::{Seek, SeekFrom};
        _file.seek(SeekFrom::End(0))?;
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn open_log(path: &Path) -> io::Result<File> {
    open_windows(path, true, true)
}

#[cfg(unix)]
pub(super) use open_for_append as open_log;

#[cfg(windows)]
fn open_windows(path: &Path, writable: bool, append: bool) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const REPARSE_POINT: u32 = 0x400;

    // Windows inherits the profile directory's ACL when creating a file.
    let file = File::options()
        .read(true)
        .write(writable && !append)
        .append(append)
        .create(writable)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
fn open_file(path: &Path, flags: OFlags) -> io::Result<File> {
    let file = File::from(open(
        path,
        flags | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::RUSR | Mode::WUSR,
    )?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

pub(super) fn open_if_present(path: &Path) -> io::Result<Option<File>> {
    #[cfg(unix)]
    let opened = open_file(path, OFlags::RDONLY);
    #[cfg(windows)]
    let opened = open_windows(path, false, false);
    match opened {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_lines(file: &File) -> io::Result<(Vec<Event>, u64)> {
    let mut reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut bytes = Vec::new();
    let mut complete_len = 0;
    let mut offset = 0;
    let mut committed_events = 0;
    let mut remaining = 0;
    let mut line = 0;
    loop {
        bytes.clear();
        let len = reader.read_until(b'\n', &mut bytes)?;
        if bytes.last() != Some(&b'\n') {
            events.truncate(committed_events);
            return Ok((events, complete_len));
        }
        offset += len as u64;
        line += 1;
        let (event, batch_size) = events::decode(&bytes, |kind| {
            eprintln!(
                "Warning: skipping unknown paper journal event {} on line {line}.",
                repr(kind)
            );
        })
        .map_err(|error| {
            io::Error::new(io::ErrorKind::InvalidData, format!("line {line}: {error}"))
        })?;
        if let Some(event) = event {
            events.push(event);
        }
        if let Some(size) = batch_size {
            if remaining != 0 || size < 2 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("line {line}: invalid paper journal batch size"),
                ));
            }
            remaining = size;
        }
        remaining = remaining.saturating_sub(1);
        if remaining == 0 {
            complete_len = offset;
            committed_events = events.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, thread, time::Duration};

    use crate::paper::events::{Origin, RunSource};

    use super::*;

    #[test]
    fn reader_waits_for_first_append_to_commit_or_roll_back() {
        let home = tempfile::tempdir().unwrap();
        let paths = PaperPaths::new(home.path());
        paths::managed_durable(&paths.root).unwrap();
        let lock = open_for_append(&paths.journal_lock).unwrap();
        lock.lock().unwrap();
        let mut file = open_for_append(&paths.journal).unwrap();
        let event = Event::new(
            "local",
            "run",
            Origin::Cli,
            EventKind::RunStarted {
                capital_usd: 10000.0,
                relay_delay_blocks: 2,
                source: RunSource::Init,
            },
        );
        serde_json::to_writer(&mut file, &event).unwrap();
        file.write_all(b"\n").unwrap();

        let (result, received) = mpsc::channel();
        let reader = thread::spawn(move || result.send(read(&paths)).unwrap());
        let before_rollback = received.recv_timeout(Duration::from_millis(50));
        file.set_len(0).unwrap();
        file.sync_all().unwrap();
        drop(lock);
        reader.join().unwrap();
        assert!(matches!(
            before_rollback,
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(received.recv().unwrap().unwrap().is_empty());
    }
}
