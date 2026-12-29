use super::*;

#[test]
fn selection() {
    let i = Install::managed();
    let versions = [
        NEW, "9999.0.1", "9999.0.2", "9999.0.3", "9999.0.4", "9999.0.5", "9999.0.6", "9999.0.7",
    ];
    for v in &versions[..6] {
        i.server.release(v, "");
    }
    i.server.asset(versions[6], "other.tar.gz", vec![1]);
    i.server.asset(versions[7], "python.whl", vec![1]);
    for (v, reply) in versions[1..].iter().zip([
        Reply::Bytes(vec![]),
        Reply::Bytes(vec![255]),
        Reply::Redirect("/missing".into()),
        Reply::Bytes(vec![0; 65537]),
        Reply::Stream(1024),
    ]) {
        i.server.set(key(v, "SHA256SUMS"), reply);
    }
    i.server.tags(&versions);
    let missing = run(i.update().args(["--to", versions[7]]), 1);
    assert!(missing.to_string().contains(&name(versions[7])));
    let large = run(i.update().args(["--to", versions[4]]), 1);
    assert!(large.to_string().contains("SHA256SUMS is too large"));
    assert_eq!(run(&mut i.update(), 0)["target"], NEW);
    i.version(NEW);
}

#[test]
fn explicit_targets() {
    let i = Install::managed();
    let old = i.public.canonicalize().unwrap();
    let rc = "9999.0.0-rc.1";
    i.server.release(rc, "");
    i.server.release("0.0.9", "");
    i.server.tags(&[rc, "0.0.9"]);
    assert_eq!(run(&mut i.update(), 0)["status"], "current");
    assert_eq!(run(i.update().args(["--to", rc]), 0)["target"], rc);
    let base = i.server.base();
    run(
        i.command(old).args([
            "--json",
            "update",
            "--web-base",
            &base,
            "--api-base",
            &base,
            "--to",
            "0.0.9",
        ]),
        0,
    );
    i.version("0.0.9");
}

#[test]
fn invalid_assets() {
    let i = Install::managed();
    let old = i.public.canonicalize().unwrap();
    let file = name(NEW);
    for fault in ["duplicate", "traversal", "symlink", "checksum", "repeated"] {
        let data = archive(&program(NEW, ""), fault);
        let line = format!("{} *{file}\n", digest(&data));
        i.server.asset(NEW, &file, data);
        if fault == "checksum" {
            i.server.set(
                key(NEW, "SHA256SUMS"),
                Reply::Bytes(format!("{} *{file}\n", "0".repeat(64)).into_bytes()),
            );
        }
        if fault == "repeated" {
            i.server.set(
                key(NEW, "SHA256SUMS"),
                Reply::Bytes(line.repeat(2).into_bytes()),
            );
        }
        let out = run(i.update().args(["--to", NEW]), 1);
        assert!(out.to_string().contains("is unchanged"), "{out}");
        assert_eq!(i.public.canonicalize().unwrap(), old);
        assert_eq!(fs::read_dir(&i.root).unwrap().count(), 2);
    }
}

#[test]
fn redirect() {
    let i = Install::managed();
    let other = Server::start();
    let path = key(NEW, &name(NEW));
    i.server.set(
        path.clone(),
        Reply::Redirect(format!("{}{path}", other.base())),
    );
    run(&mut i.update(), 1);
    assert!(other.reads().is_empty());
    i.version(OLD);
}

#[test]
fn stream_limits() {
    let i = Install::managed();
    for (file, size) in [(name(NEW), 1 << 20), ("SHA256SUMS".into(), 1024)] {
        i.server.set(key(NEW, &file), Reply::Stream(size));
        let out = run(i.update().args(["--to", NEW]), 1);
        assert!(
            out.to_string().contains(&format!("{file} is too large")),
            "{out}"
        );
        i.version(OLD);
    }
}

#[test]
fn expanded_limit() {
    let i = Install::managed();
    let mut data = archive(&program(NEW, ""), "");
    let mut gzip = GzEncoder::new(&mut data, Compression::fast());
    std::io::copy(
        &mut std::io::Read::take(std::io::repeat(0), 98 << 20),
        &mut gzip,
    )
    .unwrap();
    gzip.finish().unwrap();
    i.server.asset(NEW, &name(NEW), data);
    assert!(
        run(&mut i.update(), 1)
            .to_string()
            .contains("expanded native archive is too large")
    );
    i.version(OLD);
}
