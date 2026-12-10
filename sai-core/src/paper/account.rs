use std::path::Path;

use crate::{
    errors::{Code, SaiError},
    keeper::is_evm_address,
    storage::Storage,
};

pub fn resolve(home: &Path, requested: Option<&str>) -> Result<String, SaiError> {
    match requested {
        None => Storage::new(home)
            .active_address()
            .map(|address| address.unwrap_or_else(|| "local".into()))
            .map_err(|error| {
                SaiError::new(
                    Code::InvalidRequest,
                    format!("Cannot read active account: {error}"),
                )
            }),
        Some("local") => Ok("local".into()),
        Some(addr) if is_evm_address(addr) => Ok(addr.to_ascii_lowercase()),
        Some(_) => Err(SaiError::usage(
            "Expected an EVM address or local for --as.",
        )),
    }
}
