use super::*;

#[test]
fn paper_snapshot_resolves_btc_by_symbol_and_usdc_market_id() {
    let data: Value =
        serde_json::from_str(include_str!("fixtures/btc-keeper-snapshot.json"))
            .unwrap();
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
        assert_eq!(snapshot.close_fee, 0.0005);
    }
}
