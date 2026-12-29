use super::*;

#[test]
fn current_download() {
    let i = Install::download();
    let data = fs::read(&i.public).unwrap();
    i.server.asset(OLD, &name(OLD), archive(&data, ""));
    i.server.tags(&[OLD]);
    assert_eq!(run(&mut i.update(), 0)["status"], "current");
    assert!(!i.public.is_symlink());
}

#[test]
fn real_release() {
    let i = Install::download();
    let data = fs::read(&i.public).unwrap();
    i.server.asset(OLD, &name(OLD), archive(&data, ""));
    let checked = run(i.update().arg("--check"), 0);
    assert_eq!(checked["updateAvailable"], true);
    assert_eq!(checked["update"]["note"], "Run `sai update` to install it.");
    // The first transfer fails after adoption. A later release may replace
    // the retained copy in the background only if it matches the archive.
    i.server.set(
        key("9998.0.0", "SHA256SUMS"),
        Reply::Bytes(format!("{} *{}\n", "0".repeat(64), name("9998.0.0")).into_bytes()),
    );
    run(i.update().args(["--to", "9998.0.0"]), 1);
    assert!(i.public.is_symlink());
    i.background();
    assert_eq!(i.state()["result"]["status"], "updated");
    assert_eq!(
        i.public.read_link().unwrap(),
        Path::new(".sai-native/current")
    );
    i.assert_kept(&data);
    i.version(NEW);
}

#[test]
fn local_build() {
    let i = Install::download();
    let data = fs::read(&i.public).unwrap();
    i.background();
    assert_eq!(i.state()["result"]["status"], "available");
    assert!(!i.public.is_symlink());
    assert_eq!(fs::read(&i.public).unwrap(), data);
    assert_eq!(run(&mut i.update(), 0)["status"], "updated");
    i.assert_kept(&data);
    i.version(NEW);
}

#[test]
fn same_version() {
    let i = Install::download();
    i.server.tags(&[OLD]);
    assert_eq!(run(&mut i.update(), 0)["status"], "updated");
    assert_eq!(fs::read(&i.public).unwrap(), program(OLD, ""));
    let retained = fs::read_dir(&i.root)
        .unwrap()
        .flatten()
        .find(|e| e.path().join("unverified").exists())
        .unwrap();
    let base = i.server.base();
    let again = run(
        i.command(retained.path().join("sai")).args([
            "--json",
            "update",
            "--api-base",
            &base,
            "--web-base",
            &base,
        ]),
        0,
    );
    assert_eq!(again["status"], "current");
}

#[test]
fn failed_update() {
    let i = Install::download();
    i.server.release(NEW, FAIL_INSTALLED);
    run(&mut i.update(), 1);
    assert!(i.public.is_symlink());
    i.version(OLD);
    assert_eq!(
        run(i.update().arg("--check"), 0)["install"]["kind"],
        "standalone"
    );
    assert_eq!(i.state()["result"]["rolledBack"], true);
    retry_local(&i);
}

fn retry_local(i: &Install) {
    let old = i.public.canonicalize().unwrap();
    i.server.release("9999.0.1", "");
    i.background();
    assert_eq!(i.state()["result"]["status"], "available");
    assert_eq!(i.public.canonicalize().unwrap(), old);
    i.server.tags(&[OLD]);
    assert_eq!(run(&mut i.update(), 0)["status"], "updated");
    assert_eq!(fs::read(&i.public).unwrap(), program(OLD, ""));
}

#[test]
fn killed_update() {
    let i = Install::download();
    let (entered, resume) = i.server.pause(key(NEW, &name(NEW)));
    let mut child = i.update().spawn().unwrap();
    entered.recv_timeout(Duration::from_secs(4)).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    resume.send(()).unwrap();
    assert!(i.public.is_symlink());
    retry_local(&i);
}

#[test]
fn leftovers() {
    let i = Install::download();
    private(&i.root);
    let selector = i.root.join("current");
    fs::write(&selector, "unrelated").unwrap();
    assert!(
        run(&mut i.update(), 1)
            .to_string()
            .contains("left over from another")
    );
    assert_eq!(fs::read(&selector).unwrap(), b"unrelated");
    fs::remove_file(selector).unwrap();
    let data = fs::read(&i.public).unwrap();
    let dir = i.root.join(format!("{OLD}-{}", digest(&data)));
    private(&dir);
    fs::write(dir.join("sai"), &data).unwrap();
    assert!(run(&mut i.update(), 1).to_string().contains("does not run"));
    assert!(!i.public.is_symlink());
    assert_eq!(fs::read(&i.public).unwrap(), data);
    i.version(OLD);
}

#[test]
fn refused_offline() {
    let i = Install::empty();
    let home = i.home.join("other");
    private(&home);
    for (path, expected) in [
        ("Downloads/sai", "not on your PATH"),
        ("bin/sai-old", "not on your PATH"),
        ("mise/installs/tool/sai", "Update sai with mise"),
        (".asdf/installs/tool/sai", "Update sai with asdf"),
        ("Cellar/tool/sai", "Update sai with Homebrew"),
        ("nix/store/tool/sai", "Update sai with Nix"),
        ("outside/sai", "outside your home directory"),
    ] {
        let exe = i.home.join(path);
        let dir = exe.parent().unwrap();
        private(dir);
        link_binary(BIN, &exe);
        let mut cmd = i.command(&exe);
        let base = i.server.base();
        cmd.args(["--json", "update", "--api-base", &base, "--web-base", &base]);
        if path.starts_with("outside") {
            private(&home.join(".local"));
            symlink(dir, home.join(".local/bin")).unwrap();
            cmd.env("HOME", &home);
        }
        if !path.starts_with("Downloads") {
            cmd.env("PATH", dir);
        }
        let result = run(&mut cmd, 3);
        if path.starts_with("outside") {
            let advice = result["error"]["message"].as_str().unwrap();
            assert!(advice.contains("inside your home directory"));
            assert!(!advice.contains("~/.local/bin"));
        }
        assert!(
            result["error"]["message"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{result}"
        );
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        assert!(!exe.is_symlink());
    }
    assert!(i.server.reads().is_empty());
}

#[test]
fn shadowed() {
    for i in [Install::managed(), Install::download()] {
        let shadow = i.home.join("sai");
        symlink(&i.public, &shadow).unwrap();
        let out = run(i.update().env("PATH", &i.home), 3);
        let msg = out["error"]["message"].as_str().unwrap();
        assert!(msg.contains(shadow.to_str().unwrap()) && msg.contains(i.public.to_str().unwrap()));
        assert!(i.server.reads().is_empty());
    }
}

#[test]
fn concurrent_first_updates() {
    let i = Install::download();
    let lock = File::create(i.bin.join(".sai-update.lock")).unwrap();
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    lock.lock().unwrap();
    // spawn returns after exec. Both processes now run the user's original file.
    let first = i.update().spawn().unwrap();
    let second = i.update().spawn().unwrap();
    drop(lock);
    let mut states = [first, second].map(|p| {
        report(p.wait_with_output().unwrap(), 0)["status"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    states.sort();
    assert_eq!(states, ["current", "updated"]);
    assert_eq!(i.state()["result"]["status"], "updated");
}
