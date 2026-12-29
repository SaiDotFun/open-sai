use super::*;
use sai_core::storage::StorageError;

const OWNER: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const BARE: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
const NIBI: &str = "nibi1hwamhwamhwamhwamhwamhwamhwamhwamc9gs8a";

#[tokio::test]
async fn local_recovery_finds_the_same_reservation_by_alias() {
    let p = Profile::new().await;
    let store = p.store();
    store
        .pending("K", &p.endpoint, OWNER, "OPEN_TRADE", "")
        .unwrap();
    store
        .pending("other-account", &p.endpoint, OTHER, "OPEN_TRADE", "")
        .unwrap();
    store
        .pending(
            "other-route",
            &format!("{}/other", p.endpoint),
            OWNER,
            "OPEN_TRADE",
            "",
        )
        .unwrap();
    let expected = json!([{"intentKey":"K","kind":"OPEN_TRADE","status":"unknown"}]);
    let mut m = Mcp::start(&p).await;
    for (id, addr) in (2..).zip([OWNER, &OWNER[2..], BARE, NIBI]) {
        let cli = p.start(&["--json", "intent", "local", addr]);
        assert_eq!(result(cli, 0).await, expected, "CLI {addr}");
        m.call(id, "intent_status", json!({"view":"local","addr":addr}))
            .await;
        let report = m.answer(id).await;
        assert_eq!(report["addr"], addr);
        assert_eq!(report["intents"], expected, "MCP {addr}");
    }
    finish(m.child, 0).await;
}

#[tokio::test]
async fn status_keeps_wire_spelling_and_updates_the_canonical_ledger() {
    let p = Profile::new().await;
    let store = p.store();
    store
        .pending("K", &p.endpoint, OWNER, "OPEN_TRADE", "")
        .unwrap();
    let mut m = Mcp::start(&p).await;
    let mut pending = row("pending_exec");
    pending["evmAddress"] = json!(OWNER);
    pending["nibiAddress"] = json!(NIBI);
    let cli = p.start(&["--json", "intent", "status", NIBI, "--key", "K"]);
    let request = p.request().await;
    assert_eq!(request.body["variables"]["user"], NIBI);
    request
        .reply(json!({"data":{"userIntents":[pending]}}))
        .await;
    assert_eq!(result(cli, 0).await["outcome"], "pending");
    assert_eq!(
        store.intent_record(&p.endpoint, "K").unwrap(),
        Some((OWNER.into(), "pending".into()))
    );
    m.call(2, "intent_status", json!({"addr":BARE,"key":"K"}))
        .await;
    let request = p.request().await;
    assert_eq!(request.body["variables"]["user"], BARE);
    pending["lifecycleStep"] = json!("exec_fail");
    request
        .reply(json!({"data":{"userIntents":[pending]}}))
        .await;
    assert_eq!(m.answer(2).await["addr"], BARE);
    assert_eq!(
        store.intent_record(&p.endpoint, "K").unwrap(),
        Some((OWNER.into(), "terminal".into()))
    );
    finish(m.child, 0).await;
}

#[tokio::test]
async fn aliases_cannot_bypass_reservations_or_lose_status_changes() {
    let p = Profile::new().await;
    let s = p.store();
    s.pending("K", &p.endpoint, NIBI, "OPEN_TRADE", "").unwrap();
    assert_eq!(
        s.intent_record(&p.endpoint, "K").unwrap(),
        Some((OWNER.into(), "unknown".into()))
    );
    assert!(matches!(
        s.pending("retry", &p.endpoint, BARE, "OPEN_TRADE", ""),
        Err(StorageError::RecentOpenPending { key, .. }) if key == "K"
    ));
    assert_eq!(
        s.set_status("K", &p.endpoint, BARE, IntentStatus::Pending)
            .unwrap()
            .as_deref(),
        Some("pending")
    );
    assert!(matches!(
        s.pending("close", &p.endpoint, NIBI, "CLOSE_POSITION", "7"),
        Err(StorageError::UncertainIntent(key)) if key == "K"
    ));
    s.pending("aged", &p.endpoint, OTHER, "OPEN_TRADE", "")
        .unwrap();
    assert_eq!(
        s.mark_absent("aged", &p.endpoint, &OTHER[2..], 60.0, Some(1e12))
            .unwrap()
            .as_deref(),
        Some("absent")
    );
}

#[tokio::test]
async fn session_alias_selects_and_removes_only_the_requested_account() {
    let p = Profile::new().await;
    p.save(OWNER, "fixture-token-a");
    p.save(OTHER, "fixture-token-b");
    let status = result(p.start(&["--json", "--as", NIBI, "auth", "status"]), 0).await;
    assert_eq!(status["addr"], OWNER);
    assert_eq!(p.store().load_session(None).unwrap().addr(), OTHER);
    let mut m = Mcp::start(&p).await;
    for (id, addr, selected) in [(2, BARE, OWNER), (3, OTHER, OTHER)] {
        m.call(id, "auth_use", json!({"addr":addr})).await;
        let accounts = m.answer(id).await["accounts"].clone();
        let mut rows = accounts.as_array().unwrap().iter();
        assert!(rows.any(|row| row["active"] == true && row["addr"] == selected));
    }
    let removed = result(p.start(&["--json", "auth", "logout", NIBI]), 0).await;
    assert_eq!(removed["addr"], OWNER);
    assert!(p.store().load_session(Some(OWNER)).is_err());
    assert_eq!(p.store().load_session(None).unwrap().addr(), OTHER);
    finish(m.child, 0).await;
}

async fn check_finality(actor: &str) {
    let p = Profile::new().await;
    p.reserve();
    let mut provisional = row("exec_finality_observed");
    provisional["execActor"] = json!(actor);
    let mut unrelated = fill("position_opened");
    unrelated["txHash"] = json!("b".repeat(64));
    let status = || p.start(&["--json", "intent", "status", ADDR, "--key", "K"]);
    for history in [json!([]), json!([unrelated])] {
        let child = status();
        p.intents(json!([provisional])).await;
        p.history(history.clone()).await;
        let response = result(child, 0);
        tokio::pin!(response);
        // Keeper may be one index refresh behind. Supply the same evidence on retry.
        let report = tokio::select! {
            early = &mut response => early,
            () = p.history(history) => response.await,
        };
        assert_eq!(report["matchedTradeHistory"], json!([]));
        assert_eq!(report["outcome"], "pending");
        assert_eq!(p.status("K"), "pending");
        assert!(matches!(
            p.store().pending("retry", &p.endpoint, ADDR, "OPEN_TRADE", ""),
            Err(StorageError::RecentOpenPending { key, .. }) if key == "K"
        ));
    }
    let child = status();
    p.intents(json!([provisional])).await;
    p.history(json!([fill("position_opened")])).await;
    let report = result(child, 0).await;
    assert_eq!(report["matchedTradeHistory"][0]["id"], 8);
    assert_eq!(p.status("K"), "terminal");
    p.store()
        .pending("retry", &p.endpoint, ADDR, "OPEN_TRADE", "")
        .unwrap();
}

#[tokio::test]
async fn server_finality_requires_matching_history() {
    check_finality("server").await;
}

#[tokio::test]
async fn user_finality_requires_matching_history() {
    check_finality("user").await;
}
