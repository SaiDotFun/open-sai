use std::path::Path;

use crate::{errors::SaiError, keeper::is_evm_address};

pub fn resolve(_home: &Path, requested: Option<&str>) -> Result<String, SaiError> {
    match requested {
        None | Some("local") => Ok("local".into()),
        Some(addr) if is_evm_address(addr) => Ok(addr.to_ascii_lowercase()),
        Some(_) => Err(SaiError::usage("Expected an EVM address or local for --as.")),
    }
}
