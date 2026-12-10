use serde_json::json;

use crate::paper::{
    events::RunSource,
    journal::{PaperPaths, append, read},
    state::fold,
};

use super::*;

// BTC writes from the public Keeper subscription on 2026-12-10. The fixture
// preserves the observed prices, blocks, and timestamps.
fn write(block_suffix: u64) -> PriceWrite {
    include_str!("btc-writes.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<PriceWrite>(line).unwrap())
        .find(|write| write.block == 51882100 + block_suffix)
        .unwrap_or_else(|| panic!("missing BTC write with block suffix {block_suffix}"))
}

fn params() -> RuleParams {
    RuleParams::from_quote(
        &json!({"min_leverage":"1", "max_leverage":"100"}),
        0,
        json!({
            "min_position_size_usd":"2000000000",
            "open_fee_p":"0.0005",
            "close_fee_p":"0.0005",
            "trigger_order_fee_p":"0.0001",
        }),
    )
    .unwrap()
}

fn order(id: &str, side: Side, order_type: OrderType) -> Order {
    Order {
        order_id: id.into(),
        market_id: None,
        market: "BTC".into(),
        side,
        order_type,
        collateral_usd: 100.0,
        leverage: 10.0,
        trigger_price: None,
        slippage_pct: 0.1,
        tp: None,
        requested_tp: None,
        sl: None,
        reference_price: write(44).price,
        placed_block: write(44).block,
        reason: None,
    }
}

fn position(id: &str, side: Side, entry_price: f64) -> Position {
    let entry = write(38);
    let mut fill = event(EventKind::OrderFilled {
        order_id: id.into(),
        position_id: id.into(),
        price: entry_price,
        block: entry.block,
        fee_usd: 0.5,
        fill_slippage_usd: 0.0,
    });
    fill.ts = entry.ts;
    let book = fold(&[
        event(EventKind::RunStarted {
            capital_usd: 1_000.0,
            relay_delay_blocks: 2,
            source: RunSource::Init,
        }),
        event(EventKind::OrderPlaced(order(id, side, OrderType::Market))),
        fill,
    ]);
    book.current_run("local").unwrap().positions[id].clone()
}

fn event(kind: EventKind) -> Event {
    Event::new("local", "run-1", Origin::Cli, kind)
}

fn journal(
    capital_usd: f64,
    relay_delay_blocks: u64,
    orders: Vec<Order>,
    positions: Vec<Position>,
) -> (tempfile::TempDir, PaperPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(dir.path());
    let mut events = vec![event(EventKind::RunStarted {
        capital_usd,
        relay_delay_blocks,
        source: RunSource::Init,
    })];
    events.extend(
        orders
            .into_iter()
            .map(|order| event(EventKind::OrderPlaced(order))),
    );
    for position in positions {
        events.push(event(EventKind::OrderPlaced(position.order.clone())));
        events.push(event(EventKind::OrderFilled {
            order_id: position.order.order_id,
            position_id: position.id.clone(),
            price: position.entry_price,
            block: position.opened_block,
            fee_usd: position.open_fee_usd,
            fill_slippage_usd: position.fill_slippage_usd,
        }));
        if position.armed_block != position.opened_block {
            events.push(event(EventKind::TpslChanged {
                position_id: position.id,
                tp: position.order.tp,
                sl: position.order.sl,
                armed_block: position.armed_block,
                tp_armed_block: None,
                sl_armed_block: None,
            }));
        }
    }
    append(&paths, &events).unwrap();
    (dir, paths)
}

fn book(orders: Vec<Order>, positions: Vec<Position>) -> PaperBook {
    let (_dir, paths) = journal(1_000.0, 2, orders, positions);
    fold(&read(&paths).unwrap())
}

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-8, "{actual} != {expected}");
}

