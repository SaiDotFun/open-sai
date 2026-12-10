use std::path::Path;

use crate::{
    errors::{Code, SaiError},
    keeper::is_evm_address,
    storage::Storage,
};

pub fn resolve(home: &Path, requested: Option<&str>) -> Result<String, SaiError> {
    if requested == Some("local") {
        return Ok("local".into());
    }
    if requested.is_some_and(|addr| !is_evm_address(addr)) {
        return Err(SaiError::usage(
            "Expected an EVM address or local for --as.",
        ));
    }

    let accounts = Storage::new(home).load_accounts()?;
    match (requested, accounts.selected(requested)) {
        (_, Some((key, session))) => {
            session.checked_address(key)?;
            Ok(key.into())
        }
        (Some(_), None) => Err(SaiError::new(
            Code::InvalidRequest,
            "The address passed to --as is not a connected Sai account.",
        )),
        (None, None) if accounts.entries().next().is_none() => Ok("local".into()),
        (None, None) => Err(SaiError::new(
            Code::SessionUnavailable,
            "No active Sai account. Pass --as ADDR or --as local.",
        )),
    }
}
