//! Live trades sent in one call, without a preview digest.

use super::*;

const TRADES: [(&str, &str); 7] = [
    ("mcp-trade-open-confirmation", "open"),
    ("mcp-trade-close-confirmation", "close"),
    ("trade-partial-close-mcp-changed-leverage", "close"),
    ("trade-cancel", "cancel"),
    ("mcp-trade-tpsl-confirmation", "tpsl"),
    ("mcp-trade-leverage-confirmation", "leverage"),
    ("mcp-trade-margin-confirmation", "margin"),
];

fn arguments(name: &str, action: &str) -> Value {
    if action == "cancel" {
        json!({"trade_id":7})
    } else {
        previewed(&fixture(name))
    }
}

fn nothing_recorded(p: &Profile) {
    let rows = p.store().list_pending(&p.endpoint, ADDR).unwrap();
    assert!(rows.is_empty());
}

#[tokio::test]
async fn every_trade_tool_submits_the_previewed_intent_without_a_digest() {
    for (name, action) in TRADES {
        let p = Profile::new().await;
        p.save(ADDR, "fixture-token");
        let case = fixture(name);
        let args = arguments(name, action);
        let mut m = Mcp::start(&p).await;
        m.preview(2, action, args.clone()).await;
        let preview = p.reads(&case, m.answer(2)).await;
        m.submit(3, action, args).await;
        let r = tokio::select! {
            r = p.mutation(&case) => r,
            early = m.answer(3) => panic!("{action} was refused: {early}"),
        };
        let input = &r.body["variables"]["input"];
        let key = input["intentKey"].as_str().unwrap().to_owned();
        let intent = &input["intent"];
        let kind = intent["kind"].clone();
        let mut body = preview["intent"]["body"].clone();
        if action == "open" {
            body["intentPrice"] = preview["referencePrice"].clone();
        }
        assert_eq!(kind, preview["intent"]["kind"]);
        assert_eq!(intent["target"], preview["intent"]["target"]);
        assert_eq!(intent["body"], body);
        r.reply(accepted(&key, &kind)).await;
        let doc = m.answer(3).await;
        assert_eq!(doc["status"], "accepted");
        assert_eq!(doc["addr"], ADDR);
        assert_eq!(doc["intentKey"], key);
        assert_eq!(doc["referencePrice"], preview["referencePrice"]);
        assert_eq!(p.status(&key), "accepted");
        finish(m.child, 0).await;
    }
}

#[tokio::test]
async fn an_unusable_digest_is_never_treated_as_absent() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    let mut id = 2;
    for (name, action) in TRADES {
        let case = fixture(name);
        for (digest, code) in [
            ("", "INVALID_REQUEST"),
            ("null", "PREVIEW_MISMATCH"),
            ("wrong", "PREVIEW_MISMATCH"),
        ] {
            let mut args = arguments(name, action);
            args["preview_digest"] = json!(digest);
            if action == "open" {
                args["reference_price"] = json!("68669.9");
            }
            m.submit(id, action, args).await;
            let refusal = p.reads(&case, m.answer(id)).await;
            assert_eq!(refusal["code"], code, "{action} {digest}: {refusal}");
            id += 1;
        }
    }
    nothing_recorded(&p);
    finish(m.child, 0).await;
}

#[tokio::test]
async fn reference_price_needs_a_digest() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    let mut args = arguments("mcp-trade-open-confirmation", "open");
    args["reference_price"] = json!("68669.9");
    m.submit(2, "open", args).await;
    let refusal = m.answer(2).await;
    assert_eq!(refusal["code"], "INVALID_REQUEST");
    let error = refusal["error"].as_str().unwrap();
    assert!(error.starts_with("reference_price needs the preview_digest"));
    nothing_recorded(&p);
    finish(m.child, 0).await;
}

#[tokio::test]
async fn a_trade_that_would_be_rejected_is_not_sent() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let name = "mcp-trade-leverage-confirmation";
    let mut case = fixture(name);
    change(
        &mut case,
        "get_exchange_balance",
        "/data/available_to_trade",
        json!("0"),
    );
    let mut m = Mcp::start(&p).await;
    m.submit(2, "leverage", arguments(name, "leverage")).await;
    let refusal = p.reads(&case, m.answer(2)).await;
    assert_eq!(refusal["code"], "PREVIEW_MISMATCH", "{refusal}");
    assert_eq!(refusal["recovery"]["action"], "retry_trade");
    assert_eq!(
        refusal["preview"]["estimates"]["execution"]["status"],
        "would_be_rejected"
    );
    nothing_recorded(&p);
    finish(m.child, 0).await;
}

#[tokio::test]
async fn the_require_preview_setting_refuses_direct_trades_from_mcp_and_the_cli() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let name = "mcp-trade-close-confirmation";
    let case = fixture(name);
    let mut m = Mcp::start(&p).await;
    m.call(2, "mcp_info", json!({})).await;
    assert_eq!(m.answer(2).await["trading"]["requirePreview"], false);

    // A running server picks up the change.
    let set = ["config", "set", "trade.require_preview", "true"];
    finish(p.start(&set), 0).await;
    m.call(3, "mcp_info", json!({})).await;
    assert_eq!(m.answer(3).await["trading"]["requirePreview"], true);
    let mut id = 4;
    for (name, action) in TRADES {
        let missing = arguments(name, action);
        let mut null = missing.clone();
        null["preview_digest"] = Value::Null;
        for args in [missing, null] {
            m.submit(id, action, args).await;
            let refusal = p.reads(&fixture(name), m.answer(id)).await;
            assert_eq!(refusal["code"], "INVALID_REQUEST", "{action} {refusal}");
            let error = refusal["error"].as_str().unwrap();
            assert!(error.contains("trade.require_preview"), "{error}");
            assert!(error.contains("Call preview"), "{error}");
            id += 1;
        }
    }
    for args in [
        &["--json", "trade", "close", "7"][..],
        &["--json", "trade", "partial-close", "7", "--percent", "50"],
    ] {
        let case = if args.contains(&"partial-close") {
            fixture("trade-partial-close-mcp-changed-leverage")
        } else {
            case.clone()
        };
        let refusal = p.reads(&case, result(p.start(args), 1)).await;
        let error = refusal["error"]["message"].as_str().unwrap();
        assert!(error.contains("trade.require_preview"), "{error}");
        assert!(error.contains("--dry-run"), "{error}");
    }
    nothing_recorded(&p);

    let mut args = arguments(name, "close");
    m.preview(id, "close", args.clone()).await;
    let preview = p.reads(&case, m.answer(id)).await;
    args["preview_digest"] = preview["previewDigest"].clone();
    m.submit(id + 1, "close", args).await;
    let r = tokio::select! {
        r = p.mutation(&case) => r,
        early = m.answer(id + 1) => panic!("the digest was refused: {early}"),
    };
    let input = &r.body["variables"]["input"];
    let key = input["intentKey"].as_str().unwrap().to_owned();
    r.reply(accepted(&key, &json!("CLOSE_POSITION"))).await;
    assert_eq!(m.answer(id + 1).await["status"], "accepted");
    finish(m.child, 0).await;
}
