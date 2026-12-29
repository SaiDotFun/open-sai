use std::{
    collections::{BTreeMap, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    thread,
};

use serde::Deserialize;
use serde_json::Value;
use tokio_tungstenite::tungstenite::{
    self, Message,
    handshake::server::{Request, Response},
};

use super::{Case, TIMEOUT};

use super::normalize::Names;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Http {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    request: Option<Value>,
    status: Option<u16>,
    #[serde(default)]
    response_headers: Vec<(String, String)>,
    #[serde(default)]
    response: String,
}

#[derive(Clone, Deserialize)]
pub(crate) struct Ws {
    path: String,
    steps: Vec<Frame>,
    protocol: Option<String>,
    redirect: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Frame {
    Receive(String),
    Send(String),
}

pub(crate) struct Replay {
    http: TcpListener,
    ws: TcpListener,
}

impl Replay {
    pub(crate) fn bind() -> Self {
        let bind = || TcpListener::bind("127.0.0.1:0").expect("listen on loopback");
        Self {
            http: bind(),
            ws: bind(),
        }
    }

    pub(crate) fn http(&self) -> String {
        self.http.local_addr().unwrap().to_string()
    }

    pub(crate) fn ws(&self) -> String {
        self.ws.local_addr().unwrap().to_string()
    }

    pub(crate) fn serve(self, case: &Case, names: &Names, ready: Sender<()>) -> Serving {
        let state = Arc::new(State {
            http: Mutex::new(case.http.clone()),
            ws: Mutex::new(case.ws.clone().into()),
            errors: Mutex::default(),
            ready,
            names: names.clone(),
            scenario: case.scenario.clone(),
            finish: AtomicBool::new(false),
            admission: (Mutex::new(false), Condvar::new()),
        });
        let listeners = vec![
            accept(self.http, state.clone(), http),
            accept(self.ws, state.clone(), websocket),
        ];
        Serving { state, listeners }
    }
}

struct State {
    http: Mutex<Vec<Http>>,
    ws: Mutex<VecDeque<Ws>>,
    errors: Mutex<Vec<String>>,
    ready: Sender<()>,
    names: Names,
    scenario: String,
    finish: AtomicBool,
    admission: (Mutex<bool>, Condvar),
}

type Listener = (SocketAddr, thread::JoinHandle<()>);

pub(crate) struct Serving {
    state: Arc<State>,
    listeners: Vec<Listener>,
}

impl Serving {
    pub(crate) fn release_admission(&self) {
        *self.state.admission.0.lock().unwrap() = true;
        self.state.admission.1.notify_all();
    }

    pub(crate) fn check(mut self) {
        self.stop();
        for (_, listener) in self.listeners.drain(..) {
            listener.join().unwrap();
        }
        let errors = self.state.errors.lock().unwrap();
        assert!(errors.is_empty(), "loopback fixture: {errors:?}");
        let http = self.state.http.lock().unwrap();
        let ws = self.state.ws.lock().unwrap();
        assert!(
            http.is_empty() && ws.is_empty(),
            "unconsumed loopback requests: {:?}, WebSocket connections: {}",
            http.iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            ws.len()
        );
    }

    fn stop(&self) {
        self.state.finish.store(true, Ordering::Release);
        // Wake blocking accept calls so all workers finish before we check errors.
        for (address, _) in &self.listeners {
            let _ = TcpStream::connect(address);
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept(
    listener: TcpListener,
    state: Arc<State>,
    handle: fn(TcpStream, &State) -> Result<(), String>,
) -> Listener {
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        thread::scope(|scope| {
            for stream in listener.incoming() {
                if state.finish.load(Ordering::Acquire) {
                    break;
                }
                let stream = stream.unwrap();
                let state = &state;
                scope.spawn(move || {
                    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
                    // Host port probes send GET / to both listeners. Every recorded
                    // request uses a path under <SCOPE>, including WebSocket upgrades.
                    let mut prefix = [0; 11];
                    if stream.peek(&mut prefix).is_ok() && &prefix == b"GET / HTTP/" {
                        return;
                    }
                    if let Err(error) = handle(stream, state) {
                        state.errors.lock().unwrap().push(error);
                    }
                });
            }
        });
    });
    (address, worker)
}

fn read_http(stream: &TcpStream) -> std::io::Result<(String, BTreeMap<String, String>, String)> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
        if let Some((key, value)) = header.split_once(':') {
            headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let size = headers
        .get("content-length")
        .and_then(|size| size.parse().ok())
        .unwrap_or(0);
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    let body = String::from_utf8(bytes).map_err(std::io::Error::other)?;
    Ok((line, headers, body))
}

fn http(mut stream: TcpStream, state: &State) -> Result<(), String> {
    let (line, headers, body) = read_http(&stream).map_err(|e| e.to_string())?;
    let mut request = line.split_whitespace();
    let Some((method, path)) = request.next().zip(request.next()) else {
        return Err(format!("invalid HTTP request: {line:?}"));
    };
    let path = normalize_path(&state.names, path);
    let payload: Option<Value> = serde_json::from_str(&state.names.request(&body)).ok();
    let entry = {
        let mut pending = state.http.lock().unwrap();
        let position = pending.iter().position(|entry| {
            entry.method == method
                && normalize_path(&state.names, &entry.path) == path
                && entry.request == payload
                && entry
                    .headers
                    .iter()
                    .all(|(key, value)| headers.get(&key.to_ascii_lowercase()) == Some(value))
        });
        let Some(position) = position else {
            let _ =
                stream.write_all(b"HTTP/1.0 500 Unexpected request\r\nContent-Length: 0\r\n\r\n");
            return Err(format!("unexpected HTTP request: {method} {path}"));
        };
        pending.remove(position)
    };
    if state.scenario == "concurrent-close" && body.contains("recordUserIntent") {
        let _ = state.ready.send(());
        let (lock, gate) = &state.admission;
        let _released = gate
            .wait_timeout_while(lock.lock().unwrap(), TIMEOUT, |ready| !*ready)
            .unwrap();
    }
    let Some(status) = entry.status else {
        if state.scenario == "interrupt-http" || state.scenario == "overview-interrupt-http" {
            let _ = state.ready.send(());
            let _ = stream.read(&mut [0]);
        }
        return Ok(());
    };
    write!(stream, "HTTP/1.0 {status} Fixture\r\n").map_err(|e| e.to_string())?;
    for (key, value) in entry.response_headers {
        write!(stream, "{key}: {}\r\n", state.names.expand(&value)).map_err(|e| e.to_string())?;
    }
    let mut body_out = state.names.expand(&entry.response);
    if let Some(intent) = Names::intent(&body) {
        body_out = body_out.replace("<INTENT>", intent);
    }
    write!(stream, "Content-Length: {}\r\n\r\n", body_out.len()).map_err(|e| e.to_string())?;
    let _ = stream.write_all(body_out.as_bytes());
    Ok(())
}

fn normalize_path(names: &Names, path: &str) -> String {
    // The old LCD fixture checked the presence of a cache nonce, not its value.
    names.request(path)
}

#[allow(clippy::result_large_err)]
fn websocket(stream: TcpStream, state: &State) -> Result<(), String> {
    let entry = state
        .ws
        .lock()
        .unwrap()
        .pop_front()
        .ok_or("unexpected WebSocket connection")?;
    let check_path = |request: &Request, mut response: Response| {
        if state
            .names
            .request(request.uri().path_and_query().unwrap().as_str())
            != state.names.request(&entry.path)
        {
            return Err(tungstenite::http::Response::builder()
                .status(404)
                .body(Some("unexpected WebSocket path".to_owned()))
                .unwrap());
        }
        if let Some(redirect) = &entry.redirect {
            return Err(tungstenite::http::Response::builder()
                .status(307)
                .header("Location", state.names.expand(redirect))
                .body(Some("Use another path".to_owned()))
                .unwrap());
        }
        if let Some(protocol) = entry
            .protocol
            .as_deref()
            .filter(|protocol| !protocol.is_empty())
        {
            response
                .headers_mut()
                .insert("Sec-WebSocket-Protocol", protocol.parse().unwrap());
        }
        Ok(response)
    };
    let mut socket = match tungstenite::accept_hdr(stream, check_path) {
        Ok(socket) => socket,
        Err(_) if entry.redirect.is_some() => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    for frame in entry.steps {
        match frame {
            Frame::Send(text) => {
                socket
                    .send(Message::Text(state.names.expand(&text).into()))
                    .map_err(|e| e.to_string())?;
            }
            Frame::Receive(expected) => {
                let actual = socket
                    .read()
                    .map_err(|e| e.to_string())?
                    .into_text()
                    .map_err(|e| e.to_string())?;
                let parse =
                    |frame: &str| serde_json::from_str::<Value>(frame).map_err(|e| e.to_string());
                if parse(&state.names.request(&actual))? != parse(&expected)? {
                    return Err("unexpected GraphQL WebSocket client frame".to_owned());
                }
            }
        }
    }
    match state.scenario.as_str() {
        "interrupt-handshake" | "interrupt-balance" | "interrupt-balance-close" => {
            let during_close = state.scenario == "interrupt-balance-close";
            if !during_close {
                let _ = state.ready.send(());
            }
            if let Message::Close(Some(frame)) = socket.read().map_err(|e| e.to_string())? {
                if u16::from(frame.code) != 1011 {
                    return Err(format!("unexpected WebSocket close code: {}", frame.code));
                }
                if during_close {
                    // Hold the close reply until SIGINT cancels the client's wait.
                    let _ = state.ready.send(());
                    let _ = socket.get_mut().read(&mut [0]);
                } else {
                    let _ = socket.flush();
                }
            } else {
                return Err("missing WebSocket close".to_owned());
            }
        }
        "doctor-ws-timeout" | "overview-balance-pings" | "watch-idle" | "ws-partial" => {
            let _ = socket.read();
        }
        _ => {
            let _ = socket.close(None);
        }
    }
    let _ = socket.get_ref().shutdown(Shutdown::Both);
    Ok(())
}
