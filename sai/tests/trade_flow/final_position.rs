use super::*;

fn position(tool: &str, collateral: u64, cap: &str) -> Value {
    let mut case = fixture(if tool == "margin" {
        "trade-margin-after-hours"
    } else {
        "trade-partial-close-after-hours"
    });
    for (op, field, value) in [
        (
            "trade",
            "/data/perp/trade/collateralAmount",
            json!(collateral),
        ),
        ("trade", "/data/perp/trade/leverage", json!(10)),
        (
            "get_trade_raw",
            "/data/collateral_amount",
            json!(collateral.to_string()),
        ),
        ("get_trade_raw", "/data/leverage", json!("10")),
        ("get_after_hours_leverage", "/data", json!(cap)),
    ] {
        change(&mut case, op, field, value);
    }
    case
}

fn entry<'a>(case: &'a Value, op: &str) -> &'a Value {
    let index = case["wire"]
        .as_array()
        .unwrap()
        .iter()
        .position(|item| item == op)
        .unwrap();
    &case["http"][index]
}

fn path<'a>(case: &'a Value, op: &str) -> &'a str {
    entry(case, op)["path"]
        .as_str()
        .unwrap()
        .trim_start_matches("<SCOPE>")
        .split('?')
        .next()
        .unwrap()
}

async fn without_height(mut r: Request, case: &Value) {
    let body = entry(case, "get_trade_raw")["response"].as_str().unwrap();
    r.stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
}

