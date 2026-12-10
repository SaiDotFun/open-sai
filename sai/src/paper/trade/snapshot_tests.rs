use super::*;

#[test]
fn paper_snapshot_resolves_btc_by_symbol_and_usdc_market_id() {
    let data: Value =
        serde_json::from_str(include_str!("fixtures/btc-keeper-snapshot.json")).unwrap();
    for market in ["btc", "0", "000"] {
        let snapshot = parse_snapshot(
            data["markets"].as_object().unwrap(),
            data["prices"].as_object().unwrap(),
            market,
        )
        .unwrap();
        assert_eq!(snapshot.market, "BTC");
        assert_eq!(snapshot.price, 47959.3);
        assert_eq!(snapshot.block, 51882248);
        assert_eq!(snapshot.market_id, 0);
        assert_eq!(snapshot.token_id, 3);
    }
}

#[test]
fn review_5_clamps_the_130_tp_to_118_on_a_100_entry_at_50x() {
    let book = position_book();
    let run = book.current_run("local").unwrap();
    let snapshot = synthetic_snapshot(true);
    let event = Change::Tpsl {
        tp: PricePatch::Set(130.0),
        sl: PricePatch::Keep,
    }
    .apply(run, "position", &snapshot, None)
    .unwrap();
    assert!(matches!(
        event,
        EventKind::TpslChanged {
            tp: Some(118.0),
            ..
        }
    ));
}

#[test]
fn review_1_partial_close_rejects_a_closed_market() {
    let book = position_book();
    let run = book.current_run("local").unwrap();
    let snapshot = synthetic_snapshot(false);
    assert_eq!(
        Change::Close(25)
            .apply(run, "position", &snapshot, None)
            .unwrap_err()
            .message,
        "Paper market is closed"
    );
    assert!(matches!(
        Change::Close(100)
            .apply(run, "position", &snapshot, None)
            .unwrap(),
        EventKind::CloseRequested { percent: 100, .. }
    ));
}

