//! Exercise the built CLI against a private release feed and installation.
#![cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Duration,
};
use tempfile::TempDir;

#[path = "update/assets.rs"]
mod assets;
#[path = "update/download.rs"]
mod download;
#[path = "update/recovery.rs"]
mod recovery;
#[path = "update/server.rs"]
mod server;
#[cfg(target_os = "linux")]
#[path = "update/uv.rs"]
mod uv;
use server::{Reply, Server, key, name};

const BIN: &str = env!("CARGO_BIN_EXE_sai");
const OLD: &str = env!("CARGO_PKG_VERSION");
const NEW: &str = "9999.0.0";
const FAIL_INSTALLED: &str =
    r#"case "$0" in */.sai-native/[0-9]*) [ "$1" != mcp ] || exit 9;; esac"#;

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn program(version: &str, hook: &str) -> Vec<u8> {
    format!(r#"#!/bin/sh
{hook}
case "$*" in
--version) echo 'sai {version}';;
'config get update.auto') echo true;;
'mcp serve')
    read -r request || exit 1
    case "$request" in *initialize*) ;; *) exit 1;; esac
    echo '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-11-25","capabilities":{{}},"serverInfo":{{"name":"sai","version":"{version}"}}}}}}'
    cat >/dev/null;;
*) exit 2;;
esac
"#).into_bytes()
}

