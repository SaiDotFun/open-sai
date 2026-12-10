use crate::errors::{Code, SaiError};

use super::{
    engine::PriceWrite,
    events::{Event, Order},
    state::PaperBook,
};

#[derive(Clone, Copy, Debug)]
pub struct RuleParams {
    pub relay_delay_blocks: u64,
}

pub fn validate_order(
    _book: &PaperBook,
    _order: &Order,
    _params: &RuleParams,
) -> Result<(), SaiError> {
    Err(SaiError::new(
        Code::InvalidRequest,
        "Paper order validation is not built yet",
    ))
}

pub fn on_price(_book: &PaperBook, _write: &PriceWrite, _params: &RuleParams) -> Vec<Event> {
    Vec::new()
}
