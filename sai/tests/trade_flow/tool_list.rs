//! Calls to the 16 public tools, and to the names that 0.5.0 retired.

use super::*;

/// Every 0.4.1 tool that 0.5.0 retired, with its replacement.
const RETIRED: [(&str, &str, &str); 42] = [
    ("auth_status", "auth_list", ""),
    ("market_list", "market_read", "view=markets"),
    ("market_prices", "market_read", "view=prices"),
    ("account_positions", "account_read", "view=positions"),
    ("account_history", "account_read", "view=history"),
    ("account_balances", "account_read", "view=balances"),
    ("account_overview", "account_read", "view=overview"),
    ("intent_local", "intent_status", "view=local"),
    ("logs_intent", "intent_status", "view=log"),
    ("preview_open", "preview", "action=open"),
    ("preview_close", "preview", "action=close"),
    ("preview_tpsl", "preview", "action=tpsl"),
    ("preview_leverage", "preview", "action=leverage"),
    ("preview_margin", "preview", "action=margin"),
    ("preview_partial_close", "preview", "action=close"),
    ("trade_tpsl", "trade_adjust", "action=tpsl"),
    ("trade_leverage", "trade_adjust", "action=leverage"),
    ("trade_margin", "trade_adjust", "action=margin"),
    ("trade_partial_close", "trade_close", ""),
    ("paper_trade_open", "paper_trade", "action=open"),
    ("paper_trade_close", "paper_trade", "action=close"),
    ("paper_trade_partial_close", "paper_trade", "action=close"),
    ("paper_trade_cancel", "paper_trade", "action=cancel"),
    ("paper_trade_tpsl", "paper_trade", "action=tpsl"),
    ("paper_trade_leverage", "paper_trade", "action=leverage"),
    ("paper_trade_margin", "paper_trade", "action=margin"),
    ("paper_intent_status", "paper_read", "view=intents"),
    ("paper_account_overview", "paper_read", "view=overview"),
    ("paper_account_positions", "paper_read", "view=positions"),
    ("paper_account_balances", "paper_read", "view=balances"),
    ("paper_account_history", "paper_read", "view=history"),
    ("paper_init", "paper_run", "action=init"),
    ("paper_fund", "paper_run", "action=fund"),
    ("paper_withdraw", "paper_run", "action=withdraw"),
    ("paper_reset", "paper_run", "action=reset"),
    ("paper_runs", "paper_read", "view=runs"),
    ("paper_orders", "paper_read", "view=orders"),
    ("paper_fills", "paper_read", "view=fills"),
    ("paper_pnl", "paper_read", "view=pnl"),
    ("paper_stats", "paper_read", "view=stats"),
    ("paper_verify", "paper_read", "view=verify"),
    ("paper_journal", "paper_read", "view=journal"),
];

fn replacement(tool: &str, selection: &str) -> Value {
    let mut arguments = json!({});
    if let Some((name, choice)) = selection.split_once('=') {
        arguments[name] = json!(choice);
    }
    json!({"tool": tool, "arguments": arguments})
}

#[tokio::test]
async fn retired_names_answer_without_reading_or_writing_anything() {
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    let args = json!({"trade_id":"marked-value","marked-field":1});
    let cancel = json!({"trade_id":"marked-value","cancel_order":true});
    let mut calls: Vec<_> = RETIRED
        .iter()
        .map(|(name, tool, selection)| (*name, args.clone(), *tool, *selection))
        .collect();
    for (name, tool, selection) in [
        ("trade_close", "trade_cancel", ""),
        ("preview_close", "preview", "action=cancel"),
        ("paper_trade_close", "paper_trade", "action=cancel"),
    ] {
        calls.push((name, cancel.clone(), tool, selection));
    }
    for (id, (name, args, tool, selection)) in (2..).zip(calls) {
        m.call(id, name, args).await;
        let msg = tokio::select! {
            msg = m.read() => msg,
            _ = p.request() => panic!("{name} reached Keeper"),
        };
        assert_eq!(msg["result"]["isError"], true, "{name}");
        let doc = &msg["result"]["structuredContent"];
        assert_eq!(doc["code"], "TOOL_RENAMED", "{name}");
        assert_eq!(doc["replacement"], replacement(tool, selection), "{name}");
        let error = doc["error"].as_str().unwrap();
        assert!(error.contains(&format!("Call {tool}")), "{error}");
        assert!(error.contains(selection), "{error}");
        let outcome = match (name, tool) {
            _ if name.starts_with("trade_") => Some("Nothing was submitted."),
            (_, "paper_trade" | "paper_run") => Some("Nothing was recorded."),
            _ => None,
        };
        for text in ["Nothing was submitted.", "Nothing was recorded."] {
            assert_eq!(error.contains(text), outcome == Some(text), "{error}");
        }
        assert!(!msg.to_string().contains("marked-"), "{msg}");
    }
    finish(m.child, 0).await;
    for path in ["trader", "paper"] {
        assert!(!p.home.path().join(path).exists(), "{path}");
    }
}