#[test]
fn review_2_placement_uses_51885754_when_the_quote_is_at_51885748() {
    let home = tempfile::tempdir().unwrap();
    let paths = sai_core::paper::journal::PaperPaths::new(home.path());
    std::fs::create_dir_all(&paths.engine).unwrap();
    std::fs::write(
        &paths.engine_status,
        json!({
            "pid": 1, "version": "test", "startedAt": "2026-12-10T09:34:30Z",
            "heartbeatAt": "2026-12-10T09:34:33Z", "lastWriteBlock": 51885754,
            "lastWriteAt": "2026-12-10T09:34:32.936952Z", "marketsWatched": ["BTC"],
            "openOrders": 0, "openPositions": 0,
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(placement_block(&paths, 51885748, None).unwrap(), 51885754);
    assert_eq!(placement_block(&paths, 51885755, None).unwrap(), 51885755);
    assert_eq!(
        placement_block(&paths, 51887549, Some(51887555)).unwrap(),
        51887555
    );
}

fn position_book() -> PaperBook {
    let home = tempfile::tempdir().unwrap();
    let paths = sai_core::paper::journal::PaperPaths::new(home.path());
    seed_position(&paths, events::Side::Long, 100.0, 50.0, None, Some(99.0));
    fold(&sai_core::paper::journal::read(&paths).unwrap())
}

fn seed_position(
    paths: &sai_core::paper::journal::PaperPaths,
    side: events::Side,
    entry_price: f64,
    leverage: f64,
    tp: Option<f64>,
    sl: Option<f64>,
) {
    use sai_core::paper::events::RunSource;

    let event = |kind| Event::new("local", "run", events::Origin::Cli, kind);
    sai_core::paper::journal::append(
        paths,
        &[
            event(EventKind::RunStarted {
                capital_usd: 1000.0,
                relay_delay_blocks: 2,
                source: RunSource::Init,
            }),
            event(EventKind::OrderPlaced(Order {
                order_id: "order".into(),
                market: "BTC".into(),
                side,
                market_id: None,
                order_type: events::OrderType::Market,
                collateral_usd: 100.0,
                leverage,
                trigger_price: None,
                slippage_pct: 1.0,
                tp,
                requested_tp: None,
                sl,
                reference_price: entry_price,
                placed_block: 10,
                reason: None,
            })),
            event(EventKind::OrderFilled {
                order_id: "order".into(),
                position_id: "position".into(),
                price: entry_price,
                block: 13,
                fee_usd: 0.0,
                fill_slippage_usd: 0.0,
            }),
        ],
    )
    .unwrap();
}

#[test]
fn review_round_2_20x_to_50x_caps_btc_tp_at_56452_557_and_keeps_sl_armed() {
    use sai_core::paper::journal::{PaperPaths, append, read};

    for margin_remove in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let paths = PaperPaths::new(home.path());
        seed_position(
            &paths,
            events::Side::Long,
            47_841.15,
            20.0,
            Some(60_000.0),
            Some(47_500.0),
        );
        let book = fold(&read(&paths).unwrap());
        let previous = &book.current_run("local").unwrap().positions["position"];
        assert!(recapped_take_profit(previous, 16).is_none());
        let mut projected = previous.clone();
        projected.order.leverage = 50.0;
        projected.order.collateral_usd = previous.collateral_at_leverage(50.0);
        let tp_update = recapped_take_profit(&projected, 16);
        let kind = if margin_remove {
            EventKind::MarginChanged {
                position_id: "position".into(),
                collateral_usd: projected.order.collateral_usd,
                leverage: Some(50.0),
                tp_update,
            }
        } else {
            EventKind::LeverageChanged {
                position_id: "position".into(),
                leverage: 50.0,
                tp_update,
            }
        };
        let mut change = Event::new("local", "run", events::Origin::Cli, kind);
        change.intent = Some(MutationIntent {
            intent_key: "edit".into(),
            reference_price: 47_841.15,
            placed_block: 16,
            reason: None,
        });
        let events = trade_events(book.current_run("local").unwrap(), change, 16).unwrap();
        assert_eq!(events.len(), 1);
        append(&paths, &events).unwrap();
        let book = fold(&read(&paths).unwrap());
        let position = &book.current_run("local").unwrap().positions["position"];
        assert_eq!(position.order.leverage, 50.0);
        assert_eq!(position.order.collateral_usd, 40.0);
        assert!((position.order.tp.unwrap() - 56_452.557).abs() < 1e-9);
        assert_eq!(position.tp_armed_block, 16);
        assert_eq!(position.sl_armed_block, previous.sl_armed_block);
        assert_eq!(position.order.sl, previous.order.sl);
    }
}

#[test]
fn review_round_3_resizes_clear_the_43084_stop_and_keep_it_cleared() {
    use sai_core::paper::journal::{PaperPaths, read};

    for by_margin in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let paths = PaperPaths::new(home.path());
        let entry = 47_871.25;
        let tp = Some(50_000.0);
        seed_position(&paths, events::Side::Long, entry, 5.0, tp, Some(43_084.0));

        for (block, leverage, collateral) in [(16, 20.0, 25.0), (19, 5.0, 100.0)] {
            update(&paths, |events| {
                let book = fold(events);
                let run = book.current_run("local").unwrap();
                let kind = if by_margin {
                    EventKind::MarginChanged {
                        position_id: "position".into(),
                        collateral_usd: collateral,
                        leverage: Some(leverage),
                        tp_update: None,
                    }
                } else {
                    EventKind::LeverageChanged {
                        position_id: "position".into(),
                        leverage,
                        tp_update: None,
                    }
                };
                let mut resize = Event::new("local", "run", events::Origin::Cli, kind);
                resize.intent = Some(MutationIntent {
                    intent_key: block.to_string(),
                    reference_price: entry,
                    placed_block: block,
                    reason: None,
                });
                let events = trade_events(run, resize.clone(), block).unwrap();
                assert_eq!(events.last(), Some(&resize));
                if block == 16 {
                    assert_eq!(events.len(), 2);
                    assert!(events[0].intent.is_none());
                    assert!(matches!(
                        events[0].kind,
                        EventKind::TpslChanged {
                            sl: None,
                            sl_armed_block: Some(16),
                            tp_armed_block: None,
                            ..
                        }
                    ));
                } else {
                    assert_eq!(events.len(), 1);
                }
                Ok((events, ()))
            })
            .unwrap();

            let book = fold(&read(&paths).unwrap());
            let position = &book.current_run("local").unwrap().positions["position"];
            assert_eq!(position.order.leverage, leverage);
            assert_eq!(position.order.collateral_usd, collateral);
            assert_eq!(position.order.sl, None);
            assert_eq!(position.order.tp, tp);
            assert_eq!(position.tp_armed_block, 13);
        }
    }
}

#[test]
fn review_round_3_rejects_a_resize_with_a_profitable_stop() {
    use sai_core::paper::journal::{PaperPaths, read};

    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    seed_position(
        &paths,
        events::Side::Long,
        47_871.25,
        5.0,
        None,
        Some(48_000.0),
    );
    let book = fold(&read(&paths).unwrap());
    let resize = Event::new(
        "local",
        "run",
        events::Origin::Cli,
        EventKind::LeverageChanged {
            position_id: "position".into(),
            leverage: 10.0,
            tp_update: None,
        },
    );
    let error = trade_events(book.current_run("local").unwrap(), resize, 16).unwrap_err();
    assert_eq!(error.code, Code::InvalidRequest);
}

#[test]
fn review_round_4_rejects_a_resize_with_47882_10_tp_on_a_47874_95_short() {
    use sai_core::paper::journal::{PaperPaths, append, read};

    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    seed_position(&paths, events::Side::Short, 47_874.95, 5.0, None, None);
    let book = fold(&read(&paths).unwrap());
    let snapshot = Snapshot {
        price: 47_889.25,
        ..synthetic_snapshot(true)
    };
    let edit = Change::Tpsl {
        tp: PricePatch::Set(47_882.10),
        sl: PricePatch::Keep,
    }
    .apply(
        book.current_run("local").unwrap(),
        "position",
        &snapshot,
        None,
    )
    .unwrap();
    let event = |kind| Event::new("local", "run", events::Origin::Cli, kind);
    append(&paths, &[event(edit)]).unwrap();

    let book = fold(&read(&paths).unwrap());
    let run = book.current_run("local").unwrap();
    assert_eq!(run.positions["position"].order.tp, Some(47_882.10));
    for resize in [
        EventKind::LeverageChanged {
            position_id: "position".into(),
            leverage: 10.0,
            tp_update: None,
        },
        EventKind::MarginChanged {
            position_id: "position".into(),
            collateral_usd: 50.0,
            leverage: Some(10.0),
            tp_update: None,
        },
    ] {
        let error = trade_events(run, event(resize), 16).unwrap_err();
        assert_eq!(error.code, Code::InvalidRequest);
        assert_eq!(
            error.message,
            "Take-profit is on the wrong side of the price"
        );
    }
}

fn synthetic_snapshot(is_open: bool) -> Snapshot {
    Snapshot {
        market_id: 0,
        token_id: 3,
        market: "BTC".into(),
        price: 101.0,
        block: 14,
        is_open,
        min_size: 1.0,
    }
}
