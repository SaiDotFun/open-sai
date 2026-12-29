use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use sai_core::storage::{Session, Storage, StorageError};
use serde_json::Value;
use tempfile::tempdir;

const ENDPOINT: &str = "http://127.0.0.1:9345";
const ADDR: &str = "0xAA00000000000000000000000000000000000001";

fn clean_env(command: &mut Command, home: &Path) {
    command
        .env("SAI_HOME", home)
        .env("SAI_LOG", "0")
        .env("SAI_UPDATE_AUTO", "0")
        .env_remove("SAI_ENDPOINT")
        .env_remove("SAI_WS_ENDPOINT")
        .env_remove("SAI_LCD_ENDPOINT")
        .env_remove("SAI_LOG_KEEP_DAYS");
}

fn rust(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sai"));
    clean_env(&mut command, home);
    command
}

fn assert_exit(home: &Path, args: &[&str], code: i32) -> Output {
    let output = rust(home).args(args).output().unwrap();
    assert_eq!(output.status.code(), Some(code), "{args:?}");
    output
}

#[test]
fn auth_status_reads_v2_and_use_migrates_the_complete_account() {
    use aes_gcm::{
        Aes256Gcm, KeyInit,
        aead::{Aead, Payload},
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    let home = tempdir().unwrap();
    let trader = home.path().join("trader");
    fs::create_dir(&trader).unwrap();
    let legacy = trader.join("session.json");
    let current = trader.join("sessions.json");

    // Encode the old single-account format independently of the v3 writer.
    let account = json!({
        "token": "synthetic-v2-fixture",
        "evmAddress": ADDR,
        "expiresAt": "2099-01-01T00:00:00+0000",
        "endpoint": ENDPOINT,
        "extra": {"labels": ["preserve", "me"], "count": 7}
    });
    let key = Sha256::digest(b"sai-cli keyring-backend test; not a secret");
    let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
    let nonce = uuid::Uuid::new_v4();
    let nonce = aes_gcm::Nonce::from_slice(&nonce.as_bytes()[..12]);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: &serde_json::to_vec(&account).unwrap(),
                aad: b"sai-session-v2-test",
            },
        )
        .unwrap();
    let envelope = json!({
        "version": 2, "backend": "test",
        "nonce": STANDARD.encode(nonce), "ciphertext": STANDARD.encode(ciphertext)
    });
    let file = sai_core::files::private_tempfile(&trader, ".v2-").unwrap();
    serde_json::to_writer(file.as_file(), &envelope).unwrap();
    drop(file.persist(&legacy).unwrap());
    let original = fs::read(&legacy).unwrap();

    let status = ["--json", "--endpoint", ENDPOINT, "auth", "status"];
    let before = assert_exit(home.path(), &status, 0);
    let summary: Value = serde_json::from_slice(&before.stdout).unwrap();
    assert_eq!(summary["addr"], ADDR);
    assert_eq!(summary["endpoint"], ENDPOINT);
    assert_eq!(fs::read(&legacy).unwrap(), original);
    assert!(!current.exists());

    assert_exit(home.path(), &["--json", "auth", "use", ADDR], 0);
    assert!(!legacy.exists());
    let migrated: Value = serde_json::from_slice(&fs::read(&current).unwrap()).unwrap();
    assert_eq!(migrated["version"], 3);
    let active = Storage::new(home.path()).load_session(None).unwrap();
    assert_eq!(
        Session::serialize(&active, serde_json::value::Serializer).unwrap(),
        account
    );
    assert_eq!(assert_exit(home.path(), &status, 0).stdout, before.stdout);
}

