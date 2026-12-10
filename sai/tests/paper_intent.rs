use std::{
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use sai_core::paper::{
    events::{
        Close, CloseType, Event, EventKind, MutationIntent, NonFillReason, Order, OrderType,
        Origin, RunSource, Side,
    },
    journal::{PaperPaths, append, read},
    state::fold,
};
use serde_json::{Value, json};

fn paper(home: &Path, args: &[&str]) -> Value {
    paper_exit(home, args, 0)
}

fn command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sai"));
    command
        .env("SAI_HOME", home)
        .env("SAI_UPDATE_AUTO", "false")
        .args(["paper", "--json", "intent"]);
    command
}

fn paper_exit(home: &Path, args: &[&str], exit: i32) -> Value {
    let output = command(home).args(args).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fill(key: &str) -> EventKind {
    let write: Value = serde_json::from_str(include_str!(
        "../src/paper/trade/fixtures/btc-fill-write.json"
    ))
    .unwrap();
    let price = write["priceUsd"].as_f64().unwrap();
    EventKind::OrderFilled {
        order_id: key.into(),
        position_id: "position".into(),
        price,
        block: write["lastUpdatedBlock"]["block"].as_u64().unwrap(),
        fee_usd: 0.1,
        fill_slippage_usd: (price / 47959.3 - 1.0) * 200.0,
    }
}

fn order(key: &str) -> EventKind {
    EventKind::OrderPlaced(Order {
        order_id: key.into(),
        market_id: None,
        market: "BTC".into(),
        side: Side::Long,
        order_type: OrderType::Market,
        collateral_usd: 100.0,
        leverage: 2.0,
        trigger_price: None,
        slippage_pct: 1.0,
        tp: None,
        requested_tp: None,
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
            write(Origin::Engine, fill("filled")),
            write(Origin::Cli, order("slippage")),
            write(
                Origin::Engine,
                EventKind::OrderNotFilled {
                    order_id: "slippage".into(),
                    reason: NonFillReason::Slippage,
                    block: Some(51882972),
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
    assert_eq!(fill["receipt"]["fill"]["price"], "47673.895");
    assert_eq!(fill["receipt"]["requestBlock"], 51882248);
    assert_eq!(fill["receipt"]["execution"]["block"], 51882972);

    let no_fill = paper_exit(home.path(), &["wait", "slippage", "--addr", "local"], 1);
    assert_eq!(no_fill["outcome"], "failed");
    assert_eq!(no_fill["keeperErrorCode"], "slippage");
    assert_eq!(no_fill["receipt"]["fill"], Value::Null);

    for key in ["resting", "hidden"] {
        let timeout = paper_exit(
            home.path(),
            &["wait", key, "--addr", "local", "--timeout", "0.001"],
            5,
        );
        assert_eq!(timeout["outcome"], "unknown");
        assert_eq!(timeout["account"], "local");
    }
}

#[test]
fn wait_reads_a_fill_appended_after_it_starts() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let event = |origin, kind| Event::new("local", "test-run", origin, kind);
    append(&paths, &[event(Origin::Cli, order("resting"))]).unwrap();

    let mut waiter = command(home.path())
        .args(["wait", "resting", "--timeout", "3"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(100));
    assert!(waiter.try_wait().unwrap().is_none());
    append(&paths, &[event(Origin::Engine, fill("resting"))]).unwrap();
    let output = waiter.wait_with_output().unwrap();
    assert!(output.status.success());
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["outcome"], "filled");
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

#[test]
fn margin_and_leverage_keep_position_size_until_partial_close() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let event = |kind| Event::new("local", "test-run", Origin::Cli, kind);
    let change = |key: &str, kind| {
        let mut event = event(kind);
        event.intent = Some(MutationIntent {
            intent_key: key.into(),
            reference_price: 47673.895,
            placed_block: 51882972,
            reason: None,
        });
        event
    };
    append(
        &paths,
        &[
            event(EventKind::RunStarted {
                capital_usd: 1000.0,
                relay_delay_blocks: 2,
                source: RunSource::Init,
            }),
            event(order("open")),
            event(fill("open")),
            change(
                "leverage",
                EventKind::LeverageChanged {
                    position_id: "position".into(),
                    leverage: 4.0,
                    tp_update: None,
                },
            ),
        ],
    )
    .unwrap();

    let book = fold(&read(&paths).unwrap());
    let position = &book.current_run("local").unwrap().positions["position"];
    assert_eq!(position.order.leverage, 4.0);
    assert!((position.order.collateral_usd - 50.05).abs() < 1e-9);
    append(
        &paths,
        &[
            change(
                "margin",
                EventKind::MarginChanged {
                    position_id: "position".into(),
                    collateral_usd: 100.0,
                    leverage: Some(2.0),
                    tp_update: None,
                },
            ),
            change(
                "partial",
                EventKind::PositionPartiallyClosed(Close {
                    position_id: "position".into(),
                    price: 47673.895,
                    block: 51882972,
                    close_type: CloseType::User,
                    collateral_usd: 25.0,
                    pnl_usd: 0.0,
                    fee_usd: 0.025,
                }),
            ),
        ],
    )
    .unwrap();
    let events = read(&paths).unwrap();
    assert!(events.iter().any(|event| matches!(
        event.kind,
        EventKind::MarginChanged {
            leverage: Some(2.0),
            ..
        }
    )));
    let book = fold(&events);
    let position = &book.current_run("local").unwrap().positions["position"];
    assert!((position.order.leverage - 2.0).abs() < 1e-9);
    assert_eq!(position.order.collateral_usd, 75.0);
    assert!((position.open_fee_usd - 0.075).abs() < 1e-9);
}

#[test]
fn review_6_key_only_status_and_wait_find_a_foreign_accounts_cancellation() {
    let account = "0x1111111111111111111111111111111111111111";
    let home = foreign_cancellation(account);
    let status = paper(home.path(), &["status", "--key", "foreign"]);
    assert_eq!(status["account"], account);
    assert_eq!(status["runId"], "foreign-run");
    assert_eq!(status["outcome"], "terminal-failed");
    let wait = paper_exit(home.path(), &["wait", "foreign", "--timeout", "0.1"], 1);
    assert_eq!(wait["addr"], account);
    assert_eq!(wait["keeperErrorCode"], "cancelled");
    let explicit = paper_exit(
        home.path(),
        &["wait", "foreign", "--addr", "local", "--timeout", "0.001"],
        5,
    );
    assert_eq!(explicit["outcome"], "unknown");
    assert_eq!(explicit["account"], "local");
}

#[test]
fn review_round_2_explicit_intent_addresses_resolve_a_disconnected_wallet() {
    let account = "0x1111111111111111111111111111111111111111";
    let home = foreign_cancellation(account);
    let status = paper(home.path(), &["status", account, "--key", "foreign"]);
    assert_eq!(status["account"], account);
    assert_eq!(status["runId"], "foreign-run");
    assert_eq!(status["outcome"], "terminal-failed");

    let nibi = "nibi1zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3kcnmmu";
    for args in [
        &["wait", "foreign", "--addr", nibi, "--timeout", "0.1"][..],
        &["wait", account, "--key", "foreign", "--timeout", "0.1"][..],
    ] {
        let wait = paper_exit(home.path(), args, 1);
        assert_eq!(wait["addr"], account);
        assert_eq!(wait["runId"], "foreign-run");
        assert_eq!(wait["keeperErrorCode"], "cancelled");
    }
}

fn foreign_cancellation(account: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let event = |kind| Event::new(account, "foreign-run", Origin::Cli, kind);
    append(
        &paths,
        &[
            event(EventKind::RunStarted {
                capital_usd: 1000.0,
                relay_delay_blocks: 2,
                source: RunSource::Init,
            }),
            event(order("foreign")),
            event(EventKind::OrderCancelled {
                order_id: "foreign".into(),
            }),
        ],
    )
    .unwrap();
    home
}

#[test]
fn review_7_receipts_keep_margin_projection_close_fields_and_leveraged_size() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let event = |origin, kind| Event::new("local", "test-run", origin, kind);
    let change = |key: &str, origin, kind| {
        let mut event = event(origin, kind);
        event.intent = Some(MutationIntent {
            intent_key: key.into(),
            reference_price: 47673.895,
            placed_block: 51882972,
            reason: None,
        });
        event
    };
    let EventKind::OrderPlaced(mut order) = order("open") else {
        unreachable!()
    };
    order.collateral_usd = 10.0;
    let EventKind::OrderFilled { price, block, .. } = fill("open") else {
        unreachable!()
    };
    let resulting_leverage = 2.0 * (10.0 - 0.01) / (15.0 - 0.01);
    let later_leverage = 2.0 * (10.0 - 0.01) / (14.0 - 0.01);
    append(
        &paths,
        &[
            event(
                Origin::Cli,
                EventKind::RunStarted {
                    capital_usd: 1000.0,
                    relay_delay_blocks: 2,
                    source: RunSource::Init,
                },
            ),
            event(Origin::Cli, EventKind::OrderPlaced(order)),
            event(
                Origin::Engine,
                EventKind::OrderFilled {
                    order_id: "open".into(),
                    position_id: "position".into(),
                    price,
                    block,
                    fee_usd: 0.01,
                    fill_slippage_usd: 0.0,
                },
            ),
            change(
                "margin",
                Origin::Cli,
                EventKind::MarginChanged {
                    position_id: "position".into(),
                    collateral_usd: 15.0,
                    leverage: Some(resulting_leverage),
                    tp_update: None,
                },
            ),
            change(
                "later",
                Origin::Cli,
                EventKind::MarginChanged {
                    position_id: "position".into(),
                    collateral_usd: 14.0,
                    leverage: Some(later_leverage),
                    tp_update: None,
                },
            ),
            change(
                "close",
                Origin::Cli,
                EventKind::CloseRequested {
                    position_id: "position".into(),
                    percent: 100,
                },
            ),
        ],
    )
    .unwrap();

    let pending = paper(home.path(), &["status", "--key", "close"]);
    assert_eq!(pending["outcome"], "pending");
    assert_eq!(pending["userIntents"][0]["lifecycleStep"], "pending_exec");
    append(
        &paths,
        &[change(
            "close",
            Origin::Engine,
            EventKind::PositionClosed(Close {
                position_id: "position".into(),
                price: 47959.3,
                block: 51882975,
                close_type: CloseType::User,
                collateral_usd: 14.0,
                pnl_usd: 0.12,
                fee_usd: 0.00999,
            }),
        )],
    )
    .unwrap();

    let opening = paper(home.path(), &["wait", "open"]);
    assert_eq!(
        opening["receipt"]["fill"]["sizeCollateralBaseUnits"],
        19_980_000
    );
    assert_eq!(opening["receipt"]["positionNow"]["collateralUsd"], "9.99");
    assert_eq!(opening["receipt"]["positionNow"]["leverage"], 2.0);

    let margin = paper(home.path(), &["wait", "margin"]);
    let position = &margin["receipt"]["positionNow"];
    assert_eq!(position["collateralAmount"], 14_990_000);
    assert_eq!(position["collateralUsd"], "14.99");
    assert!((position["leverage"].as_f64().unwrap() - resulting_leverage).abs() < 1e-12);
    assert_eq!(position["isOpen"], true);

    let close = paper(home.path(), &["wait", "close"]);
    let receipt = &close["receipt"];
    assert_eq!(receipt["action"]["kind"], "CLOSE_POSITION");
    assert_eq!(receipt["requestBlock"], 51882972);
    assert_eq!(receipt["execution"]["block"], 51882975);
    assert_eq!(receipt["positionNow"]["isOpen"], false);
    assert_eq!(receipt["positionNow"]["closePrice"], 47959.3);
    assert_eq!(receipt["positionNow"]["closeBlock"]["block"], 51882975);
    assert_eq!(receipt["fill"]["sizeCollateralBaseUnits"], Value::Null);
    assert_eq!(receipt["fill"]["sizeCollateralUsd"], Value::Null);
}

#[test]
fn review_round_2_cannot_cancel_a_market_open_queued_for_100_blocks() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let event = |kind| Event::new("local", "test-run", Origin::Cli, kind);
    let journal = [
        event(EventKind::RunStarted {
            capital_usd: 1000.0,
            relay_delay_blocks: 100,
            source: RunSource::Init,
        }),
        event(order("queued-btc")),
    ];
    append(&paths, &journal).unwrap();
    for args in [
        &["cancel", "queued-btc", "--wait"][..],
        &["close", "queued-btc", "--cancel-order", "--wait"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_sai"))
            .env("SAI_HOME", home.path())
            .env("SAI_UPDATE_AUTO", "false")
            .args(["paper", "--json", "trade"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            body["error"]["message"],
            "Only resting paper limit and stop orders can be cancelled"
        );
        assert_eq!(read(&paths).unwrap(), journal);
    }
}