fn archive(data: &[u8], fault: &str) -> Vec<u8> {
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::none()));
    let mut h = tar::Header::new_gnu();
    h.set_path("sai").unwrap();
    h.set_mode(0o755);
    h.set_size(data.len() as u64);
    match fault {
        "symlink" => {
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_link_name("other").unwrap();
        }
        "traversal" => h.as_mut_bytes()[..6].copy_from_slice(b"../sai"),
        _ => (),
    }
    h.set_cksum();
    tar.append(&h, data).unwrap();
    if fault == "duplicate" {
        tar.append(&h, data).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn report(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    if output.stdout.is_empty() {
        assert!(output.stderr.is_empty(), "{output:?}");
        Value::Null
    } else {
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"))
    }
}

fn run(cmd: &mut Command, code: i32) -> Value {
    report(cmd.output().unwrap(), code)
}

fn read(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn put(path: impl AsRef<Path>, value: Value) {
    fs::write(path, value.to_string()).unwrap();
}

fn private(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn link_binary(from: impl AsRef<Path>, to: &Path) {
    if fs::hard_link(&from, to).is_err() {
        fs::copy(from, to).unwrap();
    }
}

struct Install {
    _tmp: TempDir,
    home: PathBuf,
    profile: PathBuf,
    bin: PathBuf,
    public: PathBuf,
    root: PathBuf,
    server: Server,
}
impl Install {
    fn empty() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let profile = home.join("profile");
        let bin = home.join("bin");
        private(&profile);
        private(&bin);
        let public = bin.join("sai");
        let root = bin.join(".sai-native");
        let server = Server::start();
        server.release(NEW, "");
        Self {
            _tmp: tmp,
            home,
            profile,
            bin,
            public,
            root,
            server,
        }
    }

    fn managed() -> Self {
        let i = Self::empty();
        let dir = format!("{OLD}-{}", "b".repeat(64));
        private(&i.root);
        private(&i.root.join(&dir));
        link_binary(BIN, &i.root.join(&dir).join("sai"));
        symlink(format!("{dir}/sai"), i.root.join("current")).unwrap();
        symlink(".sai-native/current", &i.public).unwrap();
        i
    }

    fn download() -> Self {
        let i = Self::empty();
        // Debug symbols alone can push the release past the 64 MiB limit.
        assert!(
            Command::new("strip")
                .arg("-o")
                .arg(&i.public)
                .arg(BIN)
                .status()
                .unwrap()
                .success()
        );
        i.server
            .asset(OLD, &name(OLD), archive(&program(OLD, ""), ""));
        i
    }

    fn command(&self, exe: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(exe.as_ref());
        cmd.current_dir(&self.home)
            .env_clear()
            .env("HOME", &self.home)
            .env("SAI_HOME", &self.profile)
            .env("SAI_LOG", "false")
            .env("CI", "1")
            .env("PUBLIC", &self.public)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn update(&self) -> Command {
        let mut cmd = self.command(&self.public);
        let url = self.server.base();
        cmd.args(["--json", "update", "--api-base", &url, "--web-base", &url]);
        cmd
    }

    fn state(&self) -> Value {
        read(self.profile.join("update.json"))
    }

    fn version(&self, v: &str) {
        let out = self
            .command(&self.public)
            .arg("--version")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            format!("sai {v}")
        );
    }

    fn assert_kept(&self, data: &[u8]) {
        let kept = fs::read_dir(&self.root)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with(OLD))
            .unwrap();
        assert_eq!(fs::read(kept.path().join("sai")).unwrap(), data);
    }

    fn disable(&self) {
        fs::write(self.profile.join("config.toml"), "[update]\nauto = false\n").unwrap();
    }

    fn background(&self) {
        assert_eq!(run(self.update().arg("--background"), 0), Value::Null);
    }
}

#[test]
fn public_launcher() {
    let i = Install::managed();
    let inode = i.public.symlink_metadata().unwrap().ino();
    let old = i.public.canonicalize().unwrap();
    let ledger = i.profile.join("ledger");
    fs::write(&ledger, b"original").unwrap();
    assert_eq!(
        run(i.update().arg("--check"), 0)["install"]["kind"],
        "standalone"
    );
    assert_eq!(i.server.reads().len(), 2);
    assert_eq!(i.public.canonicalize().unwrap(), old);
    assert_eq!(run(&mut i.update(), 0)["status"], "updated");
    assert_eq!(i.public.symlink_metadata().unwrap().ino(), inode);
    assert_eq!(i.public.metadata().unwrap().mode() & 0o777, 0o700);
    assert!(old.exists());
    assert_eq!(fs::read(ledger).unwrap(), b"original");
    i.version(NEW);
}

#[test]
fn profile_lock() {
    let i = Install::managed();
    let (entered, resume) = i.server.pause(key(NEW, &name(NEW)));
    let first = i.update().spawn().unwrap();
    entered.recv_timeout(Duration::from_secs(4)).unwrap();
    let other = i.home.join("other");
    run(i.update().env("SAI_HOME", &other).arg("--background"), 0);
    assert!(!other.exists());
    let second = i.update().env("SAI_HOME", &other).spawn().unwrap();
    resume.send(()).unwrap();
    assert_eq!(
        report(first.wait_with_output().unwrap(), 0)["status"],
        "updated"
    );
    assert_eq!(
        report(second.wait_with_output().unwrap(), 0)["status"],
        "current"
    );
    assert_eq!(
        i.server
            .reads()
            .iter()
            .filter(|p| p.ends_with(".tar.gz"))
            .count(),
        1
    );
}

#[test]
fn opt_out() {
    for i in [Install::managed(), Install::download()] {
        run(
            i.update()
                .arg("--background")
                .env("SAI_UPDATE_AUTO", "false"),
            0,
        );
        assert_eq!(i.state()["result"]["status"], "available");
        assert_eq!(i.server.reads().len(), 2);
        i.disable();
        i.background();
        assert_eq!(i.server.reads().len(), 4);
        i.version(OLD);
        assert_eq!(run(&mut i.update(), 0)["status"], "updated");
    }
}

#[test]
fn opt_out_during_download() {
    let i = Install::managed();
    let (entered, resume) = i.server.pause(key(NEW, &name(NEW)));
    let child = i.update().arg("--background").spawn().unwrap();
    entered.recv_timeout(Duration::from_secs(4)).unwrap();
    i.disable();
    resume.send(()).unwrap();
    report(child.wait_with_output().unwrap(), 0);
    assert_eq!(i.state()["result"]["status"], "available");
    i.version(OLD);
}

#[test]
fn smoke_failure() {
    let i = Install::managed();
    for (hook, rollback) in [
        (r#"[ "$1" != mcp ] || exit 9"#, false),
        (FAIL_INSTALLED, true),
    ] {
        i.server.release(NEW, hook);
        assert!(
            run(&mut i.update(), 1)
                .to_string()
                .contains("did not initialize")
        );
        assert_eq!(i.state()["result"]["rolledBack"], rollback);
        assert!(!i.root.join("pending.json").exists());
        i.version(OLD);
    }
}

#[test]
fn competing_launcher() {
    let i = Install::managed();
    let competitor = i.bin.join("competitor");
    fs::write(&competitor, "#!/bin/sh\ntouch \"$HOME/invoked\"").unwrap();
    fs::set_permissions(&competitor, fs::Permissions::from_mode(0o700)).unwrap();
    i.server.release(NEW,r#"case "$0" in */.sai-native/[0-9]*) [ "$1" != --version ] || mv "$HOME/bin/competitor" "$PUBLIC";; esac"#);
    run(&mut i.update(), 1);
    assert!(!competitor.exists());
    assert!(!i.home.join("invoked").exists());
    assert!(i.root.join("pending.json").exists());
}

#[test]
fn interactive_notice() {
    use std::{
        io::Read,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::{net::UnixStream, process::CommandExt},
        },
    };
    let i = Install::managed();
    put(
        i.profile.join("update.json"),
        json!({"schema":1,"result":{"status":"available","to":NEW}}),
    );
    let lock = File::create(i.bin.join(".sai-update.lock")).unwrap();
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    lock.lock().unwrap();
    // Run the foreground command from the retained binary. The public launcher
    // reports each detached worker's arguments and exit status on fd 3.
    let binary = i.public.canonicalize().unwrap();
    let selected = format!("{OLD}-{}/sai", "c".repeat(64));
    let wrapper = i.root.join(&selected);
    private(wrapper.parent().unwrap());
    fs::write(
        &wrapper,
        r#"#!/bin/sh
echo "$@" >&3
"$BINARY" "$@" --api-base "$BASE" --web-base "$BASE" >&3 2>&1
echo "exit $?" >&3
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let selector = i.root.join("current");
    fs::remove_file(&selector).unwrap();
    symlink(selected, selector).unwrap();
    let interactive = |flags: &[&str], expected: &str| {
        let (mut master, mut slave) = (-1, -1);
        // openpty returns two owned descriptors on success. Nonblocking reads also
        // handle a quiet command while another child still has the slave open.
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
            assert_eq!(libc::fcntl(master, libc::F_SETFL, libc::O_NONBLOCK), 0);
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        };
        let (mut reader, writer) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let fd = writer.as_raw_fd();
        let mut cmd = i.command(&binary);
        cmd.env_remove("CI")
            .env("BINARY", &binary)
            .env("BASE", i.server.base())
            .args(flags)
            .args(["auth", "list"])
            .stdin(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        // Only the child should inherit the writer. dup2 and fcntl are
        // async-signal-safe and the parent keeps writer alive through spawn.
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(fd, 3) < 0 || libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let result = run(&mut cmd, 0);
        assert_eq!(result, json!({"accounts":[]}));
        drop(writer);
        let mut worker = String::new();
        // EOF also proves that a quiet invocation didn't launch a worker.
        reader.read_to_string(&mut worker).unwrap_or_else(|err| {
            panic!(
                "worker did not finish: {err}, output={worker:?}, state={}, requests={:?}",
                i.state(),
                i.server.reads()
            )
        });
        assert_eq!(worker, expected);
        let mut buf = [0; 4096];
        match master.read(&mut buf) {
            Ok(n) => String::from_utf8_lossy(&buf[..n]).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => String::new(),
            Err(e) => panic!("{e}"),
        }
    };
    let before = i.state();
    assert!(interactive(&["--json"], "").is_empty());
    assert_eq!(i.state(), before);
    assert!(
        interactive(&[], "update --background\nexit 0\n")
            .contains(&format!("sai {NEW} is available"))
    );
    let state = i.state();
    assert_eq!(state["notified"], format!("available:{NEW}"));
    assert!(state["scheduledAt"].is_number());
    assert!(state.get("startedAt").is_none());
    assert!(interactive(&[], "").is_empty());
    assert_eq!(state, i.state());
    assert!(i.server.reads().is_empty());
}

fn cursor(i: &Install, cmd: &mut Command) {
    let path = i.home.join(".cursor/mcp.json");
    private(path.parent().unwrap());
    let mut data = json!({"mcpServers":{"sai":{"command":"sai-mcp","args":[],"env":{"SAI_HOME":i.profile}},"other":{"command":"unchanged"}}});
    put(&path, data.clone());
    let project = i.home.join("project");
    private(&project);
    let out = cmd
        .current_dir(project)
        .env("PATH", "/usr/bin:/bin")
        .args(["--json", "doctor", "--offline"])
        .output()
        .unwrap();
    data["mcpServers"]["sai"]["command"] = json!(i.public);
    data["mcpServers"]["sai"]["args"] = json!(["mcp", "serve"]);
    assert_eq!(read(path), data, "{out:?}");
}

#[test]
fn doctor() {
    let i = Install::managed();
    cursor(&i, &mut i.command(&i.public));
}

#[test]
fn invalid_override() {
    let i = Install::managed();
    for file in [false, true] {
        if file {
            fs::write(
                i.profile.join("config.toml"),
                "[update]\nauto = 'bad-file-value'\n",
            )
            .unwrap();
        }
        for args in [
            &["config", "list"][..],
            &["mcp", "serve"],
            &["doctor", "--offline", "--no-fix"],
        ] {
            for flags in [&[][..], &["--json"]] {
                let out = i
                    .command(&i.public)
                    .args(flags)
                    .args(args)
                    .env("SAI_UPDATE_AUTO", "invalid-override")
                    .output()
                    .unwrap();
                assert_eq!(out.status.code(), Some(2), "{out:?}");
                let message = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                assert!(
                    message.contains(
                        "SAI_UPDATE_AUTO: Invalid value for update.auto: expected true or false"
                    ),
                    "{message}"
                );
                assert!(
                    !message.contains("invalid-override") && !message.contains("bad-file-value")
                );
            }
        }
    }
}

#[test]
fn update_logs() {
    for background in [true, false] {
        let i = Install::download();
        let mut cmd = i.update();
        cmd.env("SAI_LOG", "true");
        if background {
            run(cmd.arg("--background").env("PATH", ""), 0);
        } else {
            i.server.set(
                "/repos/SaiDotFun/open-sai/releases".into(),
                Reply::Bytes(vec![]),
            );
            run(cmd.arg("--check"), 1);
        }
        let mut events = Vec::new();
        for entry in fs::read_dir(i.profile.join("logs")).unwrap().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                assert!(entry.file_name().to_string_lossy().starts_with("update-"));
                for line in fs::read_to_string(path).unwrap().lines() {
                    events.push(serde_json::from_str::<Value>(line).unwrap());
                }
            }
        }
        assert_eq!(events.len(), 3, "{events:?}");
        assert_eq!(events[0]["event"], "command.start");
        assert_eq!(events[2]["event"], "command.end");
        assert_eq!(events[2]["exitCode"], i32::from(!background));
        if background {
            assert_eq!(events[1]["event"], "update.result");
            assert_eq!(events[1]["background"], true);
            assert_eq!(events[1]["status"], "unsupported");
        } else {
            assert_eq!(events[1]["event"], "update.check");
            assert_eq!(events[1]["ok"], false);
        }
    }
}

#[path = "../../sai-core/tests/support/loopback.rs"]
mod loopback;