#[test]
fn validates_orders_against_market_bounds_and_free_balance() {
    let book = book(
        vec![order("reserved", Side::Long, OrderType::Market)],
        vec![],
    );
    let run = book.current_run("local").unwrap();
    let params = params();
    let valid = order("new", Side::Long, OrderType::Market);
    type InvalidCase = (fn(&mut Order), &'static str);
    let cases: [InvalidCase; 9] = [
        (|o| o.leverage = 0.9, "Leverage is outside"),
        (|o| o.leverage = 100.1, "Leverage is outside"),
        (|o| o.collateral_usd = 10.99, "Collateral is below"),
        (|o| o.collateral_usd = 901.0, "Insufficient free"),
        (|o| o.reference_price = f64::NAN, "Reference price"),
        (|o| o.slippage_pct = -0.1, "Slippage must be"),
        (|o| o.order_type = OrderType::Stop, "Limit and stop orders"),
        (|o| o.tp = Some(o.reference_price), "Take-profit"),
        (|o| o.sl = Some(o.reference_price + 1.0), "Stop-loss"),
    ];
    for (change, message) in cases {
        let mut invalid = valid.clone();
        change(&mut invalid);
        assert!(
            validate_order(run, &invalid, &params)
                .unwrap_err()
                .message
                .starts_with(message)
        );
    }
    for (leverage, collateral_usd) in [(1.0, 11.0), (100.0, 900.0)] {
        validate_order(
            run,
            &Order {
                leverage,
                collateral_usd,
                ..valid.clone()
            },
            &params,
        )
        .unwrap();
    }
}

#[test]
fn uses_the_group_bounds_and_nonzero_pair_cap() {
    let fees = json!({"min_position_size_usd":"2000000000", "open_fee_p":"0.0005", "close_fee_p":"0.0005", "trigger_order_fee_p":"0.0001"});
    for (cap, expected) in [(0, 100.0), (25, 25.0), (150, 100.0)] {
        let params = RuleParams::from_quote(
            &json!({"min_leverage":"2", "max_leverage":"100"}),
            cap * 10u128.pow(18),
            fees.clone(),
        )
        .unwrap();
        assert_eq!(params.min_leverage, 2.0);
        assert_eq!(params.max_leverage, expected);
        assert_eq!(params.min_collateral_usd, 11.0);
    }
}

#[test]
fn checks_tpsl_against_the_resting_entry_price_for_each_side() {
    let book = book(vec![], vec![]);
    let run = book.current_run("local").unwrap();
    for (side, tp, sl) in [
        (Side::Long, 48131.0, 48129.0),
        (Side::Short, 48129.0, 48131.0),
    ] {
        let mut order = order("entry", side, OrderType::Limit);
        order.trigger_price = Some(48130.0);
        order.tp = Some(tp);
        order.sl = Some(sl);
        validate_order(run, &order, &params()).unwrap();
        order.tp = Some(sl);
        order.sl = Some(tp);
        assert!(validate_order(run, &order, &params()).is_err());
    }
}

#[test]
fn market_uses_the_first_write_strictly_after_delay_and_checks_slippage() {
    for (side, slippage_pct, should_fill) in [
        (Side::Long, 0.01, true),
        (Side::Short, 0.01, false),
        (Side::Short, 0.1, true),
    ] {
        let order = Order {
            slippage_pct,
            ..order("market", side, OrderType::Market)
        };
        let book = book(vec![order], vec![]);
        let mut triggers = TriggerState::default();
        assert!(on_price(&book, &write(46), &params(), &mut triggers).is_empty());
        let eligible = write(48);
        let events = on_price(&book, &eligible, &params(), &mut triggers);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].ts, eligible.ts);
        assert_eq!(events[0].origin, Origin::Engine);
        match (&events[0].kind, should_fill) {
            (
                EventKind::OrderFilled {
                    price,
                    block,
                    fee_usd,
                    fill_slippage_usd,
                    ..
                },
                true,
            ) => {
                assert_eq!(
                    (*price, *block, *fee_usd),
                    (eligible.price, eligible.block, 0.5)
                );
                assert_eq!(fill_slippage_usd.is_sign_negative(), side == Side::Long);
            }
            (
                EventKind::OrderNotFilled {
                    reason: NonFillReason::Slippage,
                    block,
                    ..
                },
                false,
            ) => assert_eq!(*block, Some(eligible.block)),
            (kind, _) => panic!("unexpected outcome: {kind:?}"),
        }
    }
}

#[test]
fn limit_and_stop_orders_fill_at_the_trigger_after_confirming() {
    for (order_type, side, trigger, blocks) in [
        (OrderType::Stop, Side::Long, 48133.0, [38, 40, 42]),
        (OrderType::Limit, Side::Short, 48133.0, [38, 40, 42]),
        (OrderType::Stop, Side::Short, 48128.0, [44, 46, 48]),
        (OrderType::Limit, Side::Long, 48128.0, [44, 46, 48]),
    ] {
        let order = Order {
            placed_block: write(blocks[0]).block,
            trigger_price: Some(trigger),
            ..order("entry", side, order_type)
        };
        let book = book(vec![order], vec![]);
        let mut triggers = TriggerState::default();
        for block in &blocks[..2] {
            assert!(on_price(&book, &write(*block), &params(), &mut triggers).is_empty());
        }
        let confirm = write(blocks[2]);
        let events = on_price(&book, &confirm, &params(), &mut triggers);
        assert_eq!(on_price(&book, &confirm, &params(), &mut triggers), events);
        let [
            Event {
                kind:
                    EventKind::OrderFilled {
                        price,
                        block,
                        fee_usd,
                        fill_slippage_usd,
                        ..
                    },
                ..
            },
        ] = events.as_slice()
        else {
            panic!("expected a trigger fill: {events:?}");
        };
        assert_eq!(
            (*price, *block, *fee_usd, *fill_slippage_usd),
            (trigger, confirm.block, 0.6, 0.0)
        );
        assert_ne!(*price, confirm.price);
    }
}

