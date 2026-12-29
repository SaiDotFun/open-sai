//! Host services sometimes send GET / to freshly bound ports. Peek so the
//! fixture still sees the entire request, including a WebSocket upgrade at /.
use std::{
    io,
    net::{TcpListener, TcpStream},
    time::{Duration, Instant},
};

pub fn client_header(line: &str) -> bool {
    let Some((name, value)) = line.split_once(':') else {
        return false;
    };
    // Keeper uses the httpx compatibility user agent. Release and skill
    // downloads identify themselves as sai-cli, sometimes with a version.
    name.eq_ignore_ascii_case("upgrade")
        || (name.eq_ignore_ascii_case("user-agent")
            && (value.trim().starts_with("python-httpx/") || value.trim().starts_with("sai-cli")))
}

const ROOT: &[u8] = b"GET / HTTP/";
const LIMIT: usize = 8192;

// None means a split header. Pass unfamiliar or oversized input to the
// fixture's normal assertions instead of discarding it.
fn probe(bytes: &[u8]) -> Option<bool> {
    if bytes.is_empty() {
        return Some(true);
    }
    if bytes.len() < ROOT.len() && ROOT.starts_with(bytes) {
        return None;
    }
    if !bytes.starts_with(ROOT) {
        return Some(false);
    }
    let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
        return (bytes.len() == LIMIT).then_some(false);
    };
    Some(std::str::from_utf8(&bytes[..end]).is_ok_and(|head| !head.lines().any(client_header)))
}

// Some test binaries only use the blocking or the async listener.
#[allow(dead_code)]
pub fn accept(listener: &TcpListener) -> io::Result<TcpStream> {
    loop {
        let (stream, _) = listener.accept()?;
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let start = Instant::now();
        let mut buf = [0; LIMIT];
        loop {
            let n = stream.peek(&mut buf)?;
            match probe(&buf[..n]) {
                Some(true) => break,
                Some(false) => {
                    stream.set_read_timeout(None)?;
                    return Ok(stream);
                }
                None if start.elapsed() < Duration::from_secs(3) => std::thread::yield_now(),
                None => return Ok(stream),
            }
        }
    }
}

#[allow(dead_code)]
pub async fn accept_async(listener: &tokio::net::TcpListener) -> tokio::net::TcpStream {
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let start = Instant::now();
        let mut buf = [0; LIMIT];
        loop {
            let n = stream.peek(&mut buf).await.unwrap();
            match probe(&buf[..n]) {
                Some(true) => break,
                Some(false) => return stream,
                None if start.elapsed() < Duration::from_secs(3) => tokio::task::yield_now().await,
                None => return stream,
            }
        }
    }
}
