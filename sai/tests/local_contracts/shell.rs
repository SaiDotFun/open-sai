use super::*;
use std::{io::Write, os::unix::fs::symlink, process::Stdio};

#[test]
fn bundled_skill() {
    let h = tempdir().unwrap();
    let expected = include_bytes!("../../../skills/sai/SKILL.md");
    for args in [
        &["--skill"][..],
        &["--skill", "config", "get", "logs.enabled"],
        &["skill", "show"],
    ] {
        let result = sai(h.path())
            .env("SAI_LOG", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout.len(), expected.len());
        assert!(result.stdout == expected);
    }
    assert!(!h.path().join("logs").exists());
    assert_eq!(cli(h.path(), &["skill", "install"])["action"], "installed");
    let installed = h.path().join(".agents/skills/sai");
    assert!(fs::read(installed.join("SKILL.md")).unwrap() == expected);
    assert_eq!(
        fs::read(installed.join("cli.md")).unwrap(),
        include_bytes!("../../../skills/sai/cli.md")
    );
}

#[test]
fn skill_replacement() {
    let h = tempdir().unwrap();
    let dest = h.path().join("skill");
    fs::create_dir(&dest).unwrap();
    let install = ["skill", "install", "--dir", "skill"];
    assert_eq!(cli(h.path(), &install)["action"], "installed");
    assert_eq!(cli(h.path(), &install)["action"], "unchanged");
    fs::write(dest.join("notes"), MARKER).unwrap();
    json_exit(sai(h.path()).arg("--json").args(install), 1);
    json_exit(
        sai(h.path())
            .current_dir(&dest)
            .args(["--json", "skill", "install", "--dir", ".", "--force"]),
        1,
    );
    assert_eq!(fs::read_to_string(dest.join("notes")).unwrap(), MARKER);
    let replaced = json_exit(sai(h.path()).arg("--json").args(install).arg("--force"), 0);
    assert_eq!(replaced["action"], "replaced");
    assert!(!dest.join("notes").exists());
    let backup = fs::read_dir(h.path())
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".sai-previous-")
        })
        .unwrap();
    assert_eq!(
        fs::read_to_string(backup.path().join("skill/notes")).unwrap(),
        MARKER
    );
}

#[test]
fn skill_links() {
    let h = tempdir().unwrap();
    let other = h.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("notes"), MARKER).unwrap();
    let dest = h.path().join("skill");
    symlink(&other, &dest).unwrap();
    let install = ["--json", "skill", "install", "--dir", "skill"];
    json_exit(sai(h.path()).args(install), 1);
    json_exit(sai(h.path()).args(install).arg("--force"), 0);
    assert!(!dest.is_symlink());
    symlink(&other, dest.join("link")).unwrap();
    json_exit(sai(h.path()).args(install).arg("--force"), 1);
    assert!(dest.join("link").is_symlink());
    let foreign = ["--json", "skill", "install", "--dir", "other", "--force"];
    json_exit(sai(h.path()).args(foreign), 1);
    symlink(dest.join("SKILL.md"), other.join("SKILL.md")).unwrap();
    json_exit(sai(h.path()).args(foreign), 1);
    assert_eq!(fs::read_to_string(other.join("notes")).unwrap(), MARKER);
}