#[test]
fn a_zero_delay_run_allows_resting_entries_on_the_placement_block() {
    let placed = write(46);
    let order = Order {
        placed_block: placed.block,
        trigger_price: Some(48128.0),
        ..order("entry", Side::Long, OrderType::Limit)
    };
    let (_dir, paths) = journal(1_000.0, 0, vec![order], vec![]);
    let book = fold(&read(&paths).unwrap());
    let events = on_price(&book, &placed, &params(), &mut TriggerState::default());
    assert!(matches!(
        events.as_slice(),
        [Event {
            kind: EventKind::OrderFilled { price: 48128.0, .. },
            ..
        }]
    ));
}

#[test]
fn a_one_block_dip_clears_the_crossing_and_a_later_gap_fills_at_the_stop() {
    let mut dip_order = order("dip", Side::Short, OrderType::Stop);
    dip_order.trigger_price = Some(48105.0);
    let book_dip = book(vec![dip_order], vec![]);
    let mut triggers = TriggerState::default();
    assert_eq!(write(73).block, write(72).block + 1);
    for block in [70, 72, 73, 75] {
        assert!(on_price(&book_dip, &write(block), &params(), &mut triggers).is_empty());
    }

    let order = Order {
        trigger_price: Some(48120.0),
        ..order("gap", Side::Short, OrderType::Stop)
    };
    let book = book(vec![order], vec![]);
    let mut triggers = TriggerState::default();
    for block in [63, 65, 67] {
        assert!(on_price(&book, &write(block), &params(), &mut triggers).is_empty());
    }
    let events = on_price(&book, &write(69), &params(), &mut triggers);
    assert!(matches!(
        events.as_slice(),
        [Event {
            kind: EventKind::OrderFilled { price: 48120.0, .. },
            ..
        }]
    ));
}

#[test]
fn tpsl_waits_for_writes_after_arming_and_settles_at_the_trigger() {
    for (side, close_type, entry, trigger) in [
        (Side::Long, CloseType::Sl, 48140.0, 48132.0),
        (Side::Short, CloseType::Tp, 48140.0, 48132.0),
        (Side::Short, CloseType::Sl, 48125.0, 48130.0),
        (Side::Long, CloseType::Tp, 48125.0, 48130.0),
    ] {
        let mut position = position("p", side, entry);
        let (armed, first, confirm) = if entry > trigger {
            (44, 46, 48)
        } else {
            (40, 42, 44)
        };
        position.armed_block = write(armed).block;
        match close_type {
            CloseType::Tp => position.order.tp = Some(trigger),
            CloseType::Sl => position.order.sl = Some(trigger),
            _ => unreachable!(),
        }
        let expected_pnl = unrealized_pnl_usd(&position, trigger);
        let book = book(vec![], vec![position]);
        let mut triggers = TriggerState::default();
        for write in [write(armed), write(first)] {
            assert!(on_price(&book, &write, &params(), &mut triggers).is_empty());
        }
        let confirm_write = write(confirm);
        let events = on_price(&book, &confirm_write, &params(), &mut triggers);
        let [
            Event {
                kind: EventKind::PositionClosed(close),
                ..
            },
        ] = events.as_slice()
        else {
            panic!("expected a triggered close: {events:?}");
        };
        assert_eq!(
            (close.close_type, close.price, close.block),
            (close_type, trigger, confirm_write.block)
        );
        assert_eq!(close.fee_usd, 0.597);
        near(close.pnl_usd, expected_pnl);
    }
}

