use super::*;
use sai_core::storage::{IntentStatus, Session, Storage};
use std::os::unix::fs::{PermissionsExt, symlink};

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}
fn chmod(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap()
}

fn doctor(home: &Path, fix: bool, exit: i32) -> Value {
    let mut cmd = sai(home);
    cmd.env("SAI_ENDPOINT", ENDPOINT)
        .args(["--json", "doctor", "--offline"]);
    if !fix {
        cmd.arg("--no-fix");
    }
    let report = json_exit(&mut cmd, exit);
    assert!(!report.to_string().contains(MARKER));
    let report = if exit == 0 {
        &report
    } else {
        &report["error"]["details"]
    };
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].as_str().unwrap().to_owned(), c.clone()))
        .collect()
}

#[test]
fn ledger_expiry() {
    let h = tempdir().unwrap();
    let s = Storage::new(h.path());
    fs::create_dir(h.path().join("trader")).unwrap();
    let db = rusqlite::Connection::open(h.path().join("trader/intents.sqlite3")).unwrap();
    db.execute_batch("CREATE TABLE intents (id TEXT PRIMARY KEY, endpoint TEXT NOT NULL, account TEXT NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL, entity TEXT NOT NULL DEFAULT '')").unwrap();
    db.execute(
        "INSERT INTO intents VALUES (?, ?, ?, 'CLOSE_POSITION', 'unknown', '7')",
        [KEY, ENDPOINT, ADDR],
    )
    .unwrap();
    drop(db);
    let t = chrono::DateTime::parse_from_rfc3339("2026-11-23T00:00:00Z")
        .unwrap()
        .timestamp() as f64;
    let absent = |now| {
        s.mark_absent(KEY, ENDPOINT, ADDR, 60., Some(now))
            .unwrap()
            .unwrap()
    };
    assert_eq!(absent(t + 60.), "unknown");
    assert!(
        s.pending("retry", ENDPOINT, ADDR, "CLOSE_POSITION", "7")
            .is_err()
    );
    assert_eq!(absent(t + 61.), "absent");
    s.pending("retry", ENDPOINT, ADDR, "CLOSE_POSITION", "7")
        .unwrap();
    assert!(
        s.mark_absent("missing", ENDPOINT, ADDR, 0., None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn ledger_open_guard() {
    let h = tempdir().unwrap();
    let s = Storage::new(h.path());
    let reserve = |key, allow| s.reserve(key, ENDPOINT, ADDR, "OPEN_TRADE", "", allow);
    reserve(KEY, false).unwrap();
    assert!(reserve("retry", false).is_err());
    reserve("override", true).unwrap();
    s.set_status("override", ENDPOINT, ADDR, IntentStatus::NotSent)
        .unwrap();
    s.set_status(KEY, ENDPOINT, ADDR, IntentStatus::Accepted)
        .unwrap();
    let db = s.open_ledger().unwrap();
    db.execute("UPDATE intents SET created_at=0", []).unwrap();
    assert!(
        s.pending(
            "retry",
            ENDPOINT,
            &ADDR.to_ascii_uppercase(),
            "OPEN_TRADE",
            ""
        )
        .is_err()
    );
    s.pending("other", "https://other.invalid", ADDR, "OPEN_TRADE", "")
        .unwrap();
    s.pending("account", ENDPOINT, "another", "OPEN_TRADE", "")
        .unwrap();
    s.pending("close", ENDPOINT, ADDR, "CLOSE_POSITION", "7")
        .unwrap();
    s.set_status(KEY, ENDPOINT, ADDR, IntentStatus::Pending)
        .unwrap();
    assert!(reserve("retry", true).is_err());
    // Older clients consult status alone when checking a reservation.
    let status: String = db
        .query_row("SELECT status FROM intents WHERE id=?", [KEY], |r| r.get(0))
        .unwrap();
    assert_eq!(status, "unknown");
}

#[test]
fn private_home() {
    let root = tempdir().unwrap();
    let home = root.path().join("parent/profile");
    chmod(root.path(), 0o750);
    let mut writers = Vec::new();
    for i in 0..4 {
        let mut cmd = sai(root.path());
        cmd.env("SAI_HOME", &home)
            .env("SAI_LOG", "1")
            .args(["config", "get", "logs.enabled"])
            .stdout(std::process::Stdio::null());
        use std::os::unix::process::CommandExt;
        // Only the child changes its umask. umask is async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                libc::umask(if i % 2 == 0 { 0 } else { 0o777 });
                Ok(())
            });
        }
        writers.push(cmd.spawn().unwrap());
    }
    for mut child in writers {
        assert!(child.wait().unwrap().success());
    }
    assert_eq!(mode(root.path()), 0o750);
    for path in [home.parent().unwrap(), &home, &home.join("logs")] {
        assert_eq!(mode(path), 0o700, "{path:?}");
    }
}