#[test]
fn missing_home_status_and_list_have_no_side_effects() {
    let root = tempdir().unwrap();
    let home = root.path().join("absent");
    let output = rust(&home)
        .args(["--json", "auth", "list"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{\"accounts\": []}\n");
    assert!(output.stderr.is_empty());
    let output = rust(&home)
        .args(["--json", "auth", "status"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    assert!(output.stderr.is_empty());
    let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
    assert_eq!(error["code"], "SIGNED_OUT");
    assert_eq!(
        error["message"],
        "No Sai session; run `sai auth import` or `sai auth login NAME`"
    );
    assert!(!home.exists());
}

#[test]
fn signed_out_trade_hides_keeper_query_path_in_hint() {
    let home = tempdir().unwrap();
    let endpoint = format!("{ENDPOINT}/query");
    let output = rust(home.path())
        .args(["--json", "--endpoint", &endpoint, "trade", "close", "7"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    assert!(output.stderr.is_empty());
    let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
    assert_eq!(error["code"], "SIGNED_OUT");
    assert_eq!(
        error["hint"],
        r#"sai --endpoint "${SAI_RECONCILE_ENDPOINT:?Set SAI_RECONCILE_ENDPOINT to the original Keeper URL}" auth login NAME"#
    );
}

#[test]
fn signed_out_auth_hint_shows_only_the_keeper_origin() {
    let home = tempdir().unwrap();
    let endpoint = format!("{ENDPOINT}/query");
    let output = rust(home.path())
        .args(["--json", "--endpoint", &endpoint, "auth", "status"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
    assert_eq!(
        error["hint"],
        format!(
            r#"sai --endpoint "${{SAI_RECONCILE_ENDPOINT:?Set SAI_RECONCILE_ENDPOINT to the original Keeper URL at {ENDPOINT}}}" auth login NAME"#
        )
    );
    let output = rust(home.path())
        .args(["--json", "--endpoint", ENDPOINT, "auth", "status"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
    assert_eq!(
        error["hint"],
        format!("sai --endpoint {ENDPOINT} auth login NAME")
    );
}

#[test]
fn auth_output_shows_only_the_origin_but_checks_the_full_endpoint() {
    let home = tempdir().unwrap();
    let endpoint = "http://fixture-user:fixture-password@[::1]:9345/private?key=fixture";
    Storage::new(home.path())
        .save_session(Session::new(
            String::from("synthetic-session").into(),
            ADDR.into(),
            "2099-01-01T00:00:00+0000".into(),
            endpoint.into(),
        ))
        .unwrap();
    for args in [
        &["auth", "status"][..],
        &["auth", "list"][..],
        &["auth", "use", ADDR][..],
    ] {
        let output = rust(home.path())
            .env("SAI_ENDPOINT", endpoint)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} failed");
        assert!(output.stderr.is_empty());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        let summary = if args[1] == "list" {
            &value["accounts"][0]
        } else {
            &value
        };
        assert!(summary["endpoint"] == "http://[::1]:9345");
        assert_eq!(summary["expiresAt"], "2099-01-01T00:00:00+0000");
    }
    let output = rust(home.path())
        .args([
            "--text",
            "--endpoint",
            "http://[::1]:9345",
            "auth",
            "status",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"Error: Stored session belongs to another Keeper endpoint\n"
    );
}

#[test]
fn local_commands_reject_an_invalid_lcd_setting_before_accessing_storage() {
    let home = tempdir().unwrap();
    let config = home.path().join("config.toml");
    fs::write(&config, "[lcd]\nendpoint = false\n").unwrap();
    let expected = format!(
        "Error: {}: Invalid value for lcd.endpoint: expected a URL string\n",
        config.display()
    );
    for args in [
        &["auth", "list"][..],
        &["auth", "status"][..],
        &["intent", "local", ADDR][..],
    ] {
        let output = rust(home.path()).arg("--text").args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, expected.as_bytes());
    }
    assert!(!home.path().join("trader").exists());
}

#[test]
fn url_validation_rejects_malformed_authorities_without_echoing_them() {
    let home = tempdir().unwrap();
    for bad in [
        "https://fixture-user:fixture-password@example.test：80",
        "https://[::1]suffix",
        "https://[::1%]",
    ] {
        let output = rust(home.path())
            .env("SAI_LCD_ENDPOINT", bad)
            .args(["auth", "list"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.is_empty());
        let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
        assert_eq!(
            error["message"],
            "SAI_LCD_ENDPOINT: Invalid value for lcd.endpoint: expected a URL starting with https:// or http://"
        );
    }
}

#[test]
fn invalid_settings_diagnostics_omit_supplied_values() {
    let home = tempdir().unwrap();
    let marker = "synthetic-secret-setting-value";
    for (variable, key, code) in [
        ("SAI_UPDATE_AUTO", "update.auto", 2),
        ("SAI_ENDPOINT", "keeper.endpoint", 2),
        ("SAI_WS_ENDPOINT", "keeper.ws_endpoint", 2),
        ("SAI_LCD_ENDPOINT", "lcd.endpoint", 2),
        ("SAI_TRADE_REQUIRE_PREVIEW", "trade.require_preview", 2),
        ("SAI_LOG", "logs.enabled", 0),
        ("SAI_LOG_KEEP_DAYS", "logs.keep_days", 0),
    ] {
        let output = rust(home.path())
            .env("SAI_LOG", "1")
            .env(variable, marker)
            .args(["--json", "auth", "list"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{variable}");
        let diagnostic = if code == 0 {
            String::from_utf8(output.stderr).unwrap()
        } else {
            assert!(output.stderr.is_empty());
            let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
            assert_eq!(error["code"], "INVALID_REQUEST");
            error["message"].as_str().unwrap().to_owned()
        };
        assert!(!diagnostic.contains(marker), "{variable} echoed its value");
        assert!(diagnostic.contains(variable) && diagnostic.contains(key));
        if variable == "SAI_UPDATE_AUTO" {
            assert!(diagnostic.contains("expected true or false"));
        }
    }

    fs::write(
        home.path().join("config.toml"),
        format!("[update]\nauto = {marker}\n"),
    )
    .unwrap();
    let output = rust(home.path()).args(["auth", "list"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("Cannot parse") && !message.contains(marker));
}

#[test]
fn invalid_settings_have_stable_exit_codes_for_local_commands() {
    let home = tempdir().unwrap();
    let config = home.path().join("config.toml");
    for invalid in [
        "[lcd]\nendpoint = false\n",
        "[keeper]\nws_endpoint = 'http://localhost'\n",
    ] {
        fs::write(&config, invalid).unwrap();
        assert_exit(home.path(), &["--json", "auth", "list"], 2);
        assert_exit(home.path(), &["--json", "auth", "status"], 2);
        assert_exit(home.path(), &["--json", "intent", "local", ADDR], 2);
    }
    fs::remove_file(config).unwrap();
    for flag in ["--ws-endpoint", "--lcd-endpoint"] {
        assert_exit(home.path(), &["--json", flag, "invalid", "auth", "list"], 2);
    }
    assert!(!home.path().join("trader").exists());

    fs::write(
        home.path().join("config.toml"),
        "[future]\nnumber = 9223372036854775809\n[logs]\nkeep_days = 9223372036854775809\n",
    )
    .unwrap();
    assert_exit(home.path(), &["--json", "auth", "list"], 0);
}

#[test]
fn opening_a_second_connection_keeps_the_reservation_locked() {
    let home = tempdir().unwrap();
    let storage = Storage::new(home.path());
    let writer = storage.open_ledger().unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let reader = storage.open_ledger().unwrap();
    reader.busy_timeout(std::time::Duration::ZERO).unwrap();
    let count: i64 = reader
        .query_row("SELECT count(*) FROM intents", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
    let error = reader.execute_batch("BEGIN IMMEDIATE").unwrap_err();
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );

    writer
        .execute(
            "INSERT INTO intents (id, endpoint, account, kind, status)
             VALUES ('first', ?1, ?2, 'OPEN_TRADE', 'unknown')",
            [ENDPOINT, &ADDR.to_ascii_lowercase()],
        )
        .unwrap();
    writer.execute_batch("COMMIT").unwrap();
    let second = Storage::new(home.path());
    assert!(matches!(
        second.pending("second", ENDPOINT, ADDR, "OPEN_TRADE", ""),
        Err(StorageError::RecentOpenPending { key, .. }) if key == "first"
    ));
    assert_eq!(second.list_pending(ENDPOINT, ADDR).unwrap().len(), 1);

    let observed = assert_exit(
        home.path(),
        &["--json", "--endpoint", ENDPOINT, "intent", "local", ADDR],
        0,
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&observed.stdout).unwrap(),
        serde_json::json!([{"intentKey": "first", "kind": "OPEN_TRADE", "status": "unknown"}])
    );
}