#[test]
fn liquidation_wins_over_a_confirmed_stop_loss_and_precedes_entries() {
    let mut liquidated = position("liq", Side::Long, 48513.65);
    liquidated.order.leverage = 100.0;
    liquidated.order.sl = Some(48128.0);
    liquidated.open_fee_usd = 5.0;
    let liq_price = liquidation_price(&liquidated).unwrap();
    assert!(write(46).price > liq_price);
    assert!(write(48).price < liq_price);
    let mut exit = position("exit", Side::Short, 48140.0);
    exit.order.tp = Some(48128.0);
    let entry = Order {
        trigger_price: Some(48128.0),
        ..order("limit", Side::Long, OrderType::Limit)
    };
    let market = order("market", Side::Long, OrderType::Market);
    let book = book(vec![entry, market], vec![exit, liquidated]);
    let mut triggers = TriggerState::default();
    assert!(on_price(&book, &write(46), &params(), &mut triggers).is_empty());
    let events = on_price(&book, &write(48), &params(), &mut triggers);
    let [
        EventKind::PositionClosed(liquidation),
        EventKind::OrderFilled {
            order_id: limit, ..
        },
        EventKind::PositionClosed(tp),
        EventKind::OrderFilled {
            order_id: market, ..
        },
    ] = events.iter().map(|event| &event.kind).collect::<Vec<_>>()[..]
    else {
        panic!("incorrect event order: {events:?}");
    };
    assert_eq!(
        (
            liquidation.close_type,
            liquidation.price,
            liquidation.fee_usd
        ),
        (CloseType::Liquidation, write(48).price, 9.5)
    );
    assert_eq!(
        (limit.as_str(), tp.close_type, market.as_str()),
        ("limit", CloseType::Tp, "market")
    );
}

#[test]
fn close_fees_and_losses_settle_against_remaining_collateral() {
    for (side, entry) in [(Side::Long, 60000.0), (Side::Short, 40000.0)] {
        let position = position("p", side, entry);
        let outcome =
            close_position(&position, &write(48), CloseType::Liquidation, &params()).unwrap();
        assert_eq!(outcome.fee_usd, 9.95);
        near(outcome.pnl_usd, -89.55);
    }
    let position = position("p", Side::Long, write(46).price);
    let outcome = close_position(&position, &write(48), CloseType::User, &params()).unwrap();
    assert_eq!(outcome.fee_usd, 0.4975);
    near(
        outcome.pnl_usd,
        (write(48).price / write(46).price - 1.0) * 995.0,
    );
}

#[test]
fn a_fully_funded_order_keeps_zero_free_cash_after_the_opening_fee() {
    let order = order("fully-funded", Side::Long, OrderType::Market);
    let (_dir, paths) = journal(order.collateral_usd, 2, vec![], vec![]);
    let params = params();
    let book = fold(&read(&paths).unwrap());
    validate_order(book.current_run("local").unwrap(), &order, &params).unwrap();
    append(&paths, &[event(EventKind::OrderPlaced(order))]).unwrap();

    let book = fold(&read(&paths).unwrap());
    let events = on_price(&book, &write(48), &params, &mut TriggerState::default());
    append(&paths, &events).unwrap();
    let book = fold(&read(&paths).unwrap());
    let run = book.current_run("local").unwrap();
    assert!(run.orders.is_empty());
    assert_eq!(run.positions.len(), 1);
    assert_eq!(
        (
            run.balance_usd,
            run.margin_in_use_usd(),
            run.available_usd()
        ),
        (99.5, 99.5, 0.0)
    );
}

#[test]
fn attached_take_profit_caps_at_109_on_a_100_entry_at_100x() {
    let params = params();
    for (reference_price, placed_tp) in [(100.0, 109.0), (99.0, 107.91), (101.0, 110.09)] {
        let mut order = Order {
            reference_price,
            leverage: 100.0,
            slippage_pct: 2.0,
            tp: Some(120.0),
            placed_block: 100,
            ..order("market", Side::Long, OrderType::Market)
        };
        let (_dir, paths) = journal(100.0, 2, vec![], vec![]);
        let book = fold(&read(&paths).unwrap());
        validate_order(book.current_run("local").unwrap(), &order, &params).unwrap();
        cap_attached_take_profit(&mut order);
        append(&paths, &[event(EventKind::OrderPlaced(order))]).unwrap();

        let mut book = fold(&read(&paths).unwrap());
        let resting = &book.current_run("local").unwrap().orders["market"];
        near(resting.tp.unwrap(), placed_tp);

        let mut triggers = TriggerState::default();
        for (block, price, fixture, count) in [
            (103, 100.0, 48, 1),
            (104, 110.0, 63, 0),
            (106, 110.0, 65, 1),
            (107, 100.0, 67, 0),
        ] {
            let mark = PriceWrite {
                price,
                block,
                ..write(fixture)
            };
            let events = on_price(&book, &mark, &params, &mut triggers);
            assert_eq!(events.len(), count, "{events:?}");
            append(&paths, &events).unwrap();
            book = fold(&read(&paths).unwrap());
            if block == 103 {
                let position = &book.current_run("local").unwrap().positions["market"];
                assert_eq!(position.order.tp, Some(109.0));
            }
        }
        let run = book.current_run("local").unwrap();
        assert!(run.positions.is_empty());
        let close = &run.closed_positions[0].close;
        assert_eq!(
            (close.close_type, close.price, close.block),
            (CloseType::Tp, 109.0, 106)
        );
        near(close.pnl_usd, 855.0);
    }
}

