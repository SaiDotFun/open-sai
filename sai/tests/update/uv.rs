//! Run uv offline with local wheels. The wheel's only executable is a shell script.
use super::*;

fn wheel_name(v: &str) -> String {
    format!("sai_cli-{}-py3-none-any.whl", v.replace("-rc.", "rc"))
}

fn wheel(dir: &Path, v: &str, hook: &str) -> PathBuf {
    let path = dir.join(wheel_name(v));
    let tmp = tempfile::tempdir_in(dir).unwrap();
    let version = v.replace("-rc.", "rc");
    let stem = format!("sai_cli-{version}");
    let info = format!("{stem}.dist-info");
    let script = format!("{stem}.data/scripts/sai");
    let root = tmp.path();
    private(&root.join(&info));
    private(root.join(&script).parent().unwrap());
    fs::write(root.join(&script), program(v, hook)).unwrap();
    fs::set_permissions(root.join(&script), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        root.join(&info).join("METADATA"),
        format!("Metadata-Version: 2.1\nName: sai-cli\nVersion: {version}\n"),
    )
    .unwrap();
    fs::write(
        root.join(&info).join("WHEEL"),
        "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
    )
    .unwrap();
    fs::write(
        root.join(&info).join("RECORD"),
        format!("{script},,\n{info}/WHEEL,,\n{info}/METADATA,,\n{info}/RECORD,,\n"),
    )
    .unwrap();
    assert!(
        Command::new("zip")
            .current_dir(root)
            .arg("-qr")
            .arg(&path)
            .arg(".")
            .status()
            .unwrap()
            .success()
    );
    path
}

fn real_uv() -> PathBuf {
    let output = Command::new("which").arg("uv").output().unwrap();
    let mut path = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
    if path.ends_with("shims/uv") {
        let out = Command::new("mise").args(["which", "uv"]).output().unwrap();
        path = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    }
    path.canonicalize()
        .expect("install uv for offline tool update tests")
}

struct Tool {
    i: Install,
    tools: PathBuf,
    prefix: PathBuf,
    native: PathBuf,
    initial: PathBuf,
    pending: PathBuf,
    release: PathBuf,
}

impl Tool {
    fn new() -> Self {
        let i = Install::empty();
        let tools = i.home.join("uv tools");
        let prefix = tools.join("sai-cli");
        let native = i.profile.join("bin/sai-native");
        private(native.parent().unwrap());
        link_binary(BIN, &native);
        symlink(real_uv(), i.bin.join("uv")).unwrap();
        let initial = wheel(&i.home, OLD, "");
        let pending = tools.join(".sai-cli-native-pending.json");
        let release = tools.join(".sai-cli-release.json");
        let t = Self {
            i,
            tools,
            prefix,
            native,
            initial,
            pending,
            release,
        };
        t.install(&t.initial);
        let data = fs::read(&t.initial).unwrap();
        put(
            &t.release,
            json!({"schema":1,"tag":format!("sai-cli/v{OLD}"),"sha256":digest(&data),
            "installed":digest(&fs::read(t.info().join("RECORD")).unwrap()),"wheel":t.initial}),
        );
        t.i.server.asset(OLD, &wheel_name(OLD), data);
        t
    }

