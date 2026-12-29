use super::*;

#[derive(Clone, Copy, PartialEq)]
enum Selection {
    SwitchDuringConfirmation,
    Explicit,
}

async fn accounts(selection: Selection) -> Profile {
    let p = Profile::new().await;
    p.save(OTHER, "fixture-token-b");
    p.save(ADDR, "fixture-token-a");
    if selection == Selection::Explicit {
        p.store().use_session(OTHER).unwrap();
    }
    p
}

// Profile::request checks only header presence. Keep the actual values here
// so a duplicate or a token from a different account fails the test.
async fn request_with_auth(p: &Profile) -> (Request, Vec<String>) {
    loop {
        let (stream, _) = p.listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line.starts_with("GET / HTTP/") {
            continue;
        }
        let path = line.split_whitespace().nth(1).unwrap().to_owned();
        let mut auth = Vec::new();
        let mut len = 0;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (key, value) = line.split_once(':').unwrap();
            if key.eq_ignore_ascii_case("content-length") {
                len = value.trim().parse().unwrap();
            } else if key.eq_ignore_ascii_case("authorization") {
                auth.push(value.trim().to_owned());
            }
        }
        let mut bytes = vec![0; len];
        reader.read_exact(&mut bytes).await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        return (
            Request {
                stream: reader.into_inner(),
                path,
                body,
            },
            auth,
        );
    }
}

async fn check_submission(
    p: &Profile,
    case: &Value,
    selection: Selection,
    answer: impl Future<Output = Value>,
) {
    let dispatch = async {
        // Hold the first live route read after the command has selected A.
        let (route, auth) = request_with_auth(p).await;
        assert!(route.query().contains("oneClickTrading"));
        assert!(auth.is_empty());
        let expected = if selection == Selection::SwitchDuringConfirmation {
            assert_eq!(p.store().load_session(None).unwrap().addr(), ADDR);
            p.save(ADDR, "fixture-token-a-renewed");
            p.store().use_session(OTHER).unwrap();
            "Bearer fixture-token-a-renewed"
        } else {
            "Bearer fixture-token-a"
        };
        assert_eq!(p.store().load_session(None).unwrap().addr(), OTHER);
        route.replay(case).await;

        loop {
            let (r, auth) = request_with_auth(p).await;
            if r.query().contains("recordUserIntent") {
                assert_eq!(auth, [expected]);
                let input = &r.body["variables"]["input"];
                let key = input["intentKey"].as_str().unwrap().to_owned();
                assert_eq!(input["intent"]["kind"], "OPEN_TRADE");
                // Profile::status also checks the ledger owner is ADDR.
                assert_eq!(p.status(&key), "unknown");
                r.reply(accepted(&key, &json!("OPEN_TRADE"))).await;
                return key;
            }
            assert!(auth.is_empty());
            r.replay(case).await;
        }
    };
    tokio::pin!(answer);
    let key = tokio::select! {
        key = timeout(LIMIT, dispatch) => key.expect("waiting for confirmed submission"),
        early = &mut answer => panic!("confirmation ended before submission: {early}"),
    };
    let receipt = answer.await;
    assert_eq!(receipt["intentKey"], key);
    assert_eq!(receipt["status"], "accepted");
    assert_eq!(receipt["addr"], ADDR);
    assert_eq!(p.status(&key), "accepted");
    assert_eq!(p.store().load_session(None).unwrap().addr(), OTHER);
}

async fn cli(selection: Selection) {
    let p = accounts(selection).await;
    let case = fixture("mcp-trade-open-confirmation");
    let mut args = OPEN.to_vec();
    if selection == Selection::Explicit {
        args.splice(0..0, ["--as", ADDR]);
    }
    let preview = p.start(&[args.as_slice(), &["--dry-run"]].concat());
    let doc = p.reads(&case, result(preview, 0)).await;
    assert_eq!(doc["addr"], ADDR);
    args.extend(["--preview-digest", doc["previewDigest"].as_str().unwrap()]);
    check_submission(&p, &case, selection, result(p.start(&args), 0)).await;
}

async fn mcp(selection: Selection) {
    let p = accounts(selection).await;
    let case = fixture("mcp-trade-open-confirmation");
    let mut m = Mcp::start(&p).await;
    let mut args = case["actions"][0]["mcp"][2]["request"]["params"]["arguments"].clone();
    if selection == Selection::Explicit {
        args["addr"] = json!(ADDR);
    }
    m.call(2, "preview_open", args.clone()).await;
    let doc = p.reads(&case, m.answer(2)).await;
    assert_eq!(doc["addr"], ADDR);
    args["preview_digest"] = doc["previewDigest"].clone();
    args["reference_price"] = doc["referencePrice"].clone();
    m.call(3, "trade_open", args).await;
    check_submission(&p, &case, selection, m.answer(3)).await;
    finish(m.child, 0).await;
}

#[tokio::test]
async fn cli_switch_during_confirmation_reloads_original_account() {
    cli(Selection::SwitchDuringConfirmation).await;
}

#[tokio::test]
async fn cli_as_uses_nonactive_account() {
    cli(Selection::Explicit).await;
}

#[tokio::test]
async fn mcp_switch_during_confirmation_reloads_original_account() {
    mcp(Selection::SwitchDuringConfirmation).await;
}

#[tokio::test]
async fn mcp_addr_uses_nonactive_account() {
    mcp(Selection::Explicit).await;
}