#[test]
fn market_fill_rechecks_attached_stop_loss_and_take_profit() {
    for (price, tp, sl) in [
        (96.0, None, Some(98.0)),
        (104.0, Some(102.0), None),
        (98.0, None, Some(98.0)),
        (102.0, Some(102.0), None),
    ] {
        let order = Order {
            reference_price: 100.0,
            slippage_pct: 5.0,
            tp,
            sl,
            ..order("market", Side::Long, OrderType::Market)
        };
        let params = params();
        let (_dir, paths) = journal(100.0, 2, vec![], vec![]);
        let book = fold(&read(&paths).unwrap());
        validate_order(book.current_run("local").unwrap(), &order, &params).unwrap();
        append(&paths, &[event(EventKind::OrderPlaced(order))]).unwrap();

        let book = fold(&read(&paths).unwrap());
        let mark = PriceWrite { price, ..write(48) };
        let events = on_price(&book, &mark, &params, &mut TriggerState::default());
        assert_eq!(events.len(), 1);
        let outcome = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(outcome["kind"], "order_not_filled");
        assert_eq!(outcome["reason"], "invalid_tp_sl");
        append(&paths, &events).unwrap();
        let book = fold(&read(&paths).unwrap());
        let run = book.current_run("local").unwrap();
        assert!(run.orders.is_empty() && run.positions.is_empty());
        assert_eq!(run.available_usd(), 100.0);
    }
}

#[test]
fn resting_entry_rechecks_tpsl_on_confirmation() {
    for (order_type, crossing_price, confirming_price, tp, sl) in [
        (OrderType::Limit, 99.0, 85.0, None, Some(95.0)),
        (OrderType::Stop, 101.0, 110.0, Some(105.0), None),
    ] {
        let order = Order {
            reference_price: 100.0,
            trigger_price: Some(100.0),
            tp,
            sl,
            ..order("resting", Side::Long, order_type)
        };
        let params = params();
        let (_dir, paths) = journal(100.0, 2, vec![], vec![]);
        let book = fold(&read(&paths).unwrap());
        validate_order(book.current_run("local").unwrap(), &order, &params).unwrap();
        append(&paths, &[event(EventKind::OrderPlaced(order))]).unwrap();
        let book = fold(&read(&paths).unwrap());
        assert_eq!(book.current_run("local").unwrap().available_usd(), 0.0);

        let mut triggers = TriggerState::default();
        let crossing = PriceWrite {
            price: crossing_price,
            ..write(46)
        };
        assert!(on_price(&book, &crossing, &params, &mut triggers).is_empty());
        let confirmation = PriceWrite {
            price: confirming_price,
            ..write(48)
        };
        let events = on_price(&book, &confirmation, &params, &mut triggers);
        assert!(events.is_empty(), "{events:?}");
        append(&paths, &events).unwrap();

        let book = fold(&read(&paths).unwrap());
        let run = book.current_run("local").unwrap();
        assert!(run.orders.contains_key("resting") && run.positions.is_empty());
        assert_eq!(run.balance_usd, 100.0);
        assert_eq!(run.available_usd(), 0.0);
        let recovery = PriceWrite {
            price: crossing_price,
            block: confirmation.block + 1,
            ..confirmation
        };
        assert!(on_price(&book, &recovery, &params, &mut triggers).is_empty());
        let before_delay = PriceWrite {
            block: recovery.block + 1,
            ..recovery.clone()
        };
        assert!(on_price(&book, &before_delay, &params, &mut triggers).is_empty());
        let after_delay = PriceWrite {
            block: recovery.block + 2,
            ..recovery
        };
        let events = on_price(&book, &after_delay, &params, &mut triggers);
        assert!(
            matches!(&events[..], [Event {
            kind: EventKind::OrderFilled { order_id, price: 100.0, .. }, ..
        }] if order_id == "resting"),
            "{events:?}"
        );
        append(&paths, &events).unwrap();
        let book = fold(&read(&paths).unwrap());
        let run = book.current_run("local").unwrap();
        assert!(run.orders.is_empty());
        assert_eq!(run.positions["resting"].entry_price, 100.0);
    }
}

