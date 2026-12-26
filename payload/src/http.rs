//! HTTP for the page: a thread and one request a connection. A request is read whole before it is handled, up to
//! [`MAX_HEAD`] and [`MAX_BODY`] and for [`READ_WAIT`] at most: any device on the LAN can connect.
use crate::config::{MAX_BODY, MAX_CONNECTIONS, MAX_HEAD, MAX_REFUSED, READ_WAIT, RETRY_WAIT, WRITE_WAIT};
use std::io::{Error, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

pub struct Request {
    pub method: String,
    pub url: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub from: IpAddr,
    stream: TcpStream,
}

pub struct Response {
    pub code: u16,
    headers: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        get(&self.headers, name)
    }

    pub fn respond(mut self, res: &Response) {
        let _ = send(&mut self.stream, res, self.method != "HEAD");
    }
}

impl Response {
    pub fn new(code: u16, kind: &'static str, body: Vec<u8>) -> Response {
        Response { code, headers: vec![("Content-Type", kind)], body }
    }

    pub fn with(mut self, name: &'static str, value: &'static str) -> Response {
        self.headers.push((name, value));
        self
    }
}

fn get<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        _ => "Internal Server Error",
    }
}

fn send(to: &mut impl Write, res: &Response, body: bool) -> std::io::Result<()> {
    let mut out = format!("HTTP/1.1 {} {}\r\n", res.code, reason(res.code));
    for (n, v) in &res.headers {
        out += &format!("{n}: {v}\r\n");
    }
    out += &format!("Content-Length: {}\r\nConnection: close\r\n\r\n", res.body.len());
    let mut out = out.into_bytes();
    if body {
        out.extend(&res.body);
    }
    to.write_all(&out)
}

/// A connection read until `end`, however slowly the bytes come.
struct Until<'a> {
    stream: &'a TcpStream,
    end: Instant,
}

impl Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

/// Why a request is not handled: the answer's code and words; None: the connection closed, or nothing came.
type Refused = Option<(u16, String)>;

struct Parsed {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// One request, whole.
fn read(from: &mut impl Read) -> Result<Parsed, Refused> {
    let bad = |why: &str| Some((400, why.to_string()));
    let failed = |e: Error, begun: bool| match e.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock if begun => Some((408, "the request did not end".to_string())),
        _ => None,
    };
    let (mut got, mut chunk) = (Vec::new(), [0; 4096]);
    let end = loop {
        // The blank line can be split over two reads.
        let seen = got.len().saturating_sub(3);
        let n = match from.read(&mut chunk) {
            Ok(0) => return Err(None),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(failed(e, !got.is_empty())),
        };
        got.extend(&chunk[..n]);
        if let Some(at) = got[seen..].windows(4).position(|w| w == b"\r\n\r\n") {
            break seen + at;
        }
        if got.len() > MAX_HEAD {
            return Err(Some((431, format!("more than {MAX_HEAD} bytes of headers"))));
        }
    };
    let mut body = got.split_off(end + 4);
    let head = std::str::from_utf8(&got[..end]).map_err(|_| bad("the headers are not text"))?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(url), Some("HTTP/1.0" | "HTTP/1.1"), None) =
        (first.next(), first.next(), first.next(), first.next())
    else {
        return Err(bad("not an HTTP/1 request"));
    };
    let header = |l: &str| l.split_once(':').map(|(n, v)| (n.to_string(), v.trim().to_string()));
    let headers: Vec<_> = lines.map(header).collect::<Option<_>>().ok_or_else(|| bad("a header without a colon"))?;
    if get(&headers, "Transfer-Encoding").is_some() {
        return Err(Some((411, "a body needs a Content-Length".into())));
    }
    let digits = |l: &str| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit());
    let len = match get(&headers, "Content-Length") {
        None => 0,
        Some(l) if !digits(l) => return Err(bad("Content-Length is not a number")),
        // One past usize is too large as well.
        Some(l) => l.parse().unwrap_or(usize::MAX),
    };
    if len > MAX_BODY {
        return Err(Some((413, format!("more than {MAX_BODY} bytes"))));
    }
    body.truncate(len);
    let left = (len - body.len()) as u64;
    let read = from.take(left).read_to_end(&mut body).map_err(|e| failed(e, true))?;
    if (read as u64) < left {
        return Err(None);
    }
    Ok(Parsed { method: method.into(), url: url.into(), headers, body })
}

