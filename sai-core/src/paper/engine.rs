mod prices;

use serde::{Deserialize, Serialize};

use crate::{
    errors::{Code, SaiError},
    settings::Settings,
};

use super::journal::PaperPaths;

pub use prices::{TapeWrite, scan as scan_tape};

/// A market mark for fill rules. The on-disk format is `TapeWrite`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PriceWrite {
    pub market: String,
    pub price: f64,
    pub block: u64,
    pub ts: String,
}

pub fn ensure_running(_paths: &PaperPaths, _settings: &Settings) -> Result<(), SaiError> {
    Err(SaiError::new(
        Code::InvalidRequest,
        "Paper engine is not built yet",
    ))
}