#[test]
fn market_fill_accepts_the_exact_slippage_limit() {
    for (side, price, fills) in [
        (Side::Long, 100.2001, true),
        (Side::Long, 100.200100000001, false),
        (Side::Short, 99.9999, true),
        (Side::Short, 99.999899999999, false),
    ] {
        let order = Order {
            reference_price: 100.10,
            slippage_pct: 0.1,
            ..order("market", side, OrderType::Market)
        };
        let book = book(vec![order], vec![]);
        let mark = PriceWrite { price, ..write(48) };
        let events = on_price(&book, &mark, &params(), &mut TriggerState::default());
        match (&events[..], fills) {
            (
                [
                    Event {
                        kind: EventKind::OrderFilled { price: fill, .. },
                        ..
                    },
                ],
                true,
            ) => {
                assert_eq!(*fill, price);
            }
            (
                [
                    Event {
                        kind:
                            EventKind::OrderNotFilled {
                                reason: NonFillReason::Slippage,
                                ..
                            },
                        ..
                    },
                ],
                false,
            ) => {}
            _ => panic!("unexpected slippage outcome at {price}: {events:?}"),
        }
    }
}

#[test]
fn liquidation_at_the_threshold_returns_no_collateral() {
    let position = position("p", Side::Long, 100.0);
    let (_dir, paths) = journal(100.0, 2, vec![], vec![position]);
    let book = fold(&read(&paths).unwrap());
    let mark = PriceWrite {
        price: 91.99,
        ..write(48)
    };
    let events = on_price(&book, &mark, &params(), &mut TriggerState::default());
    let [
        Event {
            kind: EventKind::PositionClosed(close),
            ..
        },
    ] = events.as_slice()
    else {
        panic!("expected liquidation: {events:?}");
    };
    assert_eq!(close.close_type, CloseType::Liquidation);
    assert_eq!((close.pnl_usd, close.fee_usd), (-89.55, 9.95));
    append(&paths, &events).unwrap();
    let book = fold(&read(&paths).unwrap());
    let run = book.current_run("local").unwrap();
    assert_eq!(run.available_usd(), 0.0);
}

#[test]
fn closing_caps_gross_profit_at_nine_times_remaining_collateral() {
    let mut position = position("p", Side::Long, 100.0);
    position.order.leverage = 100.0;
    position.open_fee_usd = 5.0;
    let mark = PriceWrite {
        price: 110.0,
        ..write(48)
    };
    let close = close_position(&position, &mark, CloseType::User, &params()).unwrap();
    assert_eq!((close.pnl_usd, close.fee_usd), (855.0, 4.75));
}

#[test]
fn review_3_leverage_and_margin_reject_liquidation_at_the_projected_size() {
    let mut original = position("long", Side::Long, 100.0);
    original.order.leverage = 5.0;
    original.open_fee_usd = 0.0;
    let (_dir, paths) = journal(1000.0, 2, vec![], vec![original]);
    let book = fold(&read(&paths).unwrap());
    let original = &book.current_run("local").unwrap().positions["long"];
    assert!(validate_position_change(original, 90.0, &params()).is_ok());

    let mut leverage_edit = original.clone();
    leverage_edit.order.collateral_usd = original.collateral_at_leverage(20.0);
    leverage_edit.order.leverage = 20.0;
    assert_eq!(leverage_edit.order.collateral_usd, 25.0);

    let mut margin_edit = original.clone();
    margin_edit.order.collateral_usd = 25.0;
    margin_edit.order.leverage = original.leverage_at_collateral(25.0);
    for projection in [leverage_edit, margin_edit] {
        assert!(validate_position_change(&projection, 90.0, &params()).is_err());
        let threshold = liquidation_price(&projection).unwrap();
        assert!(validate_position_change(&projection, threshold, &params()).is_err());
        assert!(validate_position_change(&projection, 100.0, &params()).is_ok());
    }

    let mut over_limit = original.clone();
    over_limit.order.leverage = 101.0;
    assert!(
        validate_position_change(&over_limit, 100.0, &params())
            .unwrap_err()
            .message
            .contains("market limits")
    );
}

