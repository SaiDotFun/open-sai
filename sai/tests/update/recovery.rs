use super::*;

fn interrupted(i: &Install) -> PathBuf {
    let old = i.public.canonicalize().unwrap();
    let new = format!("2.0.0-{}", "a".repeat(64));
    private(&i.root.join(&new));
    link_binary(BIN, &i.root.join(&new).join("sai"));
    let selector = i.root.join("current");
    fs::remove_file(&selector).unwrap();
    symlink(format!("{new}/sai"), selector).unwrap();
    let owner = i.public.symlink_metadata().unwrap();
    let record = i.root.join("pending.json");
    put(
        &record,
        json!({"old":old.parent().unwrap().file_name().unwrap().to_str().unwrap(),
        "new":new,"launcher":[owner.dev(),owner.ino()]}),
    );
    record
}

#[test]
fn pending() {
    let i = Install::managed();
    let old = i.public.canonicalize().unwrap();
    let record = interrupted(&i);
    let staged = i.public.canonicalize().unwrap();
    let before = read(&record);
    run(i.update().arg("--check"), 0);
    assert_eq!(read(&record), before);
    assert_eq!(i.public.canonicalize().unwrap(), staged);
    run(
        i.update()
            .arg("--background")
            .env("SAI_UPDATE_AUTO", "false"),
        0,
    );
    assert_eq!(i.state()["result"]["status"], "available");
    assert_eq!(read(&record), before);
    assert_eq!(i.public.canonicalize().unwrap(), staged);
    assert_eq!(run(i.update().args(["--to", OLD]), 0)["status"], "current");
    assert!(!record.exists());
    assert_eq!(i.public.canonicalize().unwrap(), old);
}

#[test]
fn replaced_pending() {
    for previous in [true, false] {
        for fault in ["direct", "legacy", "replaced"] {
            let i = Install::managed();
            let record = interrupted(&i);
            let staged = i.public.canonicalize().unwrap();
            let mut saved = read(&record);
            if !previous {
                saved["old"] = Value::Null;
            }
            if fault != "replaced" {
                saved.as_object_mut().unwrap().remove("launcher");
            }
            put(&record, saved.clone());
            fs::rename(&i.public, i.bin.join("previous")).unwrap();
            let (code, reason) = if fault == "direct" {
                symlink(&staged, &i.public).unwrap();
                (3, "no longer points to a managed Sai binary")
            } else {
                symlink(".sai-native/current", &i.public).unwrap();
                (
                    1,
                    if fault == "legacy" {
                        "no launcher identity"
                    } else {
                        "launcher changed during the interrupted install"
                    },
                )
            };
            let inode = i.public.symlink_metadata().unwrap().ino();
            let out = run(&mut i.update(), code);
            assert!(out.to_string().contains(reason), "{out}");
            assert_eq!(i.public.symlink_metadata().unwrap().ino(), inode);
            assert_eq!(i.public.canonicalize().unwrap(), staged);
            assert_eq!(read(record), saved);
            assert!(i.server.reads().is_empty());
        }
    }
}

#[test]
fn staged_competitor() {
    fn entry(path: &Path) -> Value {
        let m = path.symlink_metadata().unwrap();
        json!([m.dev(), m.ino(), path.read_link().unwrap()])
    }
    for withdrawn in [true, false] {
        for occupied in [true, false] {
            let i = Install::managed();
            let old = i.public.canonicalize().unwrap();
            let record = interrupted(&i);
            let stage = i.root.join(".launcher-switch");
            private(&stage);
            let displaced = stage.join("sai");
            let expected = entry(&i.public);
            fs::rename(&i.public, i.bin.join("previous")).unwrap();
            symlink("competitor", &displaced).unwrap();
            let saved = entry(&displaced);
            let published = if withdrawn {
                symlink("candidate", stage.join("public")).unwrap();
                entry(&stage.join("public"))
            } else {
                Value::Null
            };
            if occupied {
                symlink("new-owner", &i.public).unwrap();
            }
            let mut pending = read(&record);
            pending.as_object_mut().unwrap().remove("launcher");
            pending["launcher_switch"] =
                json!({"staged":".launcher-switch/sai","expected":expected,"published":published});
            put(&record, pending.clone());
            let base = i.server.base();
            let result = run(
                i.command(old)
                    .args(["--json", "update", "--api-base", &base, "--web-base", &base]),
                1,
            );
            assert!(
                result
                    .to_string()
                    .contains("launcher changed during the switch"),
                "{result}"
            );
            assert!(i.server.reads().is_empty());
            if occupied {
                assert_eq!(i.public.read_link().unwrap(), Path::new("new-owner"));
                assert_eq!(entry(&displaced), saved);
                assert_eq!(read(record), pending);
            } else {
                assert_eq!(entry(&i.public), saved);
                assert!(!record.exists() && !stage.exists());
            }
        }
    }
}