    fn info(&self) -> PathBuf {
        fs::read_dir(self.prefix.join("lib"))
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("python"))
            .unwrap()
            .path()
            .join(format!("site-packages/sai_cli-{OLD}.dist-info"))
    }

    fn command(&self, exe: &Path) -> Command {
        let mut cmd = self.i.command(exe);
        cmd.env("UV_TOOL_DIR", &self.tools)
            .env("UV_TOOL_BIN_DIR", &self.i.bin)
            .env("UV_CACHE_DIR", self.i.home.join("cache"))
            .env("UV_NO_CONFIG", "1")
            .env("UV_OFFLINE", "1")
            .env("UV_PYTHON_DOWNLOADS", "never")
            .env("UV_CONCURRENT_INSTALLS", "1")
            .env("UV_CONCURRENT_BUILDS", "1");
        cmd
    }

    fn install(&self, path: &Path) {
        let out = self
            .command(&self.i.bin.join("uv"))
            .args([
                "tool",
                "install",
                "--force",
                "--offline",
                "--python",
                "/usr/bin/python3",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    fn publish(&self, v: &str, hook: &str) {
        let path = wheel(&self.i.home, v, hook);
        self.i
            .server
            .asset(v, &wheel_name(v), fs::read(path).unwrap());
        self.i.server.tags(&[v]);
    }

    fn update(&self) -> Command {
        let mut cmd = self.command(&self.native);
        let base = self.i.server.base();
        cmd.env("SAI_NATIVE_UV_PREFIX", &self.prefix).args([
            "--json",
            "update",
            "--web-base",
            &base,
            "--api-base",
            &base,
        ]);
        cmd
    }

    fn recover(&self) -> Command {
        let mut cmd = self.update();
        cmd.env_remove("SAI_NATIVE_UV_PREFIX").arg("--recover");
        cmd
    }

    fn interrupt(&self) {
        let hash = digest(&fs::read(&self.initial).unwrap());
        let cached = self.tools.join(".sai-cli-native-wheels").join(&hash);
        private(&cached);
        fs::copy(&self.initial, cached.join(wheel_name(OLD))).unwrap();
        put(
            &self.pending,
            json!({"version":OLD,"digest":hash,"launcher":self.i.public,
            "python":self.prefix.join("bin/python").canonicalize().unwrap(),"cwd":self.i.home,
            "original_record":read(&self.release)["installed"]}),
        );
    }
}

#[test]
fn upgrade() {
    let t = Tool::new();
    t.publish(NEW, "");
    let inode = t.i.public.symlink_metadata().unwrap().ino();
    assert_eq!(
        run(t.update().arg("--check"), 0)["install"]["kind"],
        "uv-tool-release"
    );
    let reads = t.i.server.reads();
    run(
        t.update()
            .args(["--to", NEW])
            .env("UV_TOOL_DIR", t.i.home.join("wrong")),
        3,
    );
    assert_eq!(t.i.server.reads(), reads);
    assert_eq!(run(&mut t.update(), 0)["status"], "updated");
    assert_eq!(t.i.public.symlink_metadata().unwrap().ino(), inode);
    assert!(!t.pending.exists());
    t.i.version(NEW);
}

#[test]
fn recover() {
    let t = Tool::new();
    t.interrupt();
    fs::remove_file(&t.i.public).unwrap();
    fs::remove_dir_all(&t.prefix).unwrap();
    assert_eq!(run(&mut t.recover(), 0)["status"], "recovered");
    t.i.version(OLD);
    assert!(!t.pending.exists());
    run(&mut t.recover(), 3);
    assert!(t.i.server.reads().is_empty());
}

#[test]
fn trial_and_offline_profile() {
    let t = Tool::new();
    t.publish(
        NEW,
        r#"
[ "$(stat -c %a "$SAI_HOME")" = 700 ] || exit 8
if [ ! -e "$SAI_HOME/verified" ]; then
    [ -n "$SAI_NATIVE_RELEASE_BASE" ] || exit 7
    touch "$SAI_HOME/verified"
fi"#,
    );
    let mut cmd = t.update();
    cmd.env("SAI_HOME", "profile");
    // Only the child gets a group-writable umask.
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o002);
            Ok(())
        });
    }
    assert_eq!(run(&mut cmd, 0)["status"], "updated");
    assert!(t.i.profile.join("verified").exists());
    assert!(!t.i.profile.join("profile").exists());
    t.i.version(NEW);
}

