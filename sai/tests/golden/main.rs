mod client;
mod normalize;
mod replay;
mod seed;
mod skill;

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use self::{normalize::Names, replay::Replay, seed::SeedFile};
use libtest_mimic::{Arguments, Trial};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_sai");
const TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    #[serde(rename = "case")]
    id: String,
    scenario: String,
    actions: Vec<Action>,
    files: Vec<SeedFile>,
    seeds: Vec<seed::Sessions>,
    initial_seeds: usize,
    #[serde(default)]
    final_modes: BTreeMap<PathBuf, u32>,
    http: Vec<replay::Http>,
    ws: Vec<replay::Ws>,
}

#[derive(Deserialize)]
struct Action {
    args: Vec<String>,
    env: BTreeMap<String, String>,
    mcp: Option<Vec<McpStep>>,
    interrupt: Option<Value>,
    output: Output,
}

#[derive(Deserialize)]
struct McpStep {
    request: Value,
    seed: Option<usize>,
    switch: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
struct Output {
    stdout: String,
    stderr: String,
    exit: i32,
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn reader(pipe: impl Read + Send + 'static) -> Receiver<String> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => return,
                Ok(_) if send.send(line.clone()).is_err() => return,
                Ok(_) => (),
                Err(error) => panic!("read Sai output: {error}"),
            }
        }
    });
    receive
}

