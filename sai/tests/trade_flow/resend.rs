//! What happens to a trade, and to the next one, when Keeper does not answer.

use super::*;

impl Profile {
    /// Receive the next attempt, which must repeat the first request exactly.
    pub(super) async fn resend(&self, first: &Value) -> Request {
        let r = self.request().await;
        assert_eq!(r.body, *first);
        r
    }

    /// Start a limit open and lose Keeper's reply to every attempt.
    async fn lose(&self) -> String {
        let child = self.start(OPEN);
        let r = self.submission().await;
        let sent = r.body.clone();
        drop(r);
        for _ in 0..2 {
            drop(self.resend(&sent).await);
        }
        let doc = result(child, 5).await;
        let key = intent_key(&sent);
        assert_eq!(doc["error"]["code"], "OUTCOME_UNKNOWN");
        assert_eq!(doc["error"]["intentKey"], key);
        assert!(!doc.to_string().contains(&self.endpoint));
        assert_eq!(self.status(&key), "unknown");
        key
    }

    /// Start a limit open that Keeper accepts.
    async fn open(&self) -> String {
        let child = self.start(OPEN);
        let r = self.submission().await;
        let key = intent_key(&r.body);
        r.reply(accepted(&key, &json!("OPEN_TRADE"))).await;
        assert_eq!(result(child, 0).await["intentKey"], key);
        assert_eq!(self.status(&key), "accepted");
        key
    }
}

fn intent_key(sent: &Value) -> String {
    let key = &sent["variables"]["input"]["intentKey"];
    key.as_str().unwrap().to_owned()
}

/// A refused trade, and a session that Keeper no longer accepts.
fn rejections() -> [Value; 2] {
    [
        json!({"errors":[{"extensions":{"code":"INTENT_NOT_ACCEPTED"}}]}),
        json!({"errors":[{"message":"session token expired"}],"data":null}),
    ]
}

#[tokio::test]
async fn a_reply_lost_after_admission_gives_one_trade() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let child = p.start(OPEN);
    let r = p.submission().await;
    let sent = r.body.clone();
    let key = intent_key(&sent);
    // Keeper admitted this attempt, but its reply never arrives.
    drop(r);
    let r = p.resend(&sent).await;
    r.reply(accepted(&key, &json!("OPEN_TRADE"))).await;
    let doc = result(child, 0).await;
    assert_eq!(doc["status"], "accepted");
    assert_eq!(doc["intentKey"], key);
    let rows = p.store().list_pending(&p.endpoint, ADDR).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(p.status(&key), "accepted");
}

#[tokio::test]
async fn a_rejection_is_not_retried() {
    for refusal in rejections() {
        let p = Profile::new().await;
        p.save(ADDR, "fixture-token");
        let child = p.start(OPEN);
        let r = p.submission().await;
        let key = intent_key(&r.body);
        r.reply(refusal).await;
        let doc = tokio::select! {
            doc = result(child, 4) => doc,
            r = p.request() => panic!("sent again: {}", r.query()),
        };
        assert_eq!(doc["error"]["code"], "ADMISSION_REJECTED");
        assert_eq!(p.status(&key), "rejected");
    }
}

#[tokio::test]
async fn a_rejection_after_a_lost_reply_leaves_the_outcome_unknown() {
    for refusal in rejections() {
        let p = Profile::new().await;
        p.save(ADDR, "fixture-token");
        let child = p.start(OPEN);
        let r = p.submission().await;
        let sent = r.body.clone();
        let key = intent_key(&sent);
        drop(r);
        p.resend(&sent).await.reply(refusal).await;
        let doc = result(child, 5).await;
        assert_eq!(doc["error"]["code"], "OUTCOME_UNKNOWN");
        assert_eq!(doc["error"]["intentKey"], key);
        assert_eq!(p.status(&key), "unknown");
    }
}

#[tokio::test]
async fn trades_go_out_while_earlier_ones_are_accepted_or_unknown() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let first = p.open().await;
    let second = p.open().await;
    assert_ne!(first, second);
    let lost = p.lose().await;
    let third = p.open().await;
    assert_ne!(lost, third);

    // An old caller can still send the retired argument.
    let case = fixture("mcp-trade-open-confirmation");
    let mut args = previewed(&case);
    args["allow_concurrent_open"] = json!(true);
    let mut m = Mcp::start(&p).await;
    m.submit(2, "open", args).await;
    let r = tokio::select! {
        r = p.mutation(&case) => r,
        early = m.answer(2) => panic!("refused: {early}"),
    };
    let key = intent_key(&r.body);
    r.reply(accepted(&key, &json!("OPEN_TRADE"))).await;
    assert_eq!(m.answer(2).await["intentKey"], key);

    // The lost trade can still be checked.
    m.call(3, "intent_status", json!({"key":lost})).await;
    let mut failed = row("exec_fail");
    failed["intentKey"] = json!(lost);
    p.intents(json!([failed])).await;
    m.answer(3).await;
    assert_eq!(p.status(&lost), "terminal");
    finish(m.child, 0).await;

    let mut args = OPEN.to_vec();
    args.push("--allow-concurrent-open");
    let child = p.start(&args);
    let r = p.submission().await;
    let key = intent_key(&r.body);
    r.reply(accepted(&key, &json!("OPEN_TRADE"))).await;
    assert_eq!(result(child, 0).await["intentKey"], key);
}

#[tokio::test]
async fn a_process_killed_while_sending_leaves_a_key_to_check() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut child = p.start(OPEN);
    let r = p.submission().await;
    let key = intent_key(&r.body);
    child.kill().await.unwrap();
    drop(r);
    let rows = result(p.start(&["--json", "intent", "local", ADDR]), 0).await;
    let expected = json!([{"intentKey":key,"kind":"OPEN_TRADE","status":"unknown"}]);
    assert_eq!(rows, expected);
    let child = p.start(&["--json", "intent", "status", ADDR, "--key", &key]);
    let mut admitted = row("jwt_pass");
    admitted["intentKey"] = json!(key);
    p.intents(json!([admitted])).await;
    result(child, 0).await;
    assert_eq!(p.status(&key), "accepted");
}
