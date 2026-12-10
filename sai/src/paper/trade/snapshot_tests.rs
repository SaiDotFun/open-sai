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
    }
}

#[test]
fn review_5_clamps_the_130_tp_to_118_on_a_100_entry_at_50x() {
    use sai_core::paper::events::RunSource;

    let home = tempfile::tempdir().unwrap();
    let paths = sai_core::paper::journal::PaperPaths::new(home.path());
    let event = |kind| Event::new("local", "run", events::Origin::Cli, kind);
    sai_core::paper::journal::append(&paths, &[
        event(EventKind::RunStarted { capital_usd: 1000.0, relay_delay_blocks: 2, source: RunSource::Init }),
        event(EventKind::OrderPlaced(Order {
            order_id: "order".into(), market: "BTC".into(), side: events::Side::Long,
            order_type: events::OrderType::Market, collateral_usd: 100.0, leverage: 50.0,
            trigger_price: None, slippage_pct: 1.0, tp: None, sl: None,
            reference_price: 100.0, placed_block: 10, reason: None,
        })),
        event(EventKind::OrderFilled { order_id: "order".into(), position_id: "position".into(),
            price: 100.0, block: 13, fee_usd: 0.0, fill_slippage_usd: 0.0 }),
    ]).unwrap();
    let book = fold(&sai_core::paper::journal::read(&paths).unwrap());
    let run = book.current_run("local").unwrap();
    let snapshot = Snapshot { market_id: 0, market: "BTC".into(), price: 101.0, block: 14,
        ts: String::new(), is_open: true, min_size: 1.0 };
    let event = Change::Tpsl { tp: PricePatch::Set(130.0), sl: PricePatch::Keep }
        .apply(run, "position", &snapshot, None).unwrap();
    assert!(matches!(event, EventKind::TpslChanged { tp: Some(118.0), .. }));
}
