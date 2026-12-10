use std::fs;

use sai_core::paper::{
    account::resolve,
    events::{
        Close, CloseType, Event, EventKind, NonFillReason, Order, OrderType, Origin, RunSource,
        Side,
    },
    journal::{PaperPaths, append, read},
    state::fold,
};
use sai_core::storage::{Session, Storage};
use zeroize::Zeroizing;

const ACCOUNT: &str = "0xaabbccddeeff0011223344556677889900aabbcc";

fn start(capital_usd: f64) -> EventKind {
    EventKind::RunStarted {
        capital_usd,
        relay_delay_blocks: 2,
        source: RunSource::Init,
    }
}

fn order(id: &str, collateral_usd: f64) -> EventKind {
    EventKind::OrderPlaced(Order {
        order_id: id.into(),
        market_id: None,
        market: "BTC".into(),
        side: Side::Long,
        order_type: OrderType::Limit,
        collateral_usd,
        leverage: 2.0,
        trigger_price: Some(100.0),
        slippage_pct: 0.5,
        tp: Some(125.0),
        requested_tp: None,
        sl: None,
        reference_price: 110.0,
        placed_block: 10,
        reason: None,
    })
}

fn close(position_id: &str, collateral_usd: f64, pnl_usd: f64, fee_usd: f64) -> Close {
    Close {
        position_id: position_id.into(),
        price: 120.0,
        block: 20,
        close_type: CloseType::User,
        collateral_usd,
        pnl_usd,
        fee_usd,
    }
}

#[test]
fn paper_fold_projects_fills_margin_cash_and_history_by_account_and_run() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let local = |kind| Event::new("local", "run-one", Origin::Cli, kind);
    let fill = |order_id: &str, position_id: &str| EventKind::OrderFilled {
        order_id: order_id.into(),
        position_id: position_id.into(),
        price: 100.0,
        block: 14,
        fee_usd: 1.0,
        fill_slippage_usd: 0.25,
    };
    let events = [
        local(start(1000.0)),
        Event::new(ACCOUNT, "run-one", Origin::Mcp, start(500.0)),
        local(EventKind::Funded { amount_usd: 100.0 }),
        local(EventKind::Withdrawn { amount_usd: 20.0 }),
        local(order("a", 100.0)),
        local(fill("a", "position-a")),
        local(EventKind::TpslChanged {
            position_id: "position-a".into(),
            tp: None,
            sl: Some(90.0),
            armed_block: 15,
            tp_armed_block: None,
            sl_armed_block: None,
        }),
        local(EventKind::LeverageChanged {
            position_id: "position-a".into(),
            leverage: 3.0,
            tp_update: None,
        }),
        local(EventKind::MarginChanged {
            position_id: "position-a".into(),
            collateral_usd: 150.0,
            leverage: None,
            tp_update: None,
        }),
        local(EventKind::PositionPartiallyClosed(close(
            "position-a",
            25.0,
            10.0,
            2.0,
        ))),
        local(order("b", 200.0)),
        local(fill("b", "position-b")),
        local(EventKind::PositionClosed(close(
            "position-b",
            200.0,
            20.0,
            3.0,
        ))),
        local(order("c", 50.0)),
        local(order("not-filled", 70.0)),
        local(EventKind::OrderNotFilled {
            order_id: "not-filled".into(),
            reason: NonFillReason::Slippage,
            block: None,
        }),
        local(order("cancelled", 70.0)),
        local(EventKind::OrderCancelled {
            order_id: "cancelled".into(),
        }),
    ];
    append(&paths, &events).unwrap();
    let book = fold(&read(&paths).unwrap());
    let run = book.current_run("local").unwrap();
    assert_eq!(run.balance_usd, 1103.0);
    assert_eq!(run.margin_in_use_usd(), 174.16666666666666);
    assert_eq!(run.available_usd(), 928.8333333333334);
    assert_eq!(run.positions.len(), 1);
    let position = &run.positions["position-a"];
    assert_eq!(position.order.collateral_usd, 125.0);
    assert_eq!(position.order.leverage, 3.0);
    assert_eq!(position.order.sl, Some(90.0));
    assert_eq!(position.order.tp, None);
    assert_eq!(position.armed_block, 15);
    assert_eq!(run.orders.keys().collect::<Vec<_>>(), ["c"]);
    assert_eq!(run.closed_positions.len(), 1);
    assert_eq!(run.closed_positions[0].close.position_id, "position-b");
    assert_eq!(run.closed_positions[0].close.pnl_usd, 20.0);
    assert_eq!(book.current_run(ACCOUNT).unwrap().balance_usd, 500.0);

    append(
        &paths,
        &[
            local(EventKind::RunEnded),
            local(EventKind::Funded { amount_usd: 999.0 }),
            Event::new("local", "run-two", Origin::Cli, start(50.0)),
        ],
    )
    .unwrap();
    let book = fold(&read(&paths).unwrap());
    assert_eq!(book.current_run("local").unwrap().id, "run-two");
    assert_eq!(book.accounts["local"].runs["run-one"].balance_usd, 1103.0);
    assert!(book.accounts["local"].runs["run-one"].ended_at.is_some());
    assert_eq!(book.current_run(ACCOUNT).unwrap().id, "run-one");
}