#[test]
fn repl_run() {
    let h = tempdir().unwrap();
    let mut child = sai(h.path())
        .env("SAI_LOG", "1")
        .env("SAI_ENDPOINT", ENDPOINT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"config set logs.enabled\nconfig get keeper.endpoint\nquit\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    assert!(String::from_utf8(result.stderr).unwrap().contains("VALUE"));
    assert!(String::from_utf8(result.stdout).unwrap().contains(ENDPOINT));
    let rows = logs::read(h.path());
    assert_eq!(rows.len(), 6, "{rows:?}");
    for (i, r) in rows.iter().enumerate() {
        assert_eq!(r["seq"], i + 1);
        assert_eq!(r["runId"], rows[0]["runId"]);
    }
    for (a, b) in [(0, 5), (1, 2), (3, 4)] {
        assert_eq!(rows[a]["commandId"], rows[b]["commandId"]);
    }
    assert_ne!(rows[1]["commandId"], rows[3]["commandId"]);
    assert_eq!(rows[2]["exitCode"], 2);
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_history() {
    use std::{
        fs::File,
        io::Read,
        os::fd::{AsRawFd, FromRawFd},
        os::unix::fs::PermissionsExt,
        ptr::null_mut,
        time::{Duration, Instant},
    };
    let h = tempdir().unwrap();
    let (mut master, mut slave) = (-1, -1);
    // openpty returns two fresh descriptors. Each file takes ownership once.
    let (mut terminal, slave) = unsafe {
        assert_eq!(
            libc::openpty(&mut master, &mut slave, null_mut(), null_mut(), null_mut()),
            0
        );
        (File::from_raw_fd(master), File::from_raw_fd(slave))
    };
    for fd in [&terminal, &slave] {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC).unwrap();
    }
    let mut child = sai(h.path())
        .env("TERM", "xterm-256color")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut pending = Vec::new();
    let mut wait = |needle: &str| {
        loop {
            if let Some(i) = pending
                .windows(needle.len())
                .position(|s| s == needle.as_bytes())
            {
                pending.drain(..i + needle.len());
                break;
            }
            let mut poll = libc::pollfd {
                fd: terminal.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as i32;
            // poll receives a single initialized descriptor.
            if ms == 0 || unsafe { libc::poll(&mut poll, 1, ms) } != 1 {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "missing {needle:?} in {:?}",
                    String::from_utf8_lossy(&pending)
                );
            }
            let mut buf = [0; 1024];
            let n = (&terminal).read(&mut buf).unwrap();
            pending.extend_from_slice(&buf[..n]);
        }
    };
    wait("❯");
    for (line, needle) in [
        ("auth import private-fixture-marker", "Unexpected arguments"),
        ("auth use private-fixture-marker", "Requested account"),
        ("auth import --help", "Usage:"),
        ("auth list", "accounts"),
        ("config get logs.keep_days", "14\r\n"),
        ("config get update.auto", "false"),
        ("config get logs.\x1b[A", "14\r\n"),
    ] {
        write!(&terminal, "{line}\r").unwrap();
        wait(needle);
        wait("❯");
    }
    terminal.write_all(b"\x04").unwrap();
    assert!(child.wait().unwrap().success());
    let file = h.path().join("trader/history");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let history = fs::read_to_string(file).unwrap();
    assert!(history.contains("+auth list\n") && history.contains("+config get logs.keep_days\n"));
    assert!(!history.contains(MARKER) && !history.contains("auth import"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn repl_interrupts_locked_writes() {
    use std::{fs::File, time::Duration};
    use tokio::io::{AsyncWriteExt, unix::AsyncFd};
    let h = tempdir().unwrap();
    use rustix::fs::inotify;
    let folder = h.path().join("skills");
    fs::create_dir(&folder).unwrap();
    let config = h.path().join(".config.lock");
    File::create(&config).unwrap();
    for (path, command, output) in [
        (
            &config,
            "config set logs.keep_days 7",
            h.path().join("config.toml"),
        ),
        (
            &folder,
            "skill install --dir skills/sai",
            folder.join("sai/SKILL.md"),
        ),
    ] {
        let lock = File::open(path).unwrap();
        lock.lock().unwrap();
        let notify =
            inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK).unwrap();
        inotify::add_watch(&notify, path, inotify::WatchFlags::OPEN).unwrap();

        // The owned inotify descriptor moves into AsyncFd and stays open until drop.
        let watch = unsafe { AsyncFd::register(notify) }.unwrap();
        let mut child = tokio::process::Command::from(sai(h.path()))
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input
            .write_all(format!("{command}\nquit\n").as_bytes())
            .await
            .unwrap();
        drop(input);
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            // The REPL opens the locked path only after installing its signal handler.
            let _ready = watch.readable().await.unwrap();
            let pid = child.id().unwrap() as i32;
            // The child is still ours until wait_with_output reaps it.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
            child.wait_with_output().await.unwrap()
        })
        .await
        .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(
            String::from_utf8(result.stderr)
                .unwrap()
                .contains("Interrupted")
        );
        assert!(!output.exists());
        drop(lock);
        cli(h.path(), &command.split_whitespace().collect::<Vec<_>>());
        assert!(output.exists());
    }
}