#[tokio::test]
async fn retired_names_give_the_documented_text() {
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    for (id, name, args, error) in [
        (
            2,
            "trade_leverage",
            json!({}),
            "trade_leverage was replaced in sai 0.5.0. Nothing was submitted. Call trade_adjust with action=leverage and the same other arguments.",
        ),
        (
            3,
            "trade_close",
            json!({"cancel_order":true}),
            "trade_close no longer cancels orders. Nothing was submitted. Call trade_cancel with the same trade_id and addr, and any preview_digest.",
        ),
        (
            4,
            "preview_close",
            json!({"cancel_order":true}),
            "preview_close was replaced in sai 0.5.0. Call preview with action=cancel and the same other arguments. Leave out cancel_order.",
        ),
        (
            5,
            "market_list",
            json!({}),
            "market_list was replaced in sai 0.5.0. Call market_read with view=markets.",
        ),
        (
            6,
            "auth_status",
            json!({}),
            "auth_status was replaced in sai 0.5.0. Call auth_list. Leave out addr.",
        ),
        (
            7,
            "trade_partial_close",
            json!({}),
            "trade_partial_close was replaced in sai 0.5.0. Nothing was submitted. Call trade_close with the same arguments. Pass percent, because leaving it out closes the whole position.",
        ),
        (
            8,
            "paper_trade_partial_close",
            json!({}),
            "paper_trade_partial_close was replaced in sai 0.5.0. Nothing was recorded. Call paper_trade with action=close and the same other arguments. Pass percent, because leaving it out closes the whole position.",
        ),
        (
            9,
            "preview_partial_close",
            json!({}),
            "preview_partial_close was replaced in sai 0.5.0. Call preview with action=close and the same other arguments. Pass percent, because leaving it out closes the whole position.",
        ),
    ] {
        m.call(id, name, args).await;
        assert_eq!(m.answer(id).await["error"], error);
    }
    finish(m.child, 0).await;
}

#[tokio::test]
async fn trade_close_still_accepts_a_false_cancel_order() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let case = fixture("mcp-trade-close-confirmation");
    let mut m = Mcp::start(&p).await;
    let args = json!({"trade_id":7,"preview_digest":"wrong","cancel_order":false});
    m.call(2, "trade_close", args).await;
    let doc = p.reads(&case, m.answer(2)).await;
    assert_eq!(doc["code"], "PREVIEW_MISMATCH");
    assert_eq!(doc["preview"]["intent"]["kind"], "CLOSE_POSITION");
    finish(m.child, 0).await;
}

/// Submit with the digest that a 0.4.1 preview returned for the same fixture.
async fn accepts_old_digest(id: u32, name: &str, action: &str, mut args: Value, digest: &str) {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let case = fixture(name);
    let mut m = Mcp::start(&p).await;
    args["preview_digest"] = json!(digest);
    m.submit(id, action, args).await;
    let r = tokio::select! {
        r = p.mutation(&case) => r,
        early = m.answer(id) => panic!("{action} refused the digest: {early}"),
    };
    let input = &r.body["variables"]["input"];
    let key = input["intentKey"].as_str().unwrap().to_owned();
    let kind = input["intent"]["kind"].clone();
    r.reply(accepted(&key, &kind)).await;
    assert_eq!(m.answer(id).await["status"], "accepted");
    finish(m.child, 0).await;
}

#[tokio::test]
async fn trade_tools_accept_digests_from_0_4_1_previews() {
    for (name, action, digest) in [
        (
            "mcp-trade-open-confirmation",
            "open",
            "ec927cf7dff167a5110a0b966f5aaeb054f699f25ca50b833b9cc1c564731102",
        ),
        (
            "mcp-trade-close-confirmation",
            "close",
            "5fe6c4f9957732af1b02c8c745d11111300039a58a65a6d4e3d606b538879835",
        ),
        (
            "trade-partial-close-mcp-changed-leverage",
            "close",
            "639610d6417d78b973fc2d64c56f2c15d6b17c0673cb02ea623ec85dfa7567e8",
        ),
        (
            "mcp-trade-tpsl-confirmation",
            "tpsl",
            "3e702707cae9997f1fe01b44c53af7b06025aea351918ba679b110f5fa56a92b",
        ),
        (
            "mcp-trade-leverage-confirmation",
            "leverage",
            "d8f9ebbe79ae2a06786bdc51609d5d09de48ab07daa062b98971b2ad224dc0b5",
        ),
        (
            "mcp-trade-margin-confirmation",
            "margin",
            "6f48301bf903ecc5f7cbee27011d49a9feeb23be9bda8af8ee2db8058c182475",
        ),
    ] {
        let mut args = previewed(&fixture(name));
        if action == "open" {
            args["reference_price"] = json!("68669.9");
        }
        accepts_old_digest(2, name, action, args, digest).await;
    }
    accepts_old_digest(
        2,
        "trade-cancel",
        "cancel",
        json!({"trade_id":7}),
        "970926ba7b68ae38c4d0dc4608c3d06694050d684855b4abb43725a34eebb7a6",
    )
    .await;
}

