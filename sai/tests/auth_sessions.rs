use sai_core::storage::{Session, Storage};
use serde_json::{Value, json};
use std::{fs, process::Command};
use tempfile::tempdir;

const A: &str = "0x1111111111111111111111111111111111111111";
const B: &str = "0x2222222222222222222222222222222222222222";
const ENDPOINT: &str = "https://keeper.invalid/private/path";
const EXPIRY: &str = "2099-01-01T00:00:00Z";
const TOKEN: &str = "synthetic-session-marker";

fn session(addr: &str, token: &str, expiry: &str) -> Session {
    Session::new(
        token.to_owned().into(),
        addr.into(),
        expiry.into(),
        ENDPOINT.into(),
    )
}
fn command(home: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sai"));
    cmd.current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PATH", home)
        .env("SAI_HOME", home)
        .env("SAI_ENDPOINT", ENDPOINT)
        .env("CI", "1");
    cmd
}

#[test]
fn concurrent_session_saves_and_renewal_keep_the_active_account() {
    let home = tempdir().unwrap();
    let store = Storage::new(home.path());
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for addr in [A, B] {
            let barrier = &barrier;
            let store = store.clone();
            scope.spawn(move || {
                barrier.wait();
                store.save_session(session(addr, TOKEN, EXPIRY)).unwrap();
            });
        }
    });
    assert_eq!(store.load_accounts().unwrap().iter().count(), 2);
    store.use_session(B).unwrap();
    let a = store.load_session(Some(A)).unwrap();
    for expiry in ["invalid", "2000-01-01T00:00:00Z"] {
        assert!(
            store
                .replace_session(&a, session(A, "expired", expiry))
                .is_err()
        );
        assert_eq!(store.load_session(Some(A)).unwrap().token(), TOKEN);
    }
    store
        .replace_session(&a, session(A, "renewed", EXPIRY))
        .unwrap();
    assert_eq!(store.load_session(None).unwrap().addr(), B);
    assert!(
        store
            .replace_session(&a, session(A, "late", EXPIRY))
            .is_err()
    );
    let renewed = store.load_session(Some(A)).unwrap();
    assert_eq!(renewed.token(), "renewed");
    store.delete_session(Some(A)).unwrap();
    assert!(
        store
            .replace_session(&renewed, session(A, "late", EXPIRY))
            .is_err()
    );
    assert!(store.load_session(Some(A)).is_err());
    assert_eq!(store.load_session(None).unwrap().addr(), B);
}

#[test]
fn invalid_session_envelopes_refuse_reads_and_allow_local_recovery() {
    let home = tempdir().unwrap();
    let store = Storage::new(home.path());
    store.save_session(session(A, TOKEN, EXPIRY)).unwrap();
    let path = home.path().join("trader/sessions.json");
    let mut envelope: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(envelope["version"], 3);
    assert!(!envelope.to_string().contains(TOKEN));
    envelope["nonce"] = json!("AAAAAAAAAAAAAAAA");
    for data in [envelope.to_string(), "{".into()] {
        fs::write(&path, &data).unwrap();
        assert!(store.load_accounts().is_err());
        assert!(store.use_session(A).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), data);
        store.save_session(session(B, TOKEN, EXPIRY)).unwrap();
        assert_eq!(store.load_session(None).unwrap().addr(), B);
        fs::write(&path, &data).unwrap();
        store.delete_session(None).unwrap();
        assert!(!path.exists());
    }
    let legacy = home.path().join("trader/session.json");
    for version in [1, 2] {
        fs::write(
            &legacy,
            json!({"version":version,"backend":"file"}).to_string(),
        )
        .unwrap();
        let out = command(home.path())
            .args(["--json", "auth", "status"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains("passphrase")
        );
    }
}

#[test]
fn auth_reports_omit_private_values_including_rejected_operands_and_logs() {
    let home = tempdir().unwrap();
    let store = Storage::new(home.path());
    let near = (chrono::Utc::now() + chrono::TimeDelta::minutes(30)).to_rfc3339();
    store.save_session(session(A, TOKEN, &near)).unwrap();
    store
        .save_session(session(B, "another-synthetic-token", EXPIRY))
        .unwrap();
    for (args, exit) in [
        (&["use", A][..], 0),
        (&["list"], 0),
        (&["status"], 0),
        (&["use", "unconnected-marker"], 1),
        (&["import", "rejected-marker"], 2),
        (&["login", "hidden-wallet", "--bad"], 2),
        (&["logout", B], 0),
    ] {
        let out = command(home.path())
            .args(["--json", "auth"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(exit), "{out:?}");
        let text = std::str::from_utf8(&out.stdout).unwrap();
        assert!(out.stderr.is_empty(), "{out:?}");
        for marker in [
            TOKEN,
            "another-synthetic-token",
            "private/path",
            "unconnected-marker",
            "rejected-marker",
            "hidden-wallet",
        ] {
            assert!(!text.contains(marker), "{text}");
        }
        if args[0] == "status" {
            assert!(text.contains("auth import"), "{text}");
        }
    }
    let mut logs = String::new();
    for file in fs::read_dir(home.path().join("logs")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|e| e == "jsonl") {
            logs.push_str(&fs::read_to_string(path).unwrap());
        }
    }
    assert!(logs.contains("command.start"));
    for marker in [
        TOKEN,
        "another-synthetic-token",
        "private/path",
        "unconnected-marker",
        "rejected-marker",
        "hidden-wallet",
    ] {
        assert!(!logs.contains(marker));
    }
}

