use super::*;

#[test]
fn window_normalizes_offsets_and_includes_the_full_utc_day() {
    let window = Window::parse(Some("2026-12-10T01:00:00+01:00"), Some("2026-12-10")).unwrap();
    assert_eq!(
        window.since.unwrap(),
        timestamp("2026-12-10T00:00:00Z").unwrap()
    );
    assert_eq!(
        window.until.unwrap(),
        timestamp("2026-12-10T23:59:59.999999999Z").unwrap()
    );
    let loose = Window::parse(Some("2026-12-10 01:00:00 +0100"), None).unwrap();
    assert_eq!(loose.since, window.since);
}

#[test]
fn window_contains_both_boundaries() {
    let window = Window::parse(Some("2026-12-10"), Some("2026-12-10T12:00:00Z")).unwrap();
    for (ts, inside) in [
        ("2026-12-09T23:59:59.999Z", false),
        ("2026-12-10T00:00:00Z", true),
        ("2026-12-10T07:00:00-05:00", true),
        ("2026-12-10T12:00:00.001Z", false),
        ("unreadable", false),
    ] {
        assert_eq!(window.contains(ts), inside, "{ts}");
    }
    assert!(Window::default().contains("unreadable"));
}

#[test]
fn window_errors_name_the_bound_and_not_its_value() {
    for (since, until, expected) in [
        ("marked", "2026-12-10", WindowError::Since),
        ("2026-12-10", "marked", WindowError::Until),
        ("2026-12-11", "2026-12-10", WindowError::Order),
    ] {
        let error = Window::parse(Some(since), Some(until)).unwrap_err();
        assert_eq!(error, expected);
        assert!(!error.message("").contains("--"));
        assert!(!error.message("").contains("marked"));
    }
    assert_eq!(
        WindowError::Order.message("--"),
        "--since must be at or before --until."
    );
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
        market_id: None,
        side: Side::Long,
        order_type: OrderType::Market,
        collateral_usd: collateral,
        leverage,
        trigger_price: None,
        slippage_pct: 1.0,
        tp: None,
        requested_tp: None,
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
                block: None,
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
    let window = Window::parse(Some(&utc("09:05:00")), Some(&utc("10:05:00"))).unwrap();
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
    let writes = serde_json::from_str::<Vec<PriceWrite>>(
        r#"[
        {"market":"BTC/USD","price":48013.85,"block":51882414,"ts":"2026-12-10T08:44:18.587475Z"}
    ]"#,
    )
    .unwrap();
    let tape = PriceTape::new(writes).unwrap();
    let window = Window::parse(Some(&utc("08:40:00")), None).unwrap();
    let run = report(&events, &book, &tape, window, "09:45:00");
    let pnl = run.pnl(None);
    assert_eq!(pnl["openingUnmarkedPositions"], 1);
    assert_eq!(pnl["unmarkedPositions"], 0);
    near(&pnl["unrealizedPnlUsd"], 1.3821145833333333);
    let curve = run.equity(Interval::Hour);
    assert_eq!(curve.as_array().unwrap().len(), 2);
    assert_eq!(curve[0]["ts"], "2026-12-10T08:59:59.999999999Z");
    assert_eq!(curve[1]["ts"], utc("09:45:00"));
    near(&curve[0]["equityUsd"], 1000.3821145833333);
    near(&curve[1]["equityUsd"], 1000.3821145833333);
}

