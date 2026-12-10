use super::*;

#[test]
fn window_normalizes_offsets_and_includes_the_full_utc_day() {
    let window =
        Window::parse(Some("2026-12-10T01:00:00+01:00"), Some("2026-12-10"))
            .unwrap();
    assert_eq!(
        window.since.unwrap(),
        timestamp("2026-12-10T00:00:00Z").unwrap()
    );
    assert_eq!(
        window.until.unwrap(),
        timestamp("2026-12-10T23:59:59.999999999Z").unwrap()
    );
    assert!(Window::parse(Some("2026-12-11"), Some("2026-12-10")).is_err());
}

use crate::paper::{
    events::{Close, NonFillReason, Order, OrderType, Origin, RunSource},
    journal::{PaperPaths, append, read},
    state::fold,
};

fn utc(clock: &str) -> String {
    format!("2026-12-10T{clock}Z")
}

fn event(clock: &str, kind: EventKind) -> Event {
    let mut event = Event::new("local", "one", Origin::Cli, kind);
    event.ts = utc(clock);
    event
}

fn start() -> Event {
    event(
        "08:00:00",
        EventKind::RunStarted {
            capital_usd: 1000.0,
            relay_delay_blocks: 2,
            source: RunSource::Init,
        },
    )
}

fn order(id: &str, price: f64, collateral: f64, leverage: f64) -> EventKind {
    EventKind::OrderPlaced(Order {
        order_id: id.into(),
        market: "BTC/USD".into(),
        side: Side::Long,
        order_type: OrderType::Market,
        collateral_usd: collateral,
        leverage,
        trigger_price: None,
        slippage_pct: 1.0,
        tp: None,
        sl: None,
        reference_price: price,
        placed_block: 51_882_400,
        reason: None,
    })
}

fn fill(price: f64) -> EventKind {
    EventKind::OrderFilled {
        order_id: "order,1".into(),
        position_id: "position-1".into(),
        price,
        block: 51_882_403,
        fee_usd: 1.0,
        fill_slippage_usd: 0.25,
    }
}

fn close(price: f64, collateral_usd: f64, pnl_usd: f64, fee_usd: f64) -> Close {
    Close {
        position_id: "position-1".into(),
        price,
        block: 51_882_430,
        close_type: CloseType::User,
        collateral_usd,
        pnl_usd,
        fee_usd,
    }
}

fn lifecycle() -> Vec<Event> {
    vec![
        start(),
        event("08:01:00", EventKind::Funded { amount_usd: 100.0 }),
        event("08:02:00", EventKind::Withdrawn { amount_usd: 50.0 }),
        event("08:04:00", order("order,1", 100.0, 100.0, 2.0)),
        event("08:05:00", fill(100.0)),
        event("08:06:00", order("cancel", 100.0, 50.0, 1.0)),
        event(
            "08:07:00",
            EventKind::OrderCancelled {
                order_id: "cancel".into(),
            },
        ),
        event(
            "08:07:00",
            EventKind::OrderNotFilled {
                order_id: "cancel".into(),
                reason: NonFillReason::Cancelled,
            },
        ),
        event(
            "08:08:00",
            EventKind::OrderRejected {
                order_id: "rejected".into(),
                code: "InvalidRequest".into(),
                message: "test rejection".into(),
            },
        ),
        event(
            "09:05:00",
            EventKind::PositionPartiallyClosed(close(110.0, 40.0, 8.0, 1.0)),
        ),
        event(
            "10:05:00",
            EventKind::PositionClosed(close(120.0, 60.0, 24.0, 2.0)),
        ),
    ]
}

fn through(clock: &str) -> Time {
    timestamp(&utc(clock)).unwrap()
}

fn load_journal(events: &[Event]) -> (Vec<Event>, PaperBook) {
    let temp = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(temp.path());
    append(&paths, events).unwrap();
    let journal = read(&paths).unwrap();
    let book = fold(&journal);
    (journal, book)
}

fn report<'a>(
    events: &'a [Event],
    book: &'a PaperBook,
    tape: &'a PriceTape,
    window: Window,
    end: &str,
) -> Report<'a> {
    Report::new(
        "local",
        book.current_run("local").unwrap(),
        events,
        tape,
        window,
        through(end),
    )
    .unwrap()
}

fn near(value: &Value, expected: f64) {
    let value = value.as_f64().unwrap();
    assert!((value - expected).abs() < 1e-8, "{value} != {expected}");
}

#[test]
fn totals_and_groups_reconcile_partial_closes_and_external_cash() {
    let (events, book) = load_journal(&lifecycle());
    let tape = PriceTape::default();
    let run = report(&events, &book, &tape, Window::default(), "11:00:00");
    let pnl = run.pnl(Some(GroupBy::Market));
    for (field, expected) in [
        ("startingCapitalUsd", 1000.0),
        ("capitalInUsd", 1100.0),
        ("fundedUsd", 100.0),
        ("withdrawnUsd", 50.0),
        ("realizedPnlUsd", 32.0),
        ("feesUsd", 4.0),
        ("balanceUsd", 1078.0),
        ("equityUsd", 1078.0),
        ("returnPct", 28.0 / 11.0),
    ] {
        near(&pnl[field], expected);
    }
    let group = &pnl["groups"][0];
    assert_eq!(group["market"], "BTC/USD");
    near(&group["realizedPnlUsd"], 32.0);
    near(&group["feesUsd"], 4.0);
    assert_eq!(
        run.pnl(Some(GroupBy::Position))["groups"][0]["positionId"],
        "position-1"
    );
    near(
        &run.pnl(Some(GroupBy::Day))["groups"][0]["equityUsd"],
        1078.0,
    );

    let stats = run.stats();
    for (field, expected) in [
        ("tradesSubmitted", 3),
        ("fills", 1),
        ("nonFills", 2),
        ("closedPositions", 1),
        ("liquidations", 0),
    ] {
        assert_eq!(stats[field], expected);
    }
    near(&stats["averageWinUsd"], 28.0);
    near(&stats["winRatePct"], 100.0);
    near(&stats["fillSlippageUsd"], 0.25);
    near(&stats["maxDrawdownUsd"], 1.0);
    near(&stats["holdTime"]["averageSeconds"], 7200.0);
    near(&stats["holdTime"]["medianSeconds"], 7200.0);
    assert_eq!(stats["holdTime"]["distribution"][2]["count"], 1);
    assert_eq!(run.verify()["ok"], true);
}