#[cfg(unix)]
#[test]
fn session_lock_respects_child_umask_and_preserves_existing_mode() {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    for (mask, existing, expected) in [
        (0o022, false, 0o644),
        (0o077, false, 0o600),
        (0o002, false, 0o644),
        (0o077, true, 0o664),
    ] {
        for action in ["use", "logout"] {
            let home = tempdir().unwrap();
            let store = Storage::new(home.path());
            store.save_session(session(A, TOKEN, EXPIRY)).unwrap();
            let lock = home.path().join("trader/sessions.lock");
            if existing {
                fs::set_permissions(&lock, fs::Permissions::from_mode(0o664)).unwrap();
            } else {
                fs::remove_file(&lock).unwrap();
            }
            let mut cmd = command(home.path());
            // SAFETY: umask runs only in the forked child before exec.
            unsafe {
                cmd.pre_exec(move || {
                    libc::umask(mask);
                    Ok(())
                });
            }
            let out = cmd.args(["auth", action, A]).output().unwrap();
            assert!(out.status.success(), "{out:?}");
            assert_eq!(
                fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
                expected
            );
            assert!(fs::read(lock).unwrap().is_empty());
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn interrupted_import_restores_terminal_and_saves_nothing() {
    use rustix::{
        fs::fcntl_getfl,
        termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr},
    };
    use std::{
        fs::File,
        io::Write,
        os::{fd::FromRawFd, unix::process::ExitStatusExt},
        process::Stdio,
        time::Duration,
    };
    use tokio::{io::AsyncReadExt, time::timeout};
    for (signal, raw, json_output) in [
        (None, false, false),
        (None, true, true),
        (Some(libc::SIGINT), false, true),
        (Some(libc::SIGINT), true, false),
        (Some(libc::SIGTERM), false, false),
        (Some(libc::SIGTERM), true, false),
    ] {
        let home = tempdir().unwrap();
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: openpty initializes both descriptors, each owned by one File.
        let (mut master, slave) = unsafe {
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null()
                ),
                0
            );
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        };
        if raw {
            let mut term = tcgetattr(&slave).unwrap();
            term.make_raw();
            tcsetattr(&slave, OptionalActions::Now, &term).unwrap();
        }
        let original = tcgetattr(&slave).unwrap();
        let flags = fcntl_getfl(&slave).unwrap();
        let mut cmd = tokio::process::Command::from(command(home.path()));
        // SAFETY: establish a controlling terminal on the child's duplicated stdin.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        if json_output {
            cmd.arg("--json");
        }
        let mut child = cmd
            .args(["auth", "import"])
            .kill_on_drop(true)
            .stdin(slave.try_clone().unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let prompt = b"Paste the Sai session token (Enter reads the clipboard): ";
        let mut seen = vec![0; prompt.len()];
        timeout(
            Duration::from_secs(2),
            child.stderr.as_mut().unwrap().read_exact(&mut seen),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(seen, prompt);
        assert!(
            !tcgetattr(&slave)
                .unwrap()
                .local_modes
                .contains(LocalModes::ECHO)
        );
        if let Some(signal) = signal {
            // SAFETY: the child is alive at the prompt.
            assert_eq!(unsafe { libc::kill(child.id().unwrap() as i32, signal) }, 0);
        } else {
            master.write_all(&[3]).unwrap();
        }
        let out = timeout(Duration::from_secs(2), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        let restored = tcgetattr(&slave).unwrap();
        assert_eq!(restored.local_modes, original.local_modes);
        assert_eq!(restored.input_modes, original.input_modes);
        assert_eq!(fcntl_getfl(&slave).unwrap(), flags);
        if signal == Some(libc::SIGTERM) {
            assert_eq!(out.status.signal(), signal);
        } else {
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            if json_output {
                assert_eq!(
                    serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
                    "INVALID_REQUEST"
                );
            } else {
                assert!(out.stderr.ends_with(b"Aborted!\n"));
            }
        }
        assert!(!Storage::new(home.path()).session_exists());
    }
}

#[test]
fn session_expiry_and_endpoint_mismatch_refuse_trading_without_echoing_token() {
    let home = tempdir().unwrap();
    let store = Storage::new(home.path());
    for (expiry, endpoint, exit) in [
        (EXPIRY, "https://other.invalid", 1),
        ("2001-01-01T00:00:00Z", ENDPOINT, 6),
    ] {
        store.save_session(session(A, TOKEN, expiry)).unwrap();
        let out = command(home.path())
            .env("SAI_ENDPOINT", endpoint)
            .args(["--json", "auth", "status"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(exit), "{out:?}");
        assert!(!String::from_utf8(out.stdout).unwrap().contains(TOKEN));
    }
    let invalid = session("legacy-subject", TOKEN, EXPIRY);
    let (command, guidance) = store.renewal_fields(&invalid);
    assert!(command.is_none());
    assert!(guidance.unwrap().contains("Sign in again"));
    let route = format!("https://{TOKEN}.invalid/private");
    let stored = Session::new(TOKEN.to_owned().into(), A.into(), EXPIRY.into(), route);
    store.save_session(stored).unwrap();
    let fields = store.renewal_fields(&store.load_session(None).unwrap());
    assert!(!format!("{fields:?}").contains(TOKEN));
}

#[test]
#[cfg(unix)]
fn auth_import_ignores_piped_input_when_clipboard_is_unavailable() {
    use std::io::Write;
    use std::process::Stdio;
    let home = tempdir().unwrap();
    let mut child = command(home.path())
        .args(["--json", "auth", "import"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(TOKEN.as_bytes());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("terminal") && !text.contains(TOKEN));
    assert!(!Storage::new(home.path()).session_exists());
}

#[tokio::test]
async fn cancelling_a_locked_session_save_cannot_replace_the_active_account() {
    let home = tempdir().unwrap();
    let store = Storage::new(home.path());
    store.save_session(session(A, TOKEN, EXPIRY)).unwrap();
    let lock = fs::File::open(home.path().join("trader/sessions.lock")).unwrap();
    lock.lock().unwrap();
    {
        let save = store.save_session_async(session(B, "second", EXPIRY));
        tokio::pin!(save);
        tokio::select! {
        biased;
        _=&mut save=>panic!("session write bypassed lock"),
        _=std::future::ready(())=>{}
        }
    }
    drop(lock);
    assert_eq!(store.load_session(None).unwrap().addr(), A);
    assert!(store.load_session(Some(B)).is_err());
}

#[test]
fn legacy_session_migrates_on_first_change_and_retains_both_accounts() {
    use aes_gcm::{
        Aes256Gcm, KeyInit, Nonce,
        aead::{Aead, Payload},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    let home = tempdir().unwrap();
    let store = Storage::new(home.path());
    let trader = home.path().join("trader");
    fs::create_dir_all(&trader).unwrap();
    let path = trader.join("session.json");
    let key = Sha256::digest(b"sai-cli keyring-backend test; not a secret");
    let nonce = [42; 12];
    let data = json!({"token":TOKEN,"evmAddress":A,"endpoint":ENDPOINT,"expiresAt":EXPIRY});
    let bytes = Aes256Gcm::new_from_slice(&key)
        .unwrap()
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: data.to_string().as_bytes(),
                aad: b"sai-session-v2-test",
            },
        )
        .unwrap();
    fs::write(&path,json!({"version":2,"backend":"test","nonce":STANDARD.encode(nonce),"ciphertext":STANDARD.encode(bytes)}).to_string()).unwrap();
    assert_eq!(store.load_session(None).unwrap().addr(), A);
    assert!(path.exists());
    store.save_session(session(B, "second", EXPIRY)).unwrap();
    assert!(!path.exists());
    assert_eq!(store.load_session(None).unwrap().addr(), B);
    assert_eq!(store.load_session(Some(A)).unwrap().token(), TOKEN);
}

#[cfg(target_os = "linux")]
#[test]
fn invalid_clipboard_is_never_echoed_or_saved() {
    let home = tempdir().unwrap();
    // pwd supplies a recognizable invalid string without reading the host clipboard.
    std::os::unix::fs::symlink("/bin/pwd", home.path().join("pbpaste")).unwrap();
    let dir = home.path().join(TOKEN);
    fs::create_dir(&dir).unwrap();
    let out = command(home.path())
        .current_dir(dir)
        .args(["--json", "auth", "import"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains(TOKEN));
    assert!(!String::from_utf8_lossy(&out.stderr).contains(TOKEN));
    assert!(!Storage::new(home.path()).session_exists());
}
