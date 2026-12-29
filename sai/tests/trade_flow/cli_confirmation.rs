use super::*;
use sha2::{Digest, Sha256};

// Rebuild the digest from public CLI terms so only the selected route field changes.
fn digest(preview: &Value) -> String {
    let mut terms = json!({});
    for field in [
        "addr",
        "intent",
        "positionRoute",
        "quote",
        "collateralBaseUnits",
    ] {
        if let Some(value) = preview.get(field) {
            terms[field] = value.clone();
        }
    }
    terms.sort_all_objects();
    format!("{:x}", Sha256::digest(terms.to_string()))
}

async fn confirm_route(args: &[&str], fixture_id: &str, kind: &str) {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let case = fixture(fixture_id);
    let run = |extra: &[&str]| p.start(&[args, extra].concat());
    let preview = p.reads(&case, result(run(&["--dry-run"]), 0)).await;
    let valid = digest(&preview);
    assert_eq!(preview["previewDigest"], valid, "{preview}");
    let ledger = p.store().open_ledger().unwrap();
    for (field, old) in [("chainId", "old-chain"), ("contractAddress", "nibi1old")] {
        assert!(preview["positionRoute"][field].is_string());
        let mut stale = preview.clone();
        stale["positionRoute"][field] = json!(old);
        let child = run(&["--preview-digest", &digest(&stale)]);
        let out = p.reads(&case, finish(child, 4)).await;
        assert!(out.stderr.is_empty());
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "PREVIEW_MISMATCH", "{field}: {doc}");
        assert_eq!(doc["error"]["retryable"], true);
        assert!(
            doc["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--dry-run")
        );
        let count: i64 = ledger
            .query_row("SELECT count(*) FROM intents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
    let child = run(&["--preview-digest", &valid]);
    let result = result(child, 0);
    tokio::pin!(result);
    let r = tokio::select! {
        r = p.mutation(&case) => r,
        doc = &mut result => panic!("no dispatch for valid digest: {doc}"),
    };
    let input = &r.body["variables"]["input"];
    let key = input["intentKey"].as_str().unwrap().to_owned();
    assert_eq!(input["intent"]["kind"], kind);
    assert_eq!(input["intent"]["body"], preview["intent"]["body"]);
    assert_eq!(p.status(&key), "unknown");
    r.reply(accepted(&key, &json!(kind))).await;
    let doc = p.reads(&case, result).await;
    assert_eq!(doc["status"], "accepted");
    assert_eq!(doc["intentKey"], key);
    assert_eq!(p.status(&key), "accepted");
    let entity = if kind == "OPEN_TRADE" { "" } else { "7" };
    let rows: Vec<(String, String, String)> = ledger
        .prepare("SELECT id,kind,entity FROM intents")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, [(key, kind.to_owned(), entity.to_owned())]);
}

#[tokio::test]
async fn limit_open() {
    confirm_route(OPEN, "mcp-trade-open-confirmation", "OPEN_TRADE").await;
}

#[tokio::test]
async fn close() {
    confirm_route(
        &["--json", "trade", "close", "7"],
        "mcp-trade-close-confirmation",
        "CLOSE_POSITION",
    )
    .await;
}

#[tokio::test]
async fn cancel_order() {
    confirm_route(
        &["--json", "trade", "close", "7", "--cancel-order"],
        "trade-cancel",
        "CANCEL_PENDING_TRADE",
    )
    .await;
}

#[tokio::test]
async fn cancel_alias() {
    confirm_route(
        &["--json", "trade", "cancel", "7"],
        "trade-cancel-alias",
        "CANCEL_PENDING_TRADE",
    )
    .await;
}

#[tokio::test]
async fn tpsl() {
    confirm_route(
        &["--json", "trade", "tpsl", "7", "--take-profit", "110"],
        "mcp-trade-tpsl-confirmation",
        "UPDATE_TRADE",
    )
    .await;
}

#[tokio::test]
async fn leverage() {
    confirm_route(
        &[
            "--json",
            "trade",
            "leverage",
            "7",
            "--leverage",
            "1.818181818181818182",
        ],
        "mcp-trade-leverage-confirmation",
        "UPDATE_TRADE",
    )
    .await;
}
