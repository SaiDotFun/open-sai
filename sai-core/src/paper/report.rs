use serde_json::{Value, json};

use super::{events::Event, state::PaperBook};

pub fn pnl(_book: &PaperBook, _events: &[Event]) -> Value {
    json!({})
}

pub fn equity(_book: &PaperBook, _events: &[Event]) -> Value {
    json!([])
}

pub fn stats(_book: &PaperBook, _events: &[Event]) -> Value {
    json!({})
}

pub fn compare(_book: &PaperBook, _events: &[Event]) -> Value {
    json!([])
}