#[test]
fn doctor_session() {
    for (expiry, url, exit) in [
        ("2099-01-01T00:00:00Z", ENDPOINT, 0),
        ("2020-01-01T00:00:00Z", ENDPOINT, 1),
        ("2099-01-01T00:00:00", ENDPOINT, 1),
        ("2099-01-01T00:00:00Z", "https://other.invalid", 1),
    ] {
        let h = tempdir().unwrap();
        let s = Storage::new(h.path());
        s.save_session(Session::new(
            MARKER.to_string().into(),
            ADDR.into(),
            expiry.into(),
            url.into(),
        ))
        .unwrap();
        let checks = doctor(h.path(), false, exit);
        assert_eq!(
            checks["session"]["status"],
            if exit == 0 { "pass" } else { "fail" }
        );
        assert_eq!(checks["intents"]["status"], "pass");
        let out = sai(h.path())
            .env("SAI_ENDPOINT", ENDPOINT)
            .args(["--text", "doctor", "--offline", "--no-fix"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(exit));
        assert!(
            !String::from_utf8([out.stdout, out.stderr].concat())
                .unwrap()
                .contains(MARKER)
        );
    }
}

#[test]
fn doctor_paths() {
    for name in ["trader", "trader/intents.sqlite3", "trader/history", "logs"] {
        for hard in [false, true] {
            let h = tempdir().unwrap();
            let target = h.path().join("foreign");
            if name.contains('/') {
                fs::create_dir(h.path().join("trader")).unwrap();
                fs::write(&target, MARKER).unwrap();
            } else if hard {
                continue;
            } else {
                fs::create_dir(&target).unwrap();
            }
            chmod(&target, 0o755);
            if hard {
                fs::hard_link(&target, h.path().join(name)).unwrap()
            } else {
                symlink(&target, h.path().join(name)).unwrap()
            }
            let checks = doctor(h.path(), true, 1);
            assert_eq!(
                checks[if name == "logs" { "logs" } else { "home" }]["status"],
                "fail",
                "{name} {checks}"
            );
            assert_eq!(mode(&target), 0o755);
            if target.is_dir() {
                assert_eq!(fs::read_dir(target).unwrap().count(), 0)
            } else {
                assert_eq!(fs::read_to_string(target).unwrap(), MARKER)
            }
        }
    }
}

#[test]
fn doctor_logs() {
    let h = tempdir().unwrap();
    let logs = h.path().join("logs");
    fs::create_dir(&logs).unwrap();
    let own = logs.join("cli-2026-11-23.jsonl");
    let foreign = logs.join("cli-2026-11-23.jsonl\n");
    for path in [&own, &foreign] {
        fs::write(path, "").unwrap();
        chmod(path, 0o644);
    }
    chmod(&logs, 0o755);
    chmod(h.path(), 0o755);
    let before = doctor(h.path(), false, 0);
    assert_eq!(before["logs"]["details"]["files"], 1);
    assert_eq!(mode(&own), 0o644);
    doctor(h.path(), true, 0);
    assert_eq!(mode(&own), 0o644);
    assert_eq!(mode(&foreign), 0o644);
    assert_eq!(mode(h.path()), 0o755);
    fs::remove_file(foreign).unwrap();
    fs::write(
        &own,
        format!("{}\n", logs::event("command.start", 1, json!({}))),
    )
    .unwrap();
    Storage::new(h.path()).open_ledger().unwrap();
    doctor(h.path(), true, 0);
    assert_eq!(mode(h.path()), 0o700);
    assert_eq!(mode(&own), 0o600);
}

#[test]
fn doctor_ledger() {
    let h = tempdir().unwrap();
    let s = Storage::new(h.path());
    let db = s.open_ledger().unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    db.execute("INSERT INTO intents(id,endpoint,account,kind,status,entity) VALUES(?,?,?,'CLOSE_POSITION','unknown','7')",[KEY,ENDPOINT,ADDR]).unwrap();
    let snapshot = || {
        let root = h.path().join("trader");
        [
            "intents.sqlite3",
            "intents.sqlite3-wal",
            "intents.sqlite3-shm",
        ]
        .map(|name| fs::read(root.join(name)).unwrap())
    };
    let before = snapshot();
    let checks = doctor(h.path(), false, 0);
    assert_eq!(checks["intents"]["status"], "warn");
    assert_eq!(checks["intents"]["details"]["otherAccounts"]["unknown"], 1);
    assert!(!checks.to_string().contains(KEY));
    assert!(snapshot() == before);
    db.execute_batch("PRAGMA user_version=42").unwrap();
    drop(db);
    let ledger = h.path().join("trader/intents.sqlite3");
    let before = fs::read(&ledger).unwrap();
    assert_eq!(doctor(h.path(), true, 1)["intents"]["status"], "fail");
    assert_eq!(fs::read(&ledger).unwrap(), before);
    fs::write(&ledger, MARKER).unwrap();
    assert_eq!(doctor(h.path(), true, 1)["intents"]["status"], "fail");
    assert_eq!(fs::read_to_string(ledger).unwrap(), MARKER);
}

#[test]
fn doctor_install() {
    let h = tempdir().unwrap();
    for (latest, to, status) in [
        ("0.0.1", "0.0.1", "pass"),
        ("999.0.0", "0.0.1", "warn"),
        ("0.0.1", "999.0.0", "warn"),
    ] {
        let state = json!({"schema":1,"latest":format!("sai-cli/v{latest}"),"result":{"status":"failed","to":to,"error":"failure"}});
        fs::write(h.path().join("update.json"), state.to_string()).unwrap();
        let check = &doctor(h.path(), false, 0)["version"];
        assert_eq!(check["status"], status);
        assert_eq!(
            check["summary"].as_str().unwrap().contains("failed"),
            to == "999.0.0"
        );
    }
}

#[test]
fn doctor_settings() {
    let h = tempdir().unwrap();
    for key in [
        "SAI_ENDPOINT",
        "SAI_WS_ENDPOINT",
        "SAI_LCD_ENDPOINT",
        "SAI_UPDATE_AUTO",
        "SAI_LOG",
        "SAI_LOG_KEEP_DAYS",
    ] {
        let warn = key.starts_with("SAI_LOG");
        let out = json_exit(
            sai(h.path()).env("SAI_LOG", "1").env(key, MARKER).args([
                "--json",
                "doctor",
                "--offline",
                "--no-fix",
            ]),
            if warn { 0 } else { 2 },
        );
        assert!(!out.to_string().contains(MARKER));
        let report = if warn { &out } else { &out["error"]["details"] };
        let config = &report["checks"][0];
        assert_eq!(
            config["status"],
            if warn { "warn" } else { "fail" },
            "{key} {config}"
        );
        assert!(
            config["summary"].as_str().unwrap().contains(key),
            "{config}"
        );
    }
    assert!(!h.path().join("logs").exists());
}

#[test]
fn doctor_transport() {
    let h = tempdir().unwrap();
    let out = json_exit(
        sai(h.path())
            .env("SAI_ENDPOINT", "http://192.0.2.1")
            .env(
                "SAI_LCD_ENDPOINT",
                format!("http://192.0.2.1/private?key={MARKER}"),
            )
            .env(
                "SAI_WS_ENDPOINT",
                format!("ws://192.0.2.1/private?key={MARKER}"),
            )
            .args(["--json", "doctor", "--no-fix"]),
        1,
    );
    assert!(!out.to_string().contains(MARKER));
    let checks = out["error"]["details"]["checks"].as_array().unwrap();
    for id in ["keeper", "lcd", "websocket"] {
        let check = checks.iter().find(|c| c["id"] == id).unwrap();
        assert_eq!(check["status"], "fail");
        if id != "websocket" {
            assert!(check["summary"].as_str().unwrap().contains("HTTPS"));
        }
    }
}

#[test]
fn doctor_foreign_profile() {
    let h = tempdir().unwrap();
    let trader = h.path().join("trader");
    fs::create_dir(&trader).unwrap();
    let ledger = trader.join("intents.sqlite3");
    let db = rusqlite::Connection::open(&ledger).unwrap();
    db.execute_batch(
        "CREATE TABLE foreign_data (value TEXT); INSERT INTO foreign_data VALUES ('keep');",
    )
    .unwrap();
    drop(db);
    let before = fs::read(&ledger).unwrap();
    for path in [h.path(), &trader] {
        chmod(path, 0o755);
    }
    chmod(&ledger, 0o644);
    let result = sai(h.path())
        .args(["--json", "doctor", "--offline"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(mode(h.path()), 0o755);
    assert_eq!(mode(&trader), 0o755);
    assert_eq!(mode(&ledger), 0o644);
    assert_eq!(fs::read(&ledger).unwrap(), before);
}

#[test]
fn doctor_distinguishes_launchers() {
    let h = tempdir().unwrap();
    let paths = ["first", "second"].map(|name| {
        let dir = h.path().join(name);
        fs::create_dir(&dir).unwrap();
        let path = dir.join("sai");
        fs::write(&path, "").unwrap();
        chmod(&path, 0o755);
        dir
    });
    let out = json_exit(
        sai(h.path())
            .env("PATH", std::env::join_paths(paths).unwrap())
            .args(["--json", "doctor", "--offline", "--no-fix"]),
        0,
    );
    let install = &out["checks"][1];
    assert_eq!(install["id"], "install");
    assert_eq!(install["status"], "warn");
    assert_eq!(install["details"]["onPath"].as_array().unwrap().len(), 2);
}
