use std::{path::Path, process::Command};

use sai_core::paper::{
    events::{
        Event, EventKind, MutationIntent, NonFillReason, Order, OrderType,
        Origin, RunSource, Side,
    },
    journal::{PaperPaths, append},
};
use serde_json::{Value, json};

fn paper(home: &Path, args: &[&str]) -> Value {
    paper_exit(home, args, 0)
}

fn paper_exit(home: &Path, args: &[&str], exit: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_sai"))
        .env("SAI_HOME", home)
        .env("SAI_UPDATE_AUTO", "false")
        .args(["paper", "--json", "intent"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn order(key: &str) -> EventKind {
    EventKind::OrderPlaced(Order {
        order_id: key.into(),
        market: "BTC".into(),
        side: Side::Long,
        order_type: OrderType::Market,
        collateral_usd: 100.0,
        leverage: 2.0,
        trigger_price: None,
        slippage_pct: 1.0,
        tp: None,
        sl: None,
        reference_price: 47959.3,
        placed_block: 51882248,
        reason: Some("recorded BTC snapshot".into()),
    })
}

#[test]
fn local_status_and_wait_read_the_same_paper_fill() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let write = |origin, kind| Event::new("local", "test-run", origin, kind);
    append(
        &paths,
        &[
            write(
                Origin::Cli,
                EventKind::RunStarted {
                    capital_usd: 1000.0,
                    relay_delay_blocks: 2,
                    source: RunSource::Init,
                },
            ),
            write(Origin::Cli, order("filled")),
            write(
                Origin::Engine,
                EventKind::OrderFilled {
                    order_id: "filled".into(),
                    position_id: "position".into(),
                    price: 47953.2,
                    block: 51882252,
                    fee_usd: 0.1,
                    fill_slippage_usd: -0.025,
                },
            ),
            write(Origin::Cli, order("slippage")),
            write(
                Origin::Engine,
                EventKind::OrderNotFilled {
                    order_id: "slippage".into(),
                    reason: NonFillReason::Slippage,
                },
            ),
            write(Origin::Cli, order("resting")),
            Event::new(
                "0x1111111111111111111111111111111111111111",
                "another-run",
                Origin::Cli,
                order("hidden"),
            ),
        ],
    )
    .unwrap();

    let local = paper(home.path(), &["local"]);
    assert_eq!(local["mode"], "paper");
    assert_eq!(local["account"], "local");
    assert_eq!(local["runId"], "test-run");
    assert_eq!(
        local["data"],
        json!([
            {"intentKey": "resting", "kind": "OPEN_TRADE", "status": "accepted"},
            {"intentKey": "slippage", "kind": "OPEN_TRADE", "status": "terminal"},
            {"intentKey": "filled", "kind": "OPEN_TRADE", "status": "terminal"},
        ])
    );

    let status = paper(home.path(), &["status", "local", "--key", "filled"]);
    assert_eq!(status["outcome"], "terminal-filled");
    assert_eq!(status["userIntents"][0]["lifecycleStep"], "exec_pass");
    assert_eq!(status["matchedTradeHistory"][0]["trade"]["id"], "position");

    let fill = paper(home.path(), &["wait", "local", "--key", "filled"]);
    assert_eq!(fill["outcome"], "filled");
    assert_eq!(fill["receipt"]["fill"]["price"], "47953.2");
    assert_eq!(fill["receipt"]["requestBlock"], 51882248);
    assert_eq!(fill["receipt"]["execution"]["block"], 51882252);

    let no_fill =
        paper_exit(home.path(), &["wait", "slippage", "--addr", "local"], 1);
    assert_eq!(no_fill["outcome"], "failed");
    assert_eq!(no_fill["keeperErrorCode"], "slippage");
    assert_eq!(no_fill["receipt"]["fill"], Value::Null);

    for key in ["resting", "hidden"] {
        let timeout =
            paper_exit(home.path(), &["wait", key, "--timeout", "0.001"], 5);
        assert_eq!(timeout["outcome"], "unknown");
        assert_eq!(timeout["account"], "local");
    }
}

#[test]
fn cancellation_has_its_own_intent_and_ends_the_original_order() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let mut cancellation = Event::new(
        "local",
        "historical-run",
        Origin::Cli,
        EventKind::OrderCancelled {
            order_id: "resting".into(),
        },
    );
    cancellation.intent = Some(MutationIntent {
        intent_key: "cancel".into(),
        reference_price: 47959.3,
        placed_block: 51882248,
        reason: Some("manual cancellation".into()),
    });
    append(
        &paths,
        &[
            Event::new("local", "historical-run", Origin::Cli, order("resting")),
            cancellation,
        ],
    )
    .unwrap();

    let original = paper_exit(home.path(), &["wait", "resting"], 1);
    assert_eq!(original["outcome"], "failed");
    assert_eq!(original["keeperErrorCode"], "cancelled");
    let cancelled = paper(home.path(), &["wait", "cancel"]);
    assert_eq!(cancelled["outcome"], "succeeded");
    assert_eq!(
        cancelled["receipt"]["action"]["kind"],
        "CANCEL_PENDING_TRADE"
    );
    assert_eq!(cancelled["runId"], "historical-run");
}