/// Preview one action, then submit its digest to another. The Keeper state can
/// change in between, as it does when an order fills.
async fn refuses_digest(preview: (&str, &str, Value), submit: (&str, &str, Value)) {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    let (name, action, args) = preview;
    m.preview(2, action, args).await;
    let doc = p.reads(&fixture(name), m.answer(2)).await;
    assert!(doc["previewDigest"].is_string(), "{doc}");
    let (name, action, mut args) = submit;
    args["preview_digest"] = doc["previewDigest"].clone();
    m.submit(3, action, args).await;
    let refusal = p.reads(&fixture(name), m.answer(3)).await;
    assert_eq!(refusal["code"], "PREVIEW_MISMATCH", "{refusal}");
    assert!(
        p.store()
            .list_pending(&p.endpoint, ADDR)
            .unwrap()
            .is_empty()
    );
    finish(m.child, 0).await;
}

const CLOSE: &str = "mcp-trade-close-confirmation";
const CANCEL: &str = "trade-cancel";
const PARTIAL: &str = "trade-partial-close-mcp-changed-leverage";

#[tokio::test]
async fn trade_close_refuses_a_cancel_digest() {
    let args = json!({"trade_id":7});
    refuses_digest((CANCEL, "cancel", args.clone()), (CLOSE, "close", args)).await;
}

#[tokio::test]
async fn trade_cancel_refuses_a_close_digest() {
    let args = json!({"trade_id":7});
    refuses_digest((CLOSE, "close", args.clone()), (CANCEL, "cancel", args)).await;
}

#[tokio::test]
async fn trade_close_refuses_a_digest_when_percent_was_dropped() {
    refuses_digest(
        (PARTIAL, "close", json!({"trade_id":7,"percent":50})),
        (CLOSE, "close", json!({"trade_id":7})),
    )
    .await;
}

#[tokio::test]
async fn trade_close_refuses_a_digest_when_percent_changed() {
    let confirmed = json!({"trade_id":7,"percent":50});
    let submitted = json!({"trade_id":7,"percent":25});
    refuses_digest((PARTIAL, "close", confirmed), (PARTIAL, "close", submitted)).await;
}

/// Preview one action, then change whether the order has filled. The preview
/// and the trade must both refuse, without a digest or with one that was valid
/// before.
async fn refuses_target(name: &str, action: &str, args: Value, trade_type: &str, error: &str) {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut case = fixture(name);
    let mut m = Mcp::start(&p).await;
    m.preview(2, action, args.clone()).await;
    let doc = p.reads(&case, m.answer(2)).await;
    let mut confirmed = args.clone();
    confirmed["preview_digest"] = doc["previewDigest"].clone();
    assert!(confirmed["preview_digest"].is_string(), "{doc}");

    let mut changes = vec![("get_trade_raw", "/data/trade_type")];
    if action != "cancel" {
        changes.push(("trade", "/data/perp/trade/tradeType"));
    }
    for (operation, pointer) in changes {
        change(&mut case, operation, pointer, json!(trade_type));
    }
    m.submit(3, action, confirmed).await;
    let refused = p.reads(&case, m.answer(3)).await;
    m.preview(4, action, args.clone()).await;
    let preview = p.reads(&case, m.answer(4)).await;
    m.submit(5, action, args).await;
    let direct = p.reads(&case, m.answer(5)).await;
    for doc in [refused, preview, direct] {
        assert_eq!(doc, json!({"code":"INVALID_REQUEST","error":error}));
    }
    // `reads` has already failed the test if anything was submitted.
    assert!(
        p.store()
            .list_pending(&p.endpoint, ADDR)
            .unwrap()
            .is_empty()
    );
    finish(m.child, 0).await;
}