#[test]
fn release_candidate() {
    for (reported, code) in [("0.2.0rc1", 0), ("0.2.0rc2", 1)] {
        let t = Tool::new();
        let v = "0.2.0-rc.1";
        t.publish(
            v,
            &format!(r#"if [ "$1" = --version ]; then echo 'sai, version {reported}'; exit; fi"#),
        );
        let out = run(t.update().args(["--to", v]), code);
        if code == 0 {
            assert_eq!(out["target"], v);
        } else {
            assert!(out.to_string().contains("did not report 0.2.0-rc.1"));
            t.i.version(OLD);
        }
    }
}

#[test]
fn rollback() {
    for staging in [false, true] {
        let t = Tool::new();
        t.publish(NEW,if staging{""}else{r#"if [ "$0" = "$HOME/uv tools/sai-cli/bin/sai" ] && [ "$1" = mcp ]; then exit 9; fi"#});
        if staging {
            let bin = t.tools.join(".sai-cli-native-wheels/restore-bin");
            private(&bin);
            fs::set_permissions(bin, fs::Permissions::from_mode(0o770)).unwrap();
        }
        let inode = t.i.public.symlink_metadata().unwrap().ino();
        let out = run(&mut t.update(), 1);
        assert!(out.to_string().contains("Rolled back"), "{out}");
        assert_eq!(t.i.state()["result"]["rolledBack"], true);
        assert_eq!(t.i.public.symlink_metadata().unwrap().ino(), inode);
        assert!(!t.pending.exists());
        t.i.version(OLD);
    }
}

#[test]
fn rollback_receipt() {
    let t = Tool::new();
    t.interrupt();
    let candidate = wheel(&t.i.home, NEW, "");
    let hash = digest(&fs::read(&candidate).unwrap());
    let dir = t.tools.join(".sai-cli-native-wheels").join(&hash);
    private(&dir);
    let cached = dir.join(wheel_name(NEW));
    fs::rename(candidate, &cached).unwrap();
    let mut record = read(&t.pending);
    record["next"] = json!({"version":NEW,"digest":hash});
    put(&t.pending, record);
    t.install(&cached);
    t.i.version(NEW);
    let inode = t.i.public.symlink_metadata().unwrap().ino();
    run(&mut t.recover(), 0);
    assert_eq!(t.i.public.symlink_metadata().unwrap().ino(), inode);
    t.i.version(OLD);
    let out = t
        .command(&t.i.bin.join("uv"))
        .args(["tool", "upgrade", "--offline", "sai-cli"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    t.i.version(OLD);
}

#[test]
fn custom_wheel() {
    let t = Tool::new();
    let mut record = read(&t.release);
    record["installed"] = json!("c".repeat(64));
    put(&t.release, record);
    for missing in [false, true] {
        if missing {
            fs::remove_file(&t.release).unwrap();
        }
        assert_eq!(
            run(t.update().arg("--check"), 0)["install"]["kind"],
            "uv-tool-other"
        );
        let before = t.i.server.reads();
        run(t.update().args(["--to", NEW]), 3);
        assert_eq!(before, t.i.server.reads());
        t.i.version(OLD);
    }
}

#[test]
fn authority() {
    let t = Tool::new();
    for (host, kind) in [
        ("github.com", "uv-tool-release"),
        ("github.com:443", "uv-tool-other"),
        ("GITHUB.COM", "uv-tool-other"),
    ] {
        put(
            t.info().join("direct_url.json"),
            json!({"url":format!("https://{host}{}",key(OLD,&wheel_name(OLD))),"archive_info":{}}),
        );
        let out = run(
            t.command(&t.native)
                .env("SAI_NATIVE_UV_PREFIX", &t.prefix)
                .args([
                    "--json",
                    "update",
                    "--check",
                    "--api-base",
                    &t.i.server.base(),
                ]),
            0,
        );
        assert_eq!(out["install"]["kind"], kind);
    }
}

#[test]
fn interrupted() {
    for fault in [
        "launcher",
        "receipt",
        "interpreter",
        "environment",
        "foreign",
        "relative",
    ] {
        let t = Tool::new();
        t.interrupt();
        let mut cmd = t.update();
        cmd.args(["--to", OLD]);
        match fault {
            "receipt" => fs::remove_file(t.prefix.join("uv-receipt.toml")).unwrap(),
            "interpreter" => fs::remove_file(t.prefix.join("bin/python")).unwrap(),
            "environment" => {
                fs::remove_dir_all(&t.prefix).unwrap();
                link_binary(BIN, &t.i.home.join("sai"));
                cmd.env(
                    "PATH",
                    format!("{}:{}:/usr/bin:/bin", t.i.bin.display(), t.i.home.display()),
                );
            }
            _ => {
                fs::remove_file(&t.i.public).unwrap();
                if fault == "foreign" {
                    symlink(&t.native, &t.i.public).unwrap();
                }
                if fault == "relative" {
                    cmd.current_dir(&t.i.profile).env("UV_TOOL_BIN_DIR", "bin");
                }
            }
        }
        if fault == "foreign" {
            run(&mut cmd, 3);
            assert_eq!(t.i.public.read_link().unwrap(), t.native);
            assert!(t.pending.exists());
        } else {
            assert_eq!(run(&mut cmd, 0)["status"], "current");
            assert!(!t.pending.exists());
            assert!(t.prefix.join("uv-receipt.toml").exists());
            assert!(!t.i.profile.join("bin/sai").exists());
            t.i.version(OLD);
        }
        assert_eq!(t.i.server.reads(), Vec::<String>::new(), "{fault}");
    }
}

#[test]
fn retired_receipt() {
    for files in [
        &["METADATA"][..],
        &["METADATA", "RECORD"],
        &["RECORD"],
        &["direct_url.json"],
    ] {
        let t = Tool::new();
        t.interrupt();
        let inode = t.i.public.symlink_metadata().unwrap().ino();
        let receipt = t.prefix.join("uv-receipt.toml");
        fs::remove_file(&receipt).unwrap();
        for file in files {
            fs::remove_file(t.info().join(file)).unwrap();
        }
        run(&mut t.recover(), 0);
        assert_eq!(t.i.public.symlink_metadata().unwrap().ino(), inode);
        assert!(receipt.exists());
        assert!(!t.pending.exists());
        t.i.version(OLD);
    }
}

#[test]
fn bridge() {
    for fault in ["partial", "legacy", "empty", "foreign", "occupied"] {
        let t = Tool::new();
        t.interrupt();
        let info = t.info();
        if fault == "legacy" {
            let mut record = read(&t.pending);
            record.as_object_mut().unwrap().remove("original_record");
            put(&t.pending, record);
        }
        if matches!(fault, "foreign" | "occupied") {
            let dir = t.i.home.join("foreign");
            private(&dir);
            t.install(&wheel(&dir, OLD, "# custom"));
        }
        if fault != "occupied" {
            fs::remove_file(t.prefix.join("bin/sai")).unwrap();
            if matches!(fault, "empty" | "legacy") {
                fs::remove_dir_all(&info).unwrap();
                if fault == "empty" {
                    private(&info);
                }
            } else {
                fs::remove_file(info.join("METADATA")).unwrap();
            }
        }
        let refused = matches!(fault, "foreign" | "occupied");
        run(&mut t.recover(), if refused { 3 } else { 0 });
        assert_eq!(t.pending.exists(), refused);
        if !refused {
            t.i.version(OLD);
        }
    }
}

impl Tool {
    fn wrap_uv(&self, hook: &str) {
        let uv = self.i.bin.join("uv");
        fs::rename(&uv, self.i.bin.join("real-uv")).unwrap();
        fs::write(
            &uv,
            format!("#!/bin/sh\n{hook}\nexec \"$HOME/bin/real-uv\" \"$@\"\n"),
        )
        .unwrap();
        fs::set_permissions(uv, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn competing_recovery() {
    for cooperative in [true, false] {
        let t = Tool::new();
        t.interrupt();
        fs::remove_file(&t.i.public).unwrap();
        fs::remove_dir_all(&t.prefix).unwrap();
        t.wrap_uv(
            r#"if [ "$2" = install ] && [ ! -f "$HOME/attempt" ]; then
    touch "$HOME/attempt"
    if [ "$COOPERATE" = false ] || flock -n "$HOME/bin/.sai-update.lock" true; then
        ln -s "$HOME/profile/bin/sai-native" "$PUBLIC"
    fi
fi"#,
        );
        run(
            t.recover().env("COOPERATE", cooperative.to_string()),
            if cooperative { 0 } else { 1 },
        );
        assert!(t.i.home.join("attempt").exists());
        if !cooperative {
            assert!(t.pending.exists());
            assert_eq!(t.i.public.read_link().unwrap(), t.native);
            fs::remove_file(&t.i.public).unwrap();
            run(&mut t.recover(), 0);
        }
        assert!(!t.pending.exists());
        t.i.version(OLD);
    }
}

#[test]
fn competing_update() {
    for same in [true, false] {
        let t = Tool::new();
        t.publish(NEW, "");
        let target = if same {
            t.i.public.read_link().unwrap()
        } else {
            t.native.clone()
        };
        let replacement = t.i.bin.join("replacement");
        symlink(&target, &replacement).unwrap();
        let inode = replacement.symlink_metadata().unwrap().ino();
        t.wrap_uv(
            r#"if [ "$2" = install ] && [ "$UV_TOOL_DIR" = "$HOME/uv tools" ]; then
    mv "$HOME/bin/replacement" "$PUBLIC"
fi"#,
        );
        run(&mut t.update(), 1);
        assert_eq!(t.i.public.read_link().unwrap(), target);
        assert_eq!(t.i.public.symlink_metadata().unwrap().ino(), inode);
        assert!(t.pending.exists());
        assert_eq!(t.i.state()["result"]["rolledBack"], false);
    }
}

#[test]
fn opt_out_recovery() {
    for during in [false, true] {
        let t = Tool::new();
        t.interrupt();
        let before = fs::read(&t.pending).unwrap();
        fs::remove_file(&t.i.public).unwrap();
        let mut cmd = t.update();
        if during {
            t.wrap_uv(r#"if [ "$*" = "tool dir --bin" ]; then printf '[update]\nauto = false\n' > "$SAI_HOME/config.toml"; fi"#);
        } else {
            cmd.env("SAI_UPDATE_AUTO", "false");
        }
        run(cmd.arg("--background"), 0);
        assert!(!t.i.public.is_symlink());
        assert_eq!(fs::read(&t.pending).unwrap(), before);
        assert_eq!(t.i.state()["result"]["status"], "available");
    }
}

#[test]
fn opt_out_download() {
    let t = Tool::new();
    t.publish(NEW, "");
    let (entered, resume) = t.i.server.pause(key(NEW, &wheel_name(NEW)));
    let child = t.update().arg("--background").spawn().unwrap();
    entered.recv_timeout(Duration::from_secs(4)).unwrap();
    t.i.disable();
    resume.send(()).unwrap();
    report(child.wait_with_output().unwrap(), 0);
    assert_eq!(t.i.state()["result"]["status"], "available");
    assert!(!t.tools.join(".sai-cli-native-wheels").exists());
    t.i.version(OLD);
}

#[test]
fn shared_lock() {
    let t = Tool::new();
    t.publish(NEW, "");
    let lock = File::create(t.i.bin.join(".sai-update.lock")).unwrap();
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    lock.lock().unwrap();
    run(t.update().args(["--background", "--to", NEW]), 0);
    assert!(t.i.server.reads().is_empty());
    t.i.version(OLD);
}

#[test]
fn doctor() {
    let t = Tool::new();
    cursor(
        &t.i,
        t.command(&t.native).env("SAI_NATIVE_UV_PREFIX", &t.prefix),
    );
}

#[test]
fn downgrade() {
    for project in [false, true] {
        let t = Tool::new();
        t.publish("0.0.1", "");
        let config = t.i.home.join(".cursor/mcp.json");
        private(config.parent().unwrap());
        let mut data = json!({"mcpServers":{"sai":{"command":t.i.public,"args":["mcp","serve"]},
            "sai-mcp":{"command":"sai-mcp","args":[],"env":{"SAI_HOME":t.i.profile},"disabled":true}}});
        put(&config, data.clone());
        let mut cmd = t.update();
        if project {
            cmd.current_dir(&t.i.profile);
        }
        let out = run(cmd.args(["--to", "0.0.1"]), 0);
        assert_eq!(out["installed"], "0.0.1");
        data["mcpServers"]["sai-mcp"]["command"] = json!(t.i.public);
        data["mcpServers"]["sai-mcp"]["args"] = json!(["mcp", "serve"]);
        assert_eq!(read(config), data);
        assert_eq!(out["mcp"][0]["legacyName"], "sai-mcp");
        assert_eq!(out["mcp"][0]["status"], "warn");
        assert_eq!(t.i.state()["result"]["mcp"], out["mcp"]);
    }
}