#[test]
fn a_window_keeps_opening_state_and_counts_only_activity_inside_its_bounds() {
    let (events, book) = load_journal(&lifecycle());
    let tape = PriceTape::default();
    let window =
        Window::parse(Some(&utc("09:05:00")), Some(&utc("10:05:00"))).unwrap();
    let run = report(&events, &book, &tape, window, "11:00:00");
    let pnl = run.pnl(None);
    near(&pnl["openingEquityUsd"], 1049.0);
    near(&pnl["equityUsd"], 1078.0);
    near(&pnl["capitalInUsd"], 1049.0);
    near(&pnl["returnPct"], 2900.0 / 1049.0);
    near(&pnl["realizedPnlUsd"], 32.0);
    near(&pnl["feesUsd"], 3.0);
    assert_eq!(run.stats()["tradesSubmitted"], 0);
    near(&run.stats()["holdTime"]["medianSeconds"], 7200.0);
    let export = run.export();
    assert_eq!(export.journal.len(), 2);
    assert!(export.fills.is_empty());
    assert_eq!(export.closed_positions.len(), 2);
    assert_eq!(export.closed_positions[0]["openedAt"], utc("08:05:00"));
    assert_eq!(run.verify()["eventsChecked"], 2);
}

#[test]
fn equity_marks_with_a_recorded_write_and_never_looks_ahead() {
    let (events, book) = load_journal(&[
        start(),
        event("08:25:00", order("order,1", 48000.0, 480.0, 10.0)),
        event("08:30:00", fill(48000.0)),
    ]);
    // BTC oracle write recorded from Keeper at block 51882414.
    let writes = serde_json::from_str::<Vec<PriceWrite>>(r#"[
        {"market":"BTC/USD","price":48013.85,"block":51882414,"ts":"2026-12-10T08:44:18.587475Z"}
    ]"#).unwrap();
    let tape = PriceTape::new(writes).unwrap();
    let window = Window::parse(Some(&utc("08:40:00")), None).unwrap();
    let run = report(&events, &book, &tape, window, "09:45:00");
    let pnl = run.pnl(None);
    assert_eq!(pnl["openingUnmarkedPositions"], 1);
    assert_eq!(pnl["unmarkedPositions"], 0);
    near(&pnl["unrealizedPnlUsd"], 1.385);
    let curve = run.equity(Interval::Hour);
    assert_eq!(curve.as_array().unwrap().len(), 2);
    assert_eq!(curve[0]["ts"], "2026-12-10T08:59:59.999999999Z");
    assert_eq!(curve[1]["ts"], utc("09:45:00"));
    near(&curve[0]["equityUsd"], 1000.385);
    near(&curve[1]["equityUsd"], 1000.385);
}

#[test]
fn verification_names_bad_close_fields_and_reconciles_their_ledger_effects() {
    let mut events = lifecycle();
    let EventKind::PositionClosed(close) = &mut events.last_mut().unwrap().kind
    else {
        panic!("fixture must end with a full close");
    };
    close.pnl_usd = 19.0;
    close.fee_usd = -2.0;
    close.collateral_usd = 61.0;
    let (events, book) = load_journal(&events);
    let tape = PriceTape::default();
    let verify =
        report(&events, &book, &tape, Window::default(), "11:00:00").verify();
    assert_eq!(verify["ok"], false);
    let fields: Vec<_> = verify["mismatches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|mismatch| mismatch["field"].as_str().unwrap())
        .collect();
    for field in [
        "feeUsd",
        "collateralUsd",
        "pnlUsd",
        "balanceUsd",
        "realizedPnlUsd",
    ] {
        assert!(fields.contains(&field), "missing {field} in {verify}");
    }
}

#[test]
fn liquidation_loses_remaining_margin_and_checks_both_fee_components() {
    let mut liquidation = close(25.0, 100.0, -89.1, 9.9);
    liquidation.close_type = CloseType::Liquidation;
    let mut events = vec![
        start(),
        event("08:04:00", order("order,1", 100.0, 100.0, 2.0)),
        event("08:05:00", fill(100.0)),
        event("08:10:00", EventKind::PositionClosed(liquidation.clone())),
    ];
    let tape = PriceTape::default();
    let (journal, book) = load_journal(&events);
    let run = report(&journal, &book, &tape, Window::default(), "09:00:00");
    let verify = run.verify();
    assert_eq!(verify["ok"], true);
    near(&verify["computed"]["balanceUsd"], 900.0);
    assert_eq!(run.stats()["liquidations"], 1);
    near(&run.stats()["averageLossUsd"], -100.0);

    liquidation.fee_usd = 10.0;
    events.last_mut().unwrap().kind = EventKind::PositionClosed(liquidation);
    let (journal, book) = load_journal(&events);
    let verify =
        report(&journal, &book, &tape, Window::default(), "09:00:00").verify();
    assert_eq!(verify["ok"], false);
    let fee = verify["mismatches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mismatch| mismatch["field"] == "feeUsd")
        .unwrap();
    near(&fee["expected"], 9.9);
    near(&fee["actual"], 10.0);
}