// In these fixtures the trade was opened before the last market opening.
// The next read after get_trade_infos is the cap. Inspect its block header
// here because ordinary fixture replay discards request headers.
async fn cap_height(p: &Profile, case: &Value) -> Option<u64> {
    loop {
        let (stream, _) = p.listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line.starts_with("GET / HTTP/") {
            continue;
        }
        let mut words = line.split_whitespace();
        assert_eq!(words.next(), Some("GET"));
        let url = words.next().unwrap();
        assert_eq!(
            url.split('?').next().unwrap(),
            path(case, "get_after_hours_leverage")
        );
        let mut height = None;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (key, value) = line.split_once(':').unwrap();
            if key.eq_ignore_ascii_case("x-cosmos-block-height") {
                height = Some(value.trim().parse().unwrap());
            }
        }
        let body = entry(case, "get_after_hours_leverage")["response"]
            .as_str()
            .unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\ngrpc-metadata-x-cosmos-block-height: 120\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        reader
            .into_inner()
            .write_all(response.as_bytes())
            .await
            .unwrap();
        return height;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Drift {
    Collateral,
    Cap,
    CapWithoutHeight,
}

// Two independent quote builds precede the fresh contract read. Change the
// response on that read, then keep serving the new state during recovery.
async fn changed_on_final_read(
    p: &Profile,
    m: &mut Mcp,
    old: &Value,
    new: &Value,
    drift: Drift,
    tool: &str,
) -> Value {
    let mut positions = 0;
    let mut caps = vec![];
    let response = loop {
        let r = tokio::select! {
            response = m.answer(3) => break response,
            request = p.request() => request,
        };
        assert!(!r.query().contains("mutation"), "submitted stale position");
        let (url, params) = r.path.split_once('?').unwrap_or((&r.path, ""));
        if url == path(old, "get_trade_raw") {
            positions += 1;
            if positions <= 3 {
                assert_eq!(params.contains("_sai_query="), positions == 3);
            }
        }
        let read_cap = url == path(old, "get_trade_infos");
        let case = if positions >= 3 { new } else { old };
        if drift == Drift::CapWithoutHeight && url == path(old, "get_trade_raw") {
            without_height(r, case).await;
        } else {
            r.replay(case).await;
            if read_cap {
                caps.push(timeout(LIMIT, cap_height(p, case)).await.unwrap());
            }
        }
    };
    assert_eq!(response["code"], "PREVIEW_MISMATCH", "{response}");
    assert_eq!(positions, 5, "{response}");
    let expected = match drift {
        Drift::Collateral => vec![None, None, None, Some(120)],
        Drift::CapWithoutHeight => vec![None; 5],
        Drift::Cap if tool == "margin" => vec![None, None, Some(120), None, Some(120), Some(120)],
        Drift::Cap => vec![None, None, Some(120), None, Some(120)],
    };
    assert_eq!(caps, expected);
    let rows: i64 = p
        .store()
        .open_ledger()
        .unwrap()
        .query_row("SELECT count(*) FROM intents", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    response
}

async fn verify(tool: &str, drift: Drift) {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    let (old, new) = if drift == Drift::Collateral {
        (
            position(tool, 4_000_000, "5"),
            position(tool, 3_200_000, "5"),
        )
    } else {
        (
            position(tool, 100_000_000, "5"),
            position(tool, 100_000_000, "4"),
        )
    };
    let args = if tool == "margin" {
        json!({"trade_id":7,"direction":"add","amount":"5"})
    } else {
        json!({"trade_id":7,"percent":50})
    };
    let action = if tool == "margin" { "margin" } else { "close" };
    m.preview(2, action, args.clone()).await;
    let before = p.reads(&old, m.answer(2)).await;
    assert!(before["previewDigest"].is_string(), "{before}");
    assert_eq!(before["quote"]["afterHoursLeverageCap"], "5");
    if drift == Drift::Collateral {
        assert_eq!(
            before["intent"]["body"]["collateral"]["amountUsdc"],
            "2000000"
        );
    }
    let mut confirm = args.clone();
    confirm["preview_digest"] = before["previewDigest"].clone();
    m.submit(3, action, confirm.clone()).await;
    let refusal = changed_on_final_read(&p, &mut m, &old, &new, drift, tool).await;
    m.preview(4, action, args).await;
    let fresh = p.reads(&new, m.answer(4)).await;
    if drift != Drift::CapWithoutHeight {
        assert_eq!(refusal["quoteStatus"], "available", "{refusal}");
        assert_eq!(refusal["recovery"]["action"], "confirm_preview");
        for field in ["quote", "intent", "previewDigest"] {
            assert_eq!(refusal["preview"][field], fresh[field]);
        }
    } else {
        assert_eq!(refusal["quoteStatus"], "unavailable", "{refusal}");
        assert_eq!(refusal["recovery"]["action"], "request_preview");
        assert!(
            refusal["error"]
                .as_str()
                .unwrap()
                .contains("reports the contract query height")
        );
        assert!(refusal.get("preview").is_none() && refusal.get("previewDigest").is_none());
    }
    assert!(fresh["previewDigest"].is_string());
    assert_ne!(before["previewDigest"], fresh["previewDigest"]);
    if drift == Drift::Collateral {
        assert_eq!(
            fresh["intent"]["body"]["collateral"]["amountUsdc"],
            "1600000"
        );
    } else {
        assert_eq!(fresh["quote"]["afterHoursLeverageCap"], "4");
        assert_eq!(fresh["quote"]["effectiveLeverage"], "4");
        if tool == "margin" {
            let requested = |doc: &Value| {
                doc["quote"]["requestedLeverage"]
                    .as_str()
                    .unwrap()
                    .parse::<f64>()
                    .unwrap()
            };
            assert!(requested(&before) > 4. && requested(&fresh) < 4.);
        } else {
            assert_eq!(before["intent"], fresh["intent"]);
            assert_eq!(before["quote"]["closedNotionalUsd"], "250");
            assert_eq!(fresh["quote"]["closedNotionalUsd"], "200");
        }
    }
    confirm["preview_digest"] = fresh["previewDigest"].clone();
    m.submit(5, action, confirm).await;
    let r = tokio::select! {
        r = p.mutation(&new) => r,
        err = m.answer(5) => panic!("fresh submission failed: {err}"),
    };
    let input = &r.body["variables"]["input"];
    let key = input["intentKey"].as_str().unwrap().to_owned();
    assert_eq!(input["intent"]["kind"], fresh["intent"]["kind"]);
    assert_eq!(input["intent"]["body"], fresh["intent"]["body"]);
    assert_eq!(p.status(&key), "unknown");
    r.reply(accepted(&key, &fresh["intent"]["kind"])).await;
    let doc = p.reads(&new, m.answer(5)).await;
    assert_eq!(doc["status"], "accepted");
    assert_eq!(doc["intentKey"], key);
    assert_eq!(p.status(&key), "accepted");
    finish(m.child, 0).await;
}

#[tokio::test]
async fn partial_close_collateral() {
    verify("partial_close", Drift::Collateral).await;
}

#[tokio::test]
async fn partial_close_cap() {
    verify("partial_close", Drift::Cap).await;
}

#[tokio::test]
async fn margin_cap() {
    verify("margin", Drift::Cap).await;
}

#[tokio::test]
async fn partial_close_cap_without_height() {
    verify("partial_close", Drift::CapWithoutHeight).await;
}

#[tokio::test]
async fn margin_cap_without_height() {
    verify("margin", Drift::CapWithoutHeight).await;
}

/// Nothing holds back the second change, so callers have to wait for the first
/// one if they want it sized from the new position.
#[tokio::test]
async fn quick_size_changes_are_both_sized_from_the_same_position() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    let mut id = 2;
    for (tool, action, args) in [
        ("partial_close", "close", json!({"trade_id":7,"percent":40})),
        (
            "margin",
            "margin",
            json!({"trade_id":7,"direction":"add","amount":"5"}),
        ),
    ] {
        let case = position(tool, 100_000_000, "10");
        let mut bodies = vec![];
        for _ in 0..2 {
            m.submit(id, action, args.clone()).await;
            let r = tokio::select! {
                r = p.mutation(&case) => r,
                early = m.answer(id) => panic!("{tool} was refused: {early}"),
            };
            let input = &r.body["variables"]["input"];
            let key = input["intentKey"].as_str().unwrap().to_owned();
            let kind = input["intent"]["kind"].clone();
            bodies.push(input["intent"]["body"].clone());
            r.reply(accepted(&key, &kind)).await;
            assert_eq!(m.answer(id).await["status"], "accepted");
            id += 1;
        }
        assert_eq!(bodies[0], bodies[1], "{tool}");
        if tool == "partial_close" {
            assert_eq!(bodies[0]["collateral"]["amountUsdc"], "40000000");
        }
    }
    finish(m.child, 0).await;
}
