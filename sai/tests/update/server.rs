use super::*;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

pub fn name(version: &str) -> String {
    let os = if cfg!(target_os = "linux") {
        "unknown-linux-gnu"
    } else {
        "apple-darwin"
    };
    format!("sai-{version}-{}-{os}.tar.gz", std::env::consts::ARCH)
}

pub fn key(version: &str, file: &str) -> String {
    format!("/SaiDotFun/open-sai/releases/download/sai-cli/v{version}/{file}")
}

pub enum Reply {
    Bytes(Vec<u8>),
    Redirect(String),
    Stream(usize),
}

impl Reply {
    fn send(&self, mut stream: TcpStream) -> std::io::Result<()> {
        match self {
            Self::Bytes(data) => {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    data.len()
                )?;
                stream.write_all(data)
            }
            Self::Redirect(url) => write!(
                stream,
                "HTTP/1.1 302 Found\r\nConnection: close\r\nLocation: {url}\r\nContent-Length: 0\r\n\r\n"
            ),
            Self::Stream(size) => {
                write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")?;
                let chunk = vec![0; *size];
                for _ in 0..65 {
                    stream.write_all(&chunk)?;
                }
                Ok(())
            }
        }
    }
}

fn request(stream: &TcpStream) -> Option<(String, bool)> {
    let mut lines = BufReader::new(stream).lines();
    let line = lines.next()?.ok()?;
    let path = line
        .split_whitespace()
        .nth(1)?
        .split('?')
        .next()?
        .to_owned();
    let mut updater = !line.starts_with("GET / HTTP/");
    for header in lines {
        let header = header.ok()?;
        if header.is_empty() {
            return Some((path, updater));
        }
        updater |= crate::loopback::client_header(&header);
    }
    None
}

#[derive(Default)]
struct Routes {
    stopping: bool,
    files: HashMap<String, Reply>,
    reads: Vec<String>,
    pause: Option<(String, mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

pub struct Server {
    addr: SocketAddr,
    routes: Arc<Mutex<Routes>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Server {
    pub fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = Arc::new(Mutex::new(Routes::default()));
        let shared = routes.clone();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                if shared.lock().unwrap().stopping {
                    break;
                }
                let stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let Some((path, updater)) = request(&stream) else {
                    continue;
                };
                let mut r = shared.lock().unwrap();
                // Other local clients sometimes request / on newly opened ports.
                // Keep every release request and any root request from sai.
                if path != "/" || updater {
                    r.reads.push(path.clone());
                }
                if r.pause.as_ref().is_some_and(|p| p.0 == path) {
                    let (_, entered, resume) = r.pause.take().unwrap();
                    drop(r);
                    let _ = entered.send(());
                    let _ = resume.recv_timeout(Duration::from_secs(4));
                    r = shared.lock().unwrap();
                }
                // A size limit or a killed updater can close the connection early.
                if let Some(reply) = r.files.get(&path) {
                    let _ = reply.send(stream);
                } else {
                    let _ = write!(
                        &stream,
                        "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                    );
                }
            }
        });
        Self {
            addr,
            routes,
            worker: Some(worker),
        }
    }
    pub fn base(&self) -> String {
        format!("http://{}", self.addr)
    }
    pub fn pause(&self, path: String) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, rx) = mpsc::channel();
        let (tx, resume) = mpsc::channel();
        self.routes.lock().unwrap().pause = Some((path, entered, resume));
        (rx, tx)
    }
    pub fn reads(&self) -> Vec<String> {
        self.routes.lock().unwrap().reads.clone()
    }
    pub fn set(&self, path: String, reply: Reply) {
        self.routes.lock().unwrap().files.insert(path, reply);
    }
    pub fn asset(&self, version: &str, file: &str, data: Vec<u8>) {
        let sums = format!("{} *{file}\n", digest(&data));
        self.set(key(version, "SHA256SUMS"), Reply::Bytes(sums.into_bytes()));
        self.set(key(version, file), Reply::Bytes(data));
    }
    pub fn tags(&self, versions: &[&str]) {
        let mut r = self.routes.lock().unwrap();
        let releases: Vec<_> = versions
            .iter()
            .map(|v| {
                let folder = key(v, "");
                let assets: Vec<_> = r
                    .files
                    .keys()
                    .filter_map(|path| path.strip_prefix(&folder))
                    .map(|file| json!({"name":file,"state":"uploaded"}))
                    .collect();
                json!({"tag_name":format!("sai-cli/v{v}"),"assets":assets})
            })
            .collect();
        r.files.insert(
            "/repos/SaiDotFun/open-sai/releases".into(),
            Reply::Bytes(serde_json::to_vec(&releases).unwrap()),
        );
    }
    pub fn release(&self, version: &str, hook: &str) {
        self.asset(
            version,
            &name(version),
            archive(&program(version, hook), ""),
        );
        self.tags(&[version]);
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.routes.lock().unwrap().stopping = true;
        let _ = TcpStream::connect(self.addr);
        self.worker.take().unwrap().join().unwrap();
    }
}

#[test]
fn root_requests_are_attributed_to_the_updater() {
    use std::io::Read;

    let server = Server::start();
    for agent in ["unrelated", "sai-cli", "python-httpx/0.28.1", "sai-cli/1.0"] {
        let mut client = TcpStream::connect(server.addr).unwrap();
        write!(client, "GET / HTTP/1.1\r\nUser-Agent: {agent}\r\n\r\n").unwrap();
        client.read_to_end(&mut Vec::new()).unwrap();
    }
    assert_eq!(server.reads(), ["/", "/", "/"]);
}

#[test]
fn an_empty_connection_does_not_stop_the_release_server() {
    let i = Install::managed();
    drop(TcpStream::connect(i.server.addr).unwrap());
    assert_eq!(run(i.update().arg("--check"), 0)["updateAvailable"], true);
}

#[test]
fn redirect_and_missing_asset_connections_are_not_reusable() {
    use std::io::Read;

    let server = Server::start();
    server.set("/redirect".into(), Reply::Redirect("/missing".into()));
    for path in ["/redirect", "/missing"] {
        let mut client = TcpStream::connect(server.addr).unwrap();
        write!(client, "GET {path} HTTP/1.1\r\n\r\n").unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(
            response
                .lines()
                .any(|line| line.eq_ignore_ascii_case("connection: close")),
            "{response}"
        );
    }
}
