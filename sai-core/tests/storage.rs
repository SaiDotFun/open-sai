use std::{
    fs,
    io::{self, Read, Write},
    process::{self, Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use rusqlite::Connection;
use sai_core::storage::{
    IntentStatus, RemovedSession, Session, StatusUpdateOptions, Storage, StorageError, StorageEvent,
};
use tempfile::tempdir;
use zeroize::Zeroizing;

const ENDPOINT: &str = "http://127.0.0.1:9345/query";
const ADDR: &str = "0xABCD";
const KIND: &str = "CLOSE_POSITION";

#[cfg(windows)]
fn assert_file_acl(path: &std::path::Path, condition: &str) {
    let script = format!(
        "$ErrorActionPreference = 'Stop';          $acl = [IO.File]::GetAccessControl($env:SAI_TEST_FILE);          $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User;          $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]));          if (!({condition})) {{ exit 1 }}"
    );
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .env("SAI_TEST_FILE", path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "unexpected file permissions for {}: {output:?}",
        path.display()
    );
}

#[cfg(windows)]
fn expect_owner_only(path: &std::path::Path) {
    assert_file_acl(
        path,
        "$acl.AreAccessRulesProtected -and $rules.Count -eq 1 -and          $rules[0].IdentityReference -eq $sid -and !$rules[0].IsInherited -and          $acl.GetOwner([Security.Principal.SecurityIdentifier]) -eq $sid",
    );
}

#[cfg(windows)]
fn grant_read(path: &std::path::Path, grant: &str) {
    let output = Command::new("icacls.exe")
        .arg(path)
        .args(["/grant", grant])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn sessions_are_private_and_reads_do_not_create_files() {
    let home = tempdir().unwrap();
    let storage = Storage::new(home.path());
    let trader = home.path().join("trader");
    assert_eq!(storage.load_accounts().unwrap().iter().count(), 0);
    assert!(!trader.exists());

    #[cfg(windows)]
    {
        fs::create_dir(&trader).unwrap();
        grant_read(&trader, "*S-1-1-0:(OI)(CI)(RX)");
    }

    let fixture = "synthetic-session-token";
    let saved = AtomicBool::new(false);
    let sink = |event: StorageEvent<'_>| {
        if let StorageEvent::SessionSaved {
            connected_accounts, ..
        } = event
        {
            assert_eq!(connected_accounts, 1);
            assert!(trader.join("sessions.json").is_file());
            saved.store(true, Ordering::Relaxed);
        }
    };
    storage
        .with_event_sink(&sink)
        .save_session(Session::new(
            Zeroizing::new(fixture.into()),
            ADDR.into(),
            "2099-01-01T00:00:00+00:00".into(),
            ENDPOINT.into(),
        ))
        .unwrap();
    assert!(saved.load(Ordering::Relaxed));

    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&trader).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let path = trader.join("sessions.json");
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!fs::read_to_string(&path).unwrap().contains(fixture));
    #[cfg(windows)]
    {
        expect_owner_only(&path);
        // Prove the parent grants broader access to an ordinary new file.
        let inherited = trader.join("inherited.txt");
        fs::write(&inherited, "ordinary file").unwrap();
        assert_file_acl(
            &inherited,
            "($rules | Where-Object { $_.IsInherited -and $_.IdentityReference.Value -eq 'S-1-1-0' })",
        );
        grant_read(&path, "*S-1-1-0:(RX)");
        let storage = Storage::new(home.path());
        let accounts = storage.load_accounts().unwrap();
        expect_owner_only(&path);
        let session = accounts.iter().next().unwrap().0;
        storage
            .save_session(Session::new(
                Zeroizing::new(fixture.into()),
                session.addr().into(),
                session.expires_at().into(),
                ENDPOINT.into(),
            ))
            .unwrap();
        expect_owner_only(&path);
    }
    assert_eq!(fs::metadata(trader.join("sessions.lock")).unwrap().len(), 0);
    let storage = Storage::new(home.path());
    let loaded = storage
        .load_active_session(ENDPOINT, Some("0xabcd"))
        .unwrap();
    assert_eq!(loaded.addr(), ADDR);
    assert!(loaded.token() == fixture);
    assert!(
        storage
            .load_active_session("http://other.invalid", None)
            .is_err()
    );

    fs::write(trader.join("sessions.json"), b"damaged").unwrap();
    assert!(storage.delete_session(Some(ADDR)).is_err());
    assert!(matches!(
        storage.delete_session(None).unwrap(),
        Some(RemovedSession::Unreadable)
    ));
    assert!(!storage.session_exists());
}