#[test]
fn review_4_tp_only_edit_preserves_sl_crossing_until_b_plus_two() {
    let mut position = position("long", Side::Long, 100.0);
    position.order.leverage = 2.0;
    position.order.tp = Some(130.0);
    position.order.sl = Some(95.0);
    let (_dir, paths) = journal(1000.0, 2, vec![], vec![position]);
    let book = fold(&read(&paths).unwrap());
    let mut triggers = TriggerState::default();
    let crossing = PriceWrite {
        price: 94.0,
        ..write(46)
    };
    assert!(on_price(&book, &crossing, &params(), &mut triggers).is_empty());
    append(
        &paths,
        &[event(EventKind::TpslChanged {
            position_id: "long".into(),
            tp: Some(125.0),
            sl: Some(95.0),
            armed_block: crossing.block + 1,
            tp_armed_block: Some(crossing.block + 1),
            sl_armed_block: None,
        })],
    )
    .unwrap();
    let book = fold(&read(&paths).unwrap());
    let confirmation = PriceWrite {
        block: crossing.block + 2,
        ..crossing
    };
    let events = on_price(&book, &confirmation, &params(), &mut triggers);
    assert!(matches!(
        &events[..],
        [Event {
            kind: EventKind::PositionClosed(Close {
                close_type: CloseType::Sl,
                price: 95.0,
                ..
            }),
            ..
        }]
    ));
}

#[test]
fn review_1_full_and_partial_closes_fill_at_the_first_write_after_two_blocks() {
    for percent in [100, 25] {
        let mut position = position("btc", Side::Long, 48_000.0);
        position.order.leverage = 2.0;
        let (_dir, paths) = journal(1000.0, 2, vec![], vec![position]);
        let placement = write(46);
        let mut request = event(EventKind::CloseRequested {
            position_id: "btc".into(),
            percent,
        });
        request.intent = Some(crate::paper::events::MutationIntent {
            intent_key: "close".into(),
            reference_price: placement.price,
            placed_block: placement.block,
            reason: None,
        });
        append(&paths, &[request]).unwrap();
        let book = fold(&read(&paths).unwrap());
        let mut triggers = TriggerState::default();
        assert!(on_price(&book, &placement, &params(), &mut triggers).is_empty());
        let at_delay = PriceWrite {
            block: placement.block + 2,
            ..write(48)
        };
        assert!(on_price(&book, &at_delay, &params(), &mut triggers).is_empty());
        let next = write(63);
        let events = on_price(&book, &next, &params(), &mut triggers);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].origin, Origin::Engine);
        assert_eq!(events[0].intent.as_ref().unwrap().intent_key, "close");
        let close = match (&events[0].kind, percent) {
            (EventKind::PositionClosed(close), 100)
            | (EventKind::PositionPartiallyClosed(close), 25) => close,
            _ => panic!("unexpected close: {:?}", events[0].kind),
        };
        assert_eq!(close.block, next.block);
        assert_eq!(close.price, next.price);
        assert_eq!(close.collateral_usd, f64::from(percent));
        append(&paths, &events).unwrap();
        let book = fold(&read(&paths).unwrap());
        let run = book.current_run("local").unwrap();
        assert!(run.pending_closes.is_empty());
        assert_eq!(
            run.positions
                .get("btc")
                .map(|position| position.order.collateral_usd),
            (percent == 25).then_some(75.0)
        );
    }
}

#[test]
fn review_8_two_markets_for_one_token_use_the_requested_market_fee() {
    let mut first = order("first", Side::Long, OrderType::Market);
    first.market_id = Some(0);
    let second = Order {
        order_id: "second".into(),
        market_id: Some(7),
        ..first.clone()
    };
    let (_dir, paths) = journal(1000.0, 2, vec![first, second], vec![]);
    let book = fold(&read(&paths).unwrap());
    let mark = write(48);
    let other_params = RuleParams::from_quote(
        &json!({"min_leverage":"1","max_leverage":"100"}),
        0,
        json!({"min_position_size_usd":"2000000000","open_fee_p":"0.001",
             "close_fee_p":"0.0005","trigger_order_fee_p":"0.0001"}),
    )
    .unwrap();
    let mut triggers = TriggerState::default();
    for (id, params, key, fee) in [
        (0, params(), "first", 0.5),
        (7, other_params, "second", 1.0),
    ] {
        let fills = on_market_price(&book, &mark, &params, &mut triggers, Some(id), id == 0);
        assert!(
            matches!(&fills[..], [Event {
            kind: EventKind::OrderFilled { order_id, fee_usd, .. }, ..
        }] if order_id == key && *fee_usd == fee),
            "{fills:?}"
        );
    }
}