#[tokio::test]
async fn trade_cancel_refuses_a_filled_order() {
    refuses_target(
        CANCEL,
        "cancel",
        json!({"trade_id":7}),
        "trade",
        "Target is not an open pending order. Preview a market close for a filled position.",
    )
    .await;
}

const NOT_OPEN: &str = "Open position not found. To cancel an unfilled order, use trade_cancel.";

#[tokio::test]
async fn trade_close_refuses_an_unfilled_order() {
    for trade_type in ["limit", "stop"] {
        for (name, args) in [
            (CLOSE, json!({"trade_id":7})),
            (PARTIAL, json!({"trade_id":7,"percent":50})),
        ] {
            refuses_target(name, "close", args, trade_type, NOT_OPEN).await;
        }
    }
}

#[tokio::test]
async fn margin_change_refuses_an_unfilled_order() {
    let name = "mcp-trade-margin-confirmation";
    let args = previewed(&fixture(name));
    refuses_target(name, "margin", args, "limit", NOT_OPEN).await;
}

#[tokio::test]
async fn argument_errors_name_every_problem_and_no_caller_text() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    for (id, (name, args, error)) in (2..).zip([
        (
            "trade_adjust",
            json!({"action":"margin","trade_id":7,"preview_digest":"d"}),
            "trade_adjust action=margin is missing: direction, amount. It takes trade_id, direction, amount, preview_digest, addr. Nothing was submitted.",
        ),
        (
            "paper_trade",
            json!({"action":"close","trade_id":"7","leverage":"2","stop_loss":null,"clear_stop_loss":false}),
            "paper_trade action=close does not take: leverage. It takes trade_id, percent, reason, addr. Nothing was recorded.",
        ),
        (
            "paper_trade",
            json!({"action":"tpsl","trade_id":"7","clear_stop_loss":false}),
            "paper_trade action=tpsl needs at least one of: take_profit, stop_loss, clear_take_profit, clear_stop_loss. Nothing was recorded.",
        ),
        (
            "trade_adjust",
            json!({"action":"margin","trade_id":7,"direction":"add","amount":100,"preview_digest":"d"}),
            "amount must be a decimal string, such as \"100\". Nothing was submitted.",
        ),
        (
            "preview",
            json!({"action":"open","market_id":3,"side":"marked-side","order_type":"limit","amount":"1","leverage":"2","percent":50,"marked-field":1}),
            "preview action=open is missing: slippage, price. preview action=open does not take: percent. preview action=open got 1 unknown argument. It takes market_id, side, order_type, amount, leverage, slippage, price, take_profit, stop_loss, addr. side must be one of: long, short.",
        ),
        (
            "preview",
            json!({"action":"marked-action","trade_id":7}),
            "preview needs action to be one of: open, close, cancel, tpsl, leverage, margin.",
        ),
        (
            "trade_close",
            json!({"trade_id":7,"percent":100,"preview_digest":"d"}),
            "percent must be an integer from 1 to 99. Nothing was submitted.",
        ),
    ]) {
        m.call(id, name, args).await;
        let msg = m.read().await;
        assert_eq!(msg["result"]["isError"], true, "{msg}");
        assert_eq!(msg["result"]["content"][0]["text"], error);
    }
    finish(m.child, 0).await;
}

#[tokio::test]
async fn logs_record_the_operation_and_hide_what_a_trail_was_read_for() {
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    let args = json!({"view":"log","key":"marked-key","addr":ADDR,"offline":true});
    m.call(2, "intent_status", args).await;
    m.answer(2).await;
    m.call(3, "intent_status", json!({"view":"local","addr":ADDR}))
        .await;
    m.answer(3).await;
    finish(m.child, 0).await;
    let mut rows = vec![];
    for entry in std::fs::read_dir(p.home.path().join("logs")).unwrap() {
        let path = entry.unwrap().path();
        if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        {
            let text = std::fs::read_to_string(path).unwrap();
            assert!(!text.contains("marked-key"));
            rows.extend(
                text.lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .filter(|row| row["tool"] == "intent_status"),
            );
        }
    }
    for (event, operation, arguments) in [
        ("mcp.tool_call", "logs_intent", json!({})),
        ("mcp.tool_result", "logs_intent", Value::Null),
        (
            "mcp.tool_call",
            "intent_local",
            json!({"view":"[redacted]","addr":"[redacted]"}),
        ),
        ("mcp.tool_result", "intent_local", Value::Null),
    ] {
        let row = rows
            .iter()
            .find(|row| row["event"] == event && row["operation"] == operation)
            .unwrap_or_else(|| panic!("no {event} row for {operation}"));
        assert_eq!(row["arguments"], arguments);
    }
}