#[test]
fn verification_names_bad_close_fields_and_reconciles_their_ledger_effects() {
    let mut events = lifecycle();
    let EventKind::PositionClosed(close) = &mut events.last_mut().unwrap().kind else {
        panic!("fixture must end with a full close");
    };
    close.pnl_usd = 19.0;
    close.fee_usd = -2.0;
    close.collateral_usd = 61.0;
    let (events, book) = load_journal(&events);
    let tape = PriceTape::default();
    let verify = report(&events, &book, &tape, Window::default(), "11:00:00").verify();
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
    let mut liquidation = close(59.0, 100.0, -89.1, 9.9);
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
    let verify = report(&journal, &book, &tape, Window::default(), "09:00:00").verify();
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

#[test]
fn report_uses_the_fill_timestamp_when_a_later_deposit_was_appended_first() {
    let (journal, book) = load_journal(&[
        start(),
        event("11:59:58", order("order,1", 100.0, 100.0, 2.0)),
        event("12:00:00.100", EventKind::Funded { amount_usd: 100.0 }),
        event("11:59:59.800", fill(100.0)),
    ]);
    let tape = PriceTape::default();
    let window = Window::parse(None, Some("2026-12-10T11:59:59.999Z")).unwrap();
    let run = report(&journal, &book, &tape, window, "13:00:00");
    assert_eq!(run.stats()["fills"], 1);
    assert_eq!(run.pnl(None)["fundedUsd"], 0.0);
    assert_eq!(run.pnl(None)["feesUsd"], 1.0);
    assert_eq!(run.pnl(None)["balanceUsd"], 999.0);
    assert_eq!(run.export().fills[0]["ts"], "2026-12-10T11:59:59.800Z");
    assert_eq!(run.verify()["ok"], true);
}

#[test]
fn verify_preserves_cents_across_a_large_deposit_and_withdrawal() {
    let mut start = start();
    let EventKind::RunStarted { capital_usd, .. } = &mut start.kind else {
        unreachable!();
    };
    *capital_usd = 1000.01;
    let (journal, book) = load_journal(&[
        start,
        event("08:01:00", EventKind::Funded { amount_usd: 1e16 }),
        event("08:02:00", EventKind::Withdrawn { amount_usd: 1e16 }),
    ]);
    let tape = PriceTape::default();
    let verify = report(&journal, &book, &tape, Window::default(), "09:00:00").verify();
    assert_eq!(verify["ok"], true, "{verify:#}");
    assert_eq!(verify["computed"]["balanceUsd"], 1000.01);
}

#[test]
fn late_block_99_does_not_displace_block_101_for_a_position_opened_at_100() {
    let mut opening_order = order("order,1", 48000.0, 480.0, 10.0);
    if let EventKind::OrderPlaced(order) = &mut opening_order {
        order.placed_block = 97;
    }
    let mut opening_fill = fill(48000.0);
    if let EventKind::OrderFilled { block, .. } = &mut opening_fill {
        *block = 100;
    }
    let (events, book) = load_journal(&[
        start(),
        event("08:25:00", opening_order),
        event("08:30:00", opening_fill),
    ]);
    // Recorded BTC prices with block numbers and receipt order set for the regression.
    let writes = serde_json::from_str::<Vec<PriceWrite>>(
        r#"[
        {"market":"BTC/USD","price":48013.85,"block":101,"ts":"2026-12-10T08:44:18Z"},
        {"market":"BTC/USD","price":48206.15,"block":99,"ts":"2026-12-10T08:45:18Z"}
    ]"#,
    )
    .unwrap();
    let tape = PriceTape::new(writes).unwrap();
    let pnl = report(&events, &book, &tape, Window::default(), "08:46:00").pnl(None);
    near(&pnl["unrealizedPnlUsd"], 1.3821145833333333);
    near(&pnl["equityUsd"], 1000.3821145833333);
    assert_eq!(pnl["unmarkedPositions"], 0);
    let earlier = report(&events, &book, &tape, Window::default(), "08:44:00").pnl(None);
    assert_eq!(earlier["unmarkedPositions"], 1);
}

#[test]
fn engine_gap_without_a_run_id_is_included_only_when_its_interval_overlaps() {
    let account = "0x1111111111111111111111111111111111111111";
    let mut started = start();
    started.account = account.into();
    let mut ended = event("10:00:00", EventKind::RunEnded);
    ended.account = account.into();
    let mut gap = event(
        "11:00:00",
        EventKind::Gap {
            from_block: 99,
            to_block: 101,
            from_ts: utc("09:00:00"),
            to_ts: utc("11:00:00"),
        },
    );
    gap.origin = Origin::Engine;
    gap.run_id.clear();
    let (events, book) = load_journal(&[started, ended, gap]);
    let tape = PriceTape::default();
    let run = &book.accounts[account].runs["one"];
    let selected = |since, until| {
        let window = Window::parse(Some(&utc(since)), Some(&utc(until))).unwrap();
        Report::new(account, run, &events, &tape, window, through("12:00:00")).unwrap()
    };
    let window = selected("09:30:00", "09:45:00");
    let journal = window.export().journal;
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0]["kind"], "gap");
    assert_eq!(journal[0]["ts"], utc("11:00:00"));
    assert!(journal[0].get("runId").is_none());
    assert!(
        window.verify()["unchecked"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| { note.as_str().unwrap().contains("recorded price gap") })
    );
    assert!(selected("08:30:00", "08:45:00").export().journal.is_empty());
    assert!(selected("10:30:00", "11:30:00").export().journal.is_empty());
}