#[test]
fn review_2_first_snapshot_cannot_fill_from_the_reviewers_pre_placement_timestamp() {
    let (_dir, paths) = journal(1000.0, 2, vec![], vec![]);
    let mut order = order("new", Side::Long, OrderType::Market);
    order.market_id = Some(0);
    order.placed_block = 51885748;
    let mut placement = event(EventKind::OrderPlaced(order));
    placement.ts = "2026-12-10T09:34:33.326Z".into();
    append(&paths, &[placement]).unwrap();
    let book = fold(&read(&paths).unwrap());
    let older = PriceWrite {
        block: 51885754,
        ts: "2026-12-10T09:34:32.936952Z".into(),
        ..write(44)
    };
    let mut triggers = TriggerState::default();
    assert!(on_market_price(&book, &older, &params(), &mut triggers, Some(0), true).is_empty());
    let next = PriceWrite {
        block: 51885755,
        ts: "2026-12-10T09:34:33.327Z".into(),
        ..older
    };
    assert!(matches!(
        &on_market_price(&book, &next, &params(), &mut triggers, Some(0), true)[..],
        [Event {
            kind: EventKind::OrderFilled {
                block: 51885755,
                ..
            },
            ..
        }]
    ));
}

#[test]
fn review_round_2_epoch_writes_obey_the_open_and_close_admission_blocks() {
    let params = params();
    let mut triggers = TriggerState::default();
    let (_dir, paths) = journal(1000.0, 2, vec![], vec![]);
    let mut order = order("btc", Side::Long, OrderType::Market);
    order.market_id = Some(0);
    order.placed_block = 51887555;
    let mut admitted = event(EventKind::OrderPlaced(order));
    admitted.ts = "2026-12-10T10:01:38.054Z".into();
    append(&paths, &[admitted]).unwrap();

    let epoch = |block, seen_at: &str| {
        PriceWrite::from(crate::paper::engine::TapeWrite {
            token: 3,
            symbol: "BTC".into(),
            price: write(44).price,
            block,
            block_ts: Some(DateTime::parse_from_rfc3339("1970-01-01T00:00:00Z").unwrap()),
            seen_at: DateTime::parse_from_rfc3339(seen_at).unwrap(),
        })
    };
    let book = fold(&read(&paths).unwrap());
    for block in [51887555, 51887557] {
        let mark = epoch(block, "2026-12-10T10:01:39Z");
        assert!(mark.oracle_time_unknown);
        assert!(on_market_price(&book, &mark, &params, &mut triggers, Some(0), true).is_empty());
    }
    let fills = on_market_price(
        &book,
        &epoch(51887558, "2026-12-10T10:01:38Z"),
        &params,
        &mut triggers,
        Some(0),
        true,
    );
    assert!(matches!(
        &fills[..],
        [Event {
            kind: EventKind::OrderFilled {
                block: 51887558,
                ..
            },
            ..
        }]
    ));
    append(&paths, &fills).unwrap();

    let mut request = event(EventKind::CloseRequested {
        position_id: "btc".into(),
        percent: 100,
    });
    request.ts = "2026-12-10T10:02:12.400Z".into();
    request.intent = Some(crate::paper::events::MutationIntent {
        intent_key: "close".into(),
        reference_price: write(44).price,
        placed_block: 51887592,
        reason: None,
    });
    append(&paths, &[request]).unwrap();
    let book = fold(&read(&paths).unwrap());
    for block in [51887592, 51887594] {
        let mark = epoch(block, "2026-12-10T10:02:13Z");
        assert!(on_market_price(&book, &mark, &params, &mut triggers, Some(0), true).is_empty());
    }
    let closes = on_market_price(
        &book,
        &epoch(51887595, "2026-12-10T10:02:15Z"),
        &params,
        &mut triggers,
        Some(0),
        true,
    );
    assert!(matches!(
        &closes[..],
        [Event {
            kind: EventKind::PositionClosed(Close {
                block: 51887595,
                ..
            }),
            ..
        }]
    ));
}

#[test]
fn review_round_2_epoch_write_cannot_start_a_zero_delay_crossing_at_admission() {
    let mark = PriceWrite {
        block: 51887555,
        oracle_time_unknown: true,
        ..write(44)
    };
    let mut order = order("btc", Side::Long, OrderType::Limit);
    order.market_id = Some(0);
    order.placed_block = mark.block;
    order.trigger_price = Some(mark.price);
    let (_dir, paths) = journal(1000.0, 0, vec![order], vec![]);
    let book = fold(&read(&paths).unwrap());
    let mut triggers = TriggerState::default();
    assert!(on_market_price(&book, &mark, &params(), &mut triggers, Some(0), true).is_empty());
    let next = PriceWrite {
        block: 51887556,
        ..mark
    };
    let fills = on_market_price(&book, &next, &params(), &mut triggers, Some(0), true);
    assert!(matches!(
        &fills[..],
        [Event {
            kind: EventKind::OrderFilled {
                block: 51887556,
                ..
            },
            ..
        }]
    ));
}