#[test]
fn paper_fold_recovers_an_interrupted_reset_at_either_boundary() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let old = |kind| Event::new("local", "old", Origin::Cli, kind);
    let original = [
        old(start(1000.0)),
        old(order("open", 100.0)),
        old(EventKind::OrderFilled {
            order_id: "open".into(),
            position_id: "position".into(),
            price: 100.0,
            block: 14,
            fee_usd: 0.0,
            fill_slippage_usd: 0.0,
        }),
    ];
    append(&paths, &original).unwrap();
    let reset_offset = fs::metadata(&paths.journal).unwrap().len() as usize;
    append(
        &paths,
        &[
            old(EventKind::PositionClosed(close(
                "position", 100.0, 40.0, 0.0,
            ))),
            old(EventKind::RunEnded),
            Event::new("local", "new", Origin::Cli, start(2000.0)),
        ],
    )
    .unwrap();
    let full = fs::read(&paths.journal).unwrap();
    let mut boundaries = full[reset_offset..]
        .iter()
        .enumerate()
        .filter_map(|(offset, byte)| (*byte == b'\n').then_some(reset_offset + offset + 1));
    for boundary in boundaries.by_ref().take(2) {
        fs::write(&paths.journal, &full[..boundary]).unwrap();
        let events = read(&paths).unwrap();
        assert_eq!(events, original);
        let book = fold(&events);
        let run = book.current_run("local").unwrap();
        assert_eq!(run.id, "old");
        assert!(run.positions.contains_key("position"));

        let fund = old(EventKind::Funded { amount_usd: 10.0 });
        append(&paths, std::slice::from_ref(&fund)).unwrap();
        let repaired = read(&paths).unwrap();
        assert_eq!(&repaired[..3], &original);
        assert_eq!(repaired[3], fund);
    }
    assert!(boundaries.next().is_some());
}

#[test]
fn paper_account_prefers_explicit_connected_address_then_active_account_then_local() {
    let home = tempfile::tempdir().unwrap();
    let store = Storage::new(home.path());
    assert_eq!(resolve(home.path(), None).unwrap(), "local");

    let mixed_case = "0x00112233445566778899AABBCCDDEEFF00112233";
    assert!(resolve(home.path(), Some(mixed_case)).is_err());
    for address in [mixed_case, ACCOUNT] {
        store
            .save_session(Session::new(
                Zeroizing::new("synthetic-session-token".into()),
                address.into(),
                "2099-01-01T00:00:00Z".into(),
                "http://127.0.0.1/query".into(),
            ))
            .unwrap();
    }
    assert_eq!(resolve(home.path(), None).unwrap(), ACCOUNT);
    assert_eq!(resolve(home.path(), Some("local")).unwrap(), "local");
    assert_eq!(
        resolve(home.path(), Some(mixed_case)).unwrap(),
        mixed_case.to_lowercase()
    );
    assert!(resolve(home.path(), Some("invalid")).is_err());
    assert!(
        resolve(
            home.path(),
            Some("0x0000000000000000000000000000000000000000")
        )
        .is_err()
    );

    store.delete_session(None).unwrap();
    assert!(
        resolve(home.path(), None)
            .unwrap_err()
            .message
            .contains("No active Sai account")
    );
    assert_eq!(resolve(home.path(), Some("local")).unwrap(), "local");
}