fn launch(action: &Action, home: &Path, names: &Names) -> Process {
    Process(
        Command::new(&names.binary)
            .current_dir(home)
            .env_clear()
            .env("HOME", home)
            .env("SAI_HOME", home.join("sai"))
            .env("PATH", home.join("bin"))
            .env("CI", "1")
            // The fixtures use plain loopback HTTP. Skip loading the host CA bundle.
            .env("SSL_CERT_DIR", home.join("empty-certs"))
            .env("TERM", "dumb")
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .envs(
                action
                    .env
                    .iter()
                    .map(|(key, value)| (key, names.expand(value))),
            )
            .args(action.args.iter().map(|arg| names.expand(arg)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start Sai"),
    )
}

fn run_process(
    mut child: Process,
    action: &Action,
    case: &Case,
    home: &Path,
    names: &Names,
    ready: &Receiver<()>,
) -> Output {
    let deadline = Instant::now() + TIMEOUT;
    let mut stdin = child.0.stdin.take().unwrap();
    let stdout = reader(child.0.stdout.take().unwrap());
    let stderr = reader(child.0.stderr.take().unwrap());
    let mut seen = String::new();
    let mut diagnostics = String::new();
    let receive = || stdout.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    if let Some(steps) = &action.mcp {
        for step in steps {
            if let Some(seed) = step.seed {
                case.seeds[seed].write(home, names);
            }
            if let Some(account) = &step.switch {
                let mut change = Command::new(BIN);
                let output = change
                    .env_clear()
                    .env("SAI_HOME", home.join("sai"))
                    .envs(
                        action
                            .env
                            .iter()
                            .map(|(key, value)| (key, names.expand(value))),
                    )
                    .args(["auth", "use", account])
                    .output()
                    .unwrap();
                assert!(output.status.success(), "switch fixture account");
            }
            let request = names.expand(&step.request.to_string());
            writeln!(stdin, "{request}").expect("send MCP request");
            stdin.flush().expect("flush MCP request");
            if step.request.get("id").is_some() {
                seen.push_str(&receive().expect("read MCP response"));
            }
        }
    }
    drop(stdin);
    if let Some(interrupt) = &action.interrupt {
        if let Some(lines) = interrupt.as_u64() {
            for _ in 0..lines {
                seen.push_str(&receive().expect("read watch snapshot"));
            }
        } else {
            ready
                .recv_timeout(TIMEOUT)
                .expect("wait for loopback request");
        }
        if case.scenario == "watch-reconnect" {
            // The second snapshot can arrive before the client notices the close.
            let mut disconnects = 0;
            while disconnects < 2 {
                let line = stderr
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("read second disconnect");
                if line.starts_with("Disconnected (") {
                    disconnects += 1;
                }
                diagnostics.push_str(&line);
            }
        }
        let sent = unsafe { libc::kill(child.0.id() as libc::pid_t, libc::SIGINT) };
        assert_eq!(sent, 0, "send SIGINT to Sai");
    }
    while let Ok(line) = receive() {
        seen.push_str(&line);
    }
    assert!(Instant::now() < deadline, "Sai did not exit");
    let exit = child
        .0
        .wait()
        .unwrap()
        .code()
        .expect("Sai exited on a signal");
    if case.id.starts_with("skill-") {
        seen = skill::stdout(&case.id, &seen, home);
    }
    diagnostics.extend(stderr);
    Output {
        stdout: names.output(&seen),
        stderr: names.output(&diagnostics),
        exit,
    }
}

fn replay(path: &Path, update: bool) {
    let mut fixture: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let case: Case = serde_json::from_value(fixture.clone()).unwrap();
    assert_eq!(path.file_stem().unwrap(), case.id.as_str());
    let home = tempfile::tempdir().unwrap();
    let (ready, request) = mpsc::channel();
    let server = Replay::bind();
    // Doctor infers install provenance from the executable's ancestors.
    let binary = if case.id.starts_with("doctor-") {
        let installed = home.path().join("installed/sai");
        fs::create_dir(installed.parent().unwrap()).unwrap();
        if fs::hard_link(BIN, &installed).is_err() {
            fs::copy(BIN, &installed).unwrap();
        }
        installed
    } else {
        PathBuf::from(BIN)
    };
    let names = Names::new(home.path(), binary, server.http(), server.ws());
    for entry in &case.files {
        entry.write(home.path(), &names);
    }
    for seed in &case.seeds[..case.initial_seeds] {
        seed.write(home.path(), &names);
    }
    let serving = server.serve(&case, &names, ready);
    let mut concurrent = None;
    if case.scenario == "concurrent-close" {
        concurrent = Some(launch(&case.actions[0], home.path(), &names));
        request
            .recv_timeout(TIMEOUT)
            .expect("first reservation reached Keeper");
    }
    let mut outputs = Vec::new();
    for (index, action) in case.actions.iter().enumerate() {
        if concurrent.is_some() && index == 0 {
            continue;
        }
        let output = run_process(
            launch(action, home.path(), &names),
            action,
            &case,
            home.path(),
            &names,
            &request,
        );
        outputs.push((index, output));
    }
    if let Some(first) = concurrent {
        serving.release_admission();
        outputs.push((
            0,
            run_process(
                first,
                &case.actions[0],
                &case,
                home.path(),
                &names,
                &request,
            ),
        ));
    }
    for (index, output) in outputs {
        if update {
            fixture["actions"][index]["output"] = serde_json::to_value(output).unwrap();
        } else {
            normalize::assert_output(index, &case.actions[index].output, &output);
        }
    }
    serving.check();
    for (path, expected) in &case.final_modes {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(home.path().join(path))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, *expected, "mode of {}", path.display());
    }
    if update {
        let content = serde_json::to_string_pretty(&fixture).unwrap();
        fs::write(path, format!("{content}\n")).unwrap();
    }
}

pub(super) fn run() {
    let argv: Vec<_> = std::env::args().collect();
    let program = Path::new(&argv[0]).file_name().unwrap().to_str().unwrap();
    if matches!(program, "codex" | "claude") {
        client::run(program, &argv[1..]);
        return;
    }

    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let filter = std::env::var("SAI_GOLDEN_CASE").unwrap_or_default();
    let update = std::env::var("SAI_GOLDEN_UPDATE").as_deref() == Ok("1");
    let mut cases: Vec<_> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && path
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .contains(&filter)
        })
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no golden cases match {filter:?}");
    let tests = cases
        .into_iter()
        .map(|path| {
            let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
            Trial::test(name, move || {
                replay(&path, update);
                Ok(())
            })
        })
        .collect();
    libtest_mimic::run(&Arguments::from_args(), tests).exit();
}
