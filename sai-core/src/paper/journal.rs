use std::{io, path::PathBuf};

use super::events::Event;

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
    pub fn new(home: &std::path::Path) -> Self {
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

pub fn read(_paths: &PaperPaths) -> io::Result<Vec<Event>> {
    Ok(Vec::new())
}

pub fn append(_paths: &PaperPaths, _events: &[Event]) -> io::Result<()> {
    Err(io::Error::other("Paper journal is not built yet"))
}
