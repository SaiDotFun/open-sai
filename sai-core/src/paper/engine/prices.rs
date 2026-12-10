use std::{
    fs::File,
    io::{self, BufRead, BufReader},
};

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

/// A Keeper oracle write as stored on disk, partitioned by UTC receipt date.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TapeWrite {
    pub token: u64,
    pub symbol: String,
    pub price: f64,
    pub block: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub block_ts: Option<DateTime<FixedOffset>>,
    pub seen_at: DateTime<FixedOffset>,
}

impl TapeWrite {
    pub fn at_least_as_recent_as(&self, last: &Self) -> bool {
        self.block
            .cmp(&last.block)
            .then_with(|| match (self.block_ts, last.block_ts) {
                (Some(current), Some(previous)) => current.cmp(&previous),
                _ => self.seen_at.cmp(&last.seen_at),
            })
            .is_ge()
    }
}

/// Read complete lines and return the byte offset after the last one.
pub fn scan(file: File, mut write: impl FnMut(TapeWrite)) -> io::Result<u64> {
    let mut reader = BufReader::new(file);
    let mut offset = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let len = reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Ok(offset);
        }
        write(serde_json::from_slice(&line)?);
        offset += len as u64;
    }
}