fn serve_one(mut stream: TcpStream, from: IpAddr, handle: fn(Request)) {
    let _ = stream.set_write_timeout(Some(WRITE_WAIT));
    let mut until = Until { stream: &stream, end: Instant::now() + READ_WAIT };
    match read(&mut until) {
        Ok(Parsed { method, url, headers, body }) => handle(Request { method, url, headers, body, from, stream }),
        Err(None) => {}
        Err(Some((code, why))) => {
            let json = serde_json::json!({ "error": why }).to_string();
            let res = Response::new(code, "application/json", json.into_bytes()).with("Cache-Control", "no-store");
            let _ = send(&mut stream, &res, true);
            let _ = stream.shutdown(Shutdown::Write);
            // Closed with bytes unread, the connection is reset and the answer can be lost.
            let until = Until { stream: &stream, end: Instant::now() + READ_WAIT };
            let _ = std::io::copy(&mut until.take(MAX_REFUSED), &mut std::io::sink());
        }
    }
}

/// Every request on `listener` to `handle`. Other devices have [`MAX_CONNECTIONS`] at a time between them; the PS5
/// itself always gets in.
pub fn serve(listener: &TcpListener, handle: fn(Request)) -> ! {
    static OTHERS: AtomicUsize = AtomicUsize::new(0);
    struct Place;
    impl Drop for Place {
        fn drop(&mut self) {
            OTHERS.fetch_sub(1, Ordering::Relaxed);
        }
    }
    loop {
        let Ok((stream, addr)) = listener.accept() else {
            std::thread::sleep(RETRY_WAIT);
            continue;
        };
        let from = addr.ip();
        let place = (!from.is_loopback()).then(|| {
            let before = OTHERS.fetch_add(1, Ordering::Relaxed);
            (Place, before < MAX_CONNECTIONS)
        });
        if matches!(place, Some((_, false))) {
            continue;
        }
        let _ = std::thread::Builder::new().spawn(move || {
            let _place = place;
            serve_one(stream, from, handle);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection that gives its bytes a few at a time, then stalls.
    struct Slow<'a>(&'a [u8], usize);

    impl Read for Slow<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Err(ErrorKind::WouldBlock.into());
            }
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    fn code(request: &[u8]) -> Option<u16> {
        read(&mut Slow(request, 4096)).err().expect("refused").map(|(code, _)| code)
    }

    #[test]
    fn a_request_in_pieces() {
        for step in [1, 3, 7, 4096] {
            let r = read(&mut Slow(b"POST /a?b=c HTTP/1.1\r\nhost: x:1\r\nContent-Length: 4\r\n\r\n{}\r\nmore", step));
            let r = r.unwrap_or_else(|e| panic!("{step}: {e:?}"));
            assert_eq!((&*r.method, &*r.url, &r.body[..]), ("POST", "/a?b=c", &b"{}\r\n"[..]), "{step}");
            assert_eq!(get(&r.headers, "Host"), Some("x:1"));
        }
    }

    #[test]
    fn requests_not_read_to_their_end() {
        let post = |headers: &str| code(format!("POST / HTTP/1.1\r\n{headers}\r\n").as_bytes());
        for len in ["65537", "18446744073709551615", "99999999999999999999999"] {
            assert_eq!(post(&format!("Content-Length: {len}\r\n")), Some(413), "{len}");
        }
        assert_eq!(post("Content-Length: 2000\r\n"), Some(408), "a body that does not come");
        assert_eq!(post("Content-Length: -1\r\n"), Some(400));
        assert_eq!(post("Transfer-Encoding: chunked\r\n"), Some(411));
        assert_eq!(post("no colon\r\n"), Some(400));
        assert_eq!(code(b"nonsense\r\n\r\n"), Some(400));
        assert_eq!(code(b"GET / HTTP/1.1\r\n"), Some(408));
        assert_eq!(code(&[b'x'; 2 * MAX_HEAD]), Some(431), "headers without an end");
        assert_eq!(code(b""), None, "a connection made ahead gets no answer");
    }
}