#[test]
fn migrates_v0_rows_and_rejects_future_schemas() {
    let home = tempdir().unwrap();
    let trader = home.path().join("trader");
    fs::create_dir(&trader).unwrap();
    let path = trader.join("intents.sqlite3");
    let old = Connection::open(&path).unwrap();
    old.execute_batch(
        "CREATE TABLE intents (id TEXT PRIMARY KEY, endpoint TEXT NOT NULL, account TEXT NOT NULL,
         kind TEXT NOT NULL, status TEXT NOT NULL, entity TEXT NOT NULL DEFAULT '');
         INSERT INTO intents VALUES ('20200101T000000123Z_OLD', 'http://127.0.0.1:9345/query',
         '0xabcd', 'CLOSE_POSITION', 'unknown', '7');",
    )
    .unwrap();
    drop(old);

    let storage = Storage::new(home.path());
    let db = storage.open_ledger().unwrap();
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 1);
    let timestamp: Option<f64> = db
        .query_row("SELECT created_at FROM intents", [], |row| row.get(0))
        .unwrap();
    assert_eq!(timestamp, None);
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        storage
            .mark_absent(
                "20200101T000000123Z_OLD",
                ENDPOINT,
                ADDR,
                10.0,
                Some(1_577_836_810.0)
            )
            .unwrap()
            .as_deref(),
        Some("unknown")
    );
    assert_eq!(
        storage
            .mark_absent(
                "20200101T000000123Z_OLD",
                ENDPOINT,
                ADDR,
                10.0,
                Some(1_577_836_811.0)
            )
            .unwrap()
            .as_deref(),
        Some("absent")
    );

    db.pragma_update(None, "user_version", 2).unwrap();
    assert!(matches!(
        storage.open_ledger(),
        Err(StorageError::NewerLedger)
    ));
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);
}

#[test]
fn accepted_intents_block_only_the_same_nonempty_entity() {
    let home = tempdir().unwrap();
    let storage = Storage::new(home.path());
    storage.pending("first", ENDPOINT, ADDR, KIND, "7").unwrap();
    assert!(
        matches!(storage.pending("blocked", ENDPOINT, ADDR, KIND, "8"), Err(StorageError::UncertainIntent(key)) if key == "first")
    );
    storage
        .set_status("first", ENDPOINT, ADDR, IntentStatus::Accepted)
        .unwrap();
    assert!(
        matches!(storage.pending("blocked", ENDPOINT, ADDR, KIND, "7"), Err(StorageError::UncertainIntent(key)) if key == "first")
    );
    storage
        .pending("second", ENDPOINT, "0xabcd", KIND, "8")
        .unwrap();
    storage
        .pending("other-account", ENDPOINT, "0xabcf", KIND, "7")
        .unwrap();
    storage
        .pending("other-endpoint", "http://other.invalid", ADDR, KIND, "7")
        .unwrap();
    storage
        .set_status("second", ENDPOINT, ADDR, IntentStatus::Terminal)
        .unwrap();
    let rows = storage.list_pending(ENDPOINT, ADDR).unwrap();
    let actual: Vec<_> = rows
        .iter()
        .map(|row| (row.key.as_str(), row.status.as_str()))
        .collect();
    assert_eq!(actual, [("second", "terminal"), ("first", "accepted")]);
}

#[test]
fn doctor_can_bound_the_migration_busy_timeout() {
    let home = tempdir().unwrap();
    let storage = Storage::new(home.path());
    let db = storage.open_ledger().unwrap();
    db.pragma_update(None, "user_version", 0).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();

    let start = Instant::now();
    assert!(matches!(
        storage.with_busy_timeout(Duration::from_millis(20)).list_pending(ENDPOINT, ADDR),
        Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
            if error.code == rusqlite::ErrorCode::DatabaseBusy
    ));
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn reservation_subprocess() {
    let Ok(key) = std::env::var("SAI_TEST_RESERVE_KEY") else {
        return;
    };
    let home = std::env::var_os("SAI_HOME").unwrap();
    let endpoint = std::env::var("SAI_TEST_RESERVE_ENDPOINT").unwrap_or_else(|_| ENDPOINT.into());
    let account = std::env::var("SAI_TEST_RESERVE_ACCOUNT").unwrap_or_else(|_| ADDR.into());
    let mut input = io::stdin().lock();
    input.read_exact(&mut [0]).unwrap();
    match Storage::new(home).pending(&key, &endpoint, &account, KIND, "7") {
        Ok(()) => {
            io::stderr().write_all(b"reserved\n").unwrap();
            if std::env::var_os("SAI_TEST_RESERVE_WAIT").is_some() {
                let _ = input.read_exact(&mut [0]);
            }
        }
        Err(StorageError::UncertainIntent(key)) => {
            writeln!(io::stderr(), "blocked by {key}").unwrap();
            process::exit(4);
        }
        Err(error) => panic!("Reserve failed: {error}"),
    }
}

fn child(home: &std::path::Path, key: &str, wait: bool) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "reservation_subprocess", "--nocapture"])
        .env("SAI_HOME", home)
        .env("SAI_TEST_RESERVE_KEY", key)
        .env_remove("SAI_TEST_RESERVE_ENDPOINT")
        .env_remove("SAI_TEST_RESERVE_ACCOUNT")
        .env_remove("SAI_TEST_RESERVE_WAIT")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if wait {
        command.env("SAI_TEST_RESERVE_WAIT", "1");
    }
    command.spawn().unwrap()
}