#[test]
fn verification_flags_zero_cash_fills_and_closes_after_terminal_orders() {
    for terminal in [
        EventKind::OrderCancelled {
            order_id: "order,1".into(),
        },
        EventKind::OrderNotFilled {
            order_id: "order,1".into(),
            reason: NonFillReason::Slippage,
            block: None,
        },
    ] {
        let mut invalid_fill = fill(100.0);
        if let EventKind::OrderFilled { fee_usd, .. } = &mut invalid_fill {
            *fee_usd = 0.0;
        }
        let (events, book) = load_journal(&[
            start(),
            event("08:03:00", order("order,1", 100.0, 100.0, 1.0)),
            event("08:04:00", terminal),
            event("08:05:00", invalid_fill),
            event(
                "08:06:00",
                EventKind::PositionClosed(close(100.0, 100.0, 0.0, 0.0)),
            ),
        ]);
        let tape = PriceTape::default();
        let window = Window::parse(Some(&utc("08:04:30")), None).unwrap();
        let verify = report(&events, &book, &tape, window, "08:10:00").verify();
        assert_eq!(verify["ok"], false);
        near(&verify["computed"]["balanceUsd"], 1000.0);
        let mismatches = verify["mismatches"].as_array().unwrap();
        assert_eq!(mismatches.len(), 2);
        assert_eq!(mismatches[0]["field"], "orderId");
        assert_eq!(mismatches[0]["kind"], "order_filled");
        assert_eq!(mismatches[0]["orderId"], "order,1");
        assert_eq!(mismatches[1]["field"], "positionId");
        assert_eq!(mismatches[1]["kind"], "position_closed");
        assert_eq!(mismatches[1]["positionId"], "position-1");
    }
}

#[test]
fn reports_and_verification_use_remaining_collateral_and_the_payout_cap() {
    use crate::paper::rules::{RuleParams, close_position};

    // Derive entry prices for each gain from the same recorded Keeper mark.
    let write: PriceWrite = serde_json::from_str(
        r#"{"market":"BTC/USD","price":48013.85,"block":51882414,"ts":"2026-12-10T08:44:18.587475Z"}"#,
    ).unwrap();
    let tape = PriceTape::new([write.clone()]).unwrap();
    let params = RuleParams::from_quote(
        &json!({"min_leverage":"1", "max_leverage":"100"}),
        0,
        json!({"min_position_size_usd":"2000000000", "open_fee_p":"0.0005", "close_fee_p":"0.0005", "trigger_order_fee_p":"0.0001"}),
    ).unwrap();

    for (open_fee, gain, expected_profit) in
        [(0.0, 0.25, 900.0), (5.0, 0.25, 855.0), (5.0, 0.17, 807.5)]
    {
        let entry = write.price / (1.0 + gain);
        let mut fill = fill(entry);
        let EventKind::OrderFilled { fee_usd, .. } = &mut fill else {
            unreachable!()
        };
        *fee_usd = open_fee;
        let mut events = vec![
            start(),
            event("08:25:00", order("order,1", entry, 100.0, 50.0)),
            event("08:30:00", fill),
        ];
        let (journal, book) = load_journal(&events);
        let open = report(&journal, &book, &tape, Window::default(), "08:45:00");
        let pnl = open.pnl(Some(GroupBy::Market));
        let equity = 1000.0 - open_fee + expected_profit;
        near(&pnl["unrealizedPnlUsd"], expected_profit);
        near(&pnl["groups"][0]["unrealizedPnlUsd"], expected_profit);
        near(&open.equity(Interval::Hour)[0]["equityUsd"], equity);
        near(&open.stats()["returnPct"], (equity - 1000.0) / 10.0);

        let position = &book.current_run("local").unwrap().positions["position-1"];
        let settlement = close_position(position, &write, CloseType::User, &params).unwrap();
        near(&json!(settlement.pnl_usd), expected_profit);
        let close_fee = settlement.fee_usd;
        events.push(event("08:46:00", EventKind::PositionClosed(settlement)));
        let (journal, book) = load_journal(&events);
        let closed = report(&journal, &book, &tape, Window::default(), "08:47:00");
        let verify = closed.verify();
        assert_eq!(verify["ok"], true, "{verify}");
        near(&verify["computed"]["realizedPnlUsd"], expected_profit);
        near(&closed.pnl(None)["realizedPnlUsd"], expected_profit);
        near(&closed.stats()["maxDrawdownUsd"], open_fee.max(close_fee));
    }
}