#[test]
fn two_processes_can_only_reserve_one_intent() {
    let home = tempdir().unwrap();
    let mut left = child(home.path(), "left", false);
    let mut right = child(home.path(), "right", false);
    for child in [&mut left, &mut right] {
        child.stdin.take().unwrap().write_all(b"1").unwrap();
    }
    let mut codes = [left.wait().unwrap().code(), right.wait().unwrap().code()];
    codes.sort();
    assert_eq!(codes, [Some(0), Some(4)]);
    assert_eq!(
        Storage::new(home.path())
            .list_pending(ENDPOINT, ADDR)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn killing_the_writer_after_reservation_leaves_the_trade_guard_in_place() {
    let home = tempdir().unwrap();
    let mut first = child(home.path(), "first", true);
    first.stdin.as_mut().unwrap().write_all(b"1").unwrap();
    let mut ready = [0; 9];
    first
        .stderr
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(&ready, b"reserved\n");
    first.kill().unwrap();
    first.wait().unwrap();

    let storage = Storage::new(home.path());
    assert!(
        matches!(storage.pending("second", ENDPOINT, ADDR, KIND, "8"), Err(StorageError::UncertainIntent(key)) if key == "first")
    );
}

#[test]
fn storage_events_carry_only_keeper_origins() {
    use std::sync::Mutex;

    let home = tempdir().unwrap();
    let endpoint =
        "HTTPS://fixture-user:fixture-password@KEEPER.invalid:0443/private?key=fixture#secret";
    let seen = Mutex::new(Vec::new());
    let sink = |event: StorageEvent<'_>| {
        let found = match event {
            StorageEvent::SessionSaved { endpoint, .. } => endpoint.unwrap(),
            StorageEvent::IntentReserved { endpoint, .. }
            | StorageEvent::IntentStatus { endpoint, .. } => endpoint,
            _ => panic!("unexpected storage event"),
        };
        assert!(found == "https://keeper.invalid:443");
        seen.lock().unwrap().push(());
    };
    let storage = Storage::new(home.path()).with_event_sink(&sink);
    storage
        .save_session(Session::new(
            Zeroizing::new("synthetic-session".into()),
            ADDR.into(),
            "2099-01-01T00:00:00Z".into(),
            endpoint.into(),
        ))
        .unwrap();
    let stored = storage.load_active_session(endpoint, None).unwrap();
    assert!(stored.endpoint() == Some(endpoint));
    storage
        .pending("set-status", endpoint, ADDR, KIND, "7")
        .unwrap();
    storage
        .set_status("set-status", endpoint, ADDR, IntentStatus::Terminal)
        .unwrap();
    storage
        .pending("mark-absent", endpoint, ADDR, KIND, "7")
        .unwrap();
    assert_eq!(
        storage
            .mark_absent("mark-absent", endpoint, ADDR, 0.0, Some(f64::MAX))
            .unwrap()
            .as_deref(),
        Some("absent")
    );
    assert_eq!(seen.lock().unwrap().len(), 5);
    assert_eq!(storage.list_pending(endpoint, ADDR).unwrap().len(), 2);
    assert!(
        storage
            .list_pending("https://keeper.invalid:443", ADDR)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn pending_status_keeps_a_block_until_a_terminal_outcome() {
    let home = tempdir().unwrap();
    let storage = Storage::new(home.path());
    assert_eq!(
        storage
            .set_status("missing", ENDPOINT, ADDR, IntentStatus::Terminal)
            .unwrap(),
        None
    );
    assert!(!home.path().join("trader").exists());
    storage
        .pending("next-oracle", ENDPOINT, ADDR, KIND, "7")
        .unwrap();

    let transition = |status| {
        storage
            .set_status("next-oracle", ENDPOINT, ADDR, status)
            .unwrap()
            .unwrap()
    };
    assert_eq!(transition(IntentStatus::Accepted), "accepted");
    assert_eq!(transition(IntentStatus::Pending), "pending");
    let db = storage.open_ledger().unwrap();
    let stored: (String, String) = db
        .query_row(
            "SELECT status, keeper_status FROM intents WHERE id = 'next-oracle'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored, ("unknown".into(), "pending".into()));

    assert!(matches!(
        storage.pending("blocked", ENDPOINT, ADDR, KIND, "8"),
        Err(StorageError::UncertainIntent(id)) if id == "next-oracle"
    ));
    assert_eq!(transition(IntentStatus::Accepted), "pending");
    assert_eq!(transition(IntentStatus::Rejected), "pending");
    assert_eq!(
        storage
            .mark_absent("next-oracle", ENDPOINT, ADDR, 0.0, Some(f64::MAX))
            .unwrap()
            .as_deref(),
        Some("pending")
    );
    assert_eq!(transition(IntentStatus::Terminal), "terminal");
    assert_eq!(transition(IntentStatus::Pending), "terminal");
    storage
        .pending("allowed", ENDPOINT, ADDR, KIND, "8")
        .unwrap();
}

#[test]
fn migrates_old_v1_and_distinguishes_legacy_from_verified_terminal() {
    let home = tempdir().unwrap();
    let trader = home.path().join("trader");
    fs::create_dir(&trader).unwrap();
    let old = Connection::open(trader.join("intents.sqlite3")).unwrap();
    old.execute_batch(
        "CREATE TABLE intents (id TEXT PRIMARY KEY, endpoint TEXT NOT NULL, account TEXT NOT NULL,
         kind TEXT NOT NULL, status TEXT NOT NULL, entity TEXT NOT NULL DEFAULT '', created_at REAL);
         PRAGMA user_version = 1;",
    ).unwrap();
    old.execute(
        "INSERT INTO intents (id, endpoint, account, kind, status) VALUES
         ('legacy', ?1, '0xabcd', 'CLOSE_POSITION', 'terminal'),
         ('verified', ?1, '0xabcd', 'CLOSE_POSITION', 'terminal'),
         ('delayed', ?1, '0xabcd', 'CLOSE_POSITION', 'absent')",
        [ENDPOINT],
    )
    .unwrap();
    drop(old);

    let storage = Storage::new(home.path());
    let db = storage.open_ledger().unwrap();
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 1);
    let set = |key, status, options| {
        storage
            .set_status_with(key, ENDPOINT, ADDR, status, options)
            .unwrap()
            .unwrap()
    };
    let ordinary = StatusUpdateOptions::default();
    let repair = StatusUpdateOptions {
        repair_legacy_terminal: true,
        ..ordinary
    };
    let only_if_absent = StatusUpdateOptions {
        only_if_absent: true,
        ..ordinary
    };
    assert_eq!(set("legacy", IntentStatus::Pending, ordinary), "terminal");
    assert_eq!(set("legacy", IntentStatus::Pending, repair), "pending");
    assert_eq!(
        set("verified", IntentStatus::Terminal, ordinary),
        "terminal"
    );
    assert_eq!(set("verified", IntentStatus::Pending, repair), "terminal");
    assert_eq!(
        set("legacy", IntentStatus::Terminal, only_if_absent),
        "pending"
    );
    assert_eq!(
        set("delayed", IntentStatus::Accepted, only_if_absent),
        "pending"
    );

    let marker: String = db
        .query_row(
            "SELECT keeper_status FROM intents WHERE id = 'verified'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(marker, "terminal");
}
#[test]
fn accepted_open_blocks_until_terminal_unless_explicitly_overridden() {
    let home = tempdir().unwrap();
    let storage = Storage::new(home.path());
    let opening = "OPEN_TRADE";
    storage
        .pending("open", ENDPOINT, ADDR, opening, "")
        .unwrap();
    storage
        .set_status("open", ENDPOINT, ADDR, IntentStatus::Accepted)
        .unwrap();

    assert!(matches!(
        storage.pending("blocked", ENDPOINT, ADDR, opening, ""),
        Err(StorageError::RecentOpenPending { key, .. }) if key == "open"
    ));
    storage
        .reserve("override", ENDPOINT, ADDR, opening, "", true)
        .unwrap();
    storage
        .reserve("third", ENDPOINT, ADDR, opening, "", true)
        .unwrap();
    storage
        .set_status("override", ENDPOINT, ADDR, IntentStatus::Pending)
        .unwrap();
    assert!(matches!(
        storage.reserve("blocked", ENDPOINT, ADDR, opening, "", true),
        Err(StorageError::RecentOpenPending { key, .. }) if key == "override"
    ));
    for key in ["open", "override", "third"] {
        storage
            .set_status(key, ENDPOINT, ADDR, IntentStatus::Terminal)
            .unwrap();
    }
    storage
        .pending("next", ENDPOINT, ADDR, opening, "")
        .unwrap();
}
