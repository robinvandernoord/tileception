//! Just enough HTTP/1.1 for the relay, over plain sockets, so that every
//! read and write has a deadline: a client that sends slowly, or not at
//! all, is cut off instead of holding a thread. One request per connection.

use std::{
    io::{self, Read as _, Write as _},
    net::{Shutdown, TcpStream},
    time::{Duration, Instant},
};

const MAX_HEAD: usize = 16 * 1024;

/// A request's first line and headers.
#[derive(Debug)]
pub struct Head {
    pub method: String,
    /// The path, without a query.
    pub path: String,
    headers: Vec<(String, String)>,
}

impl Head {
    /// The last header of this name: with several, the one written last,
    /// which for a forwarding header is the proxy's own.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().rev().find(|(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    /// Nothing arrived in time, or the connection broke.
    Slow,
    TooLarge,
    Malformed,
    /// A body without `Content-Length` or chunks.
    LengthRequired,
}

/// Reads at most `buffer`, waiting no longer than until `deadline`.
fn read_some(stream: &mut TcpStream, buffer: &mut [u8], deadline: Instant) -> Result<usize, Refused> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
        return Err(Refused::Slow);
    }
    match stream.read(buffer) {
        Ok(0) | Err(_) => Err(Refused::Slow),
        Ok(read) => Ok(read),
    }
}

/// Reads the head. What arrived after it, the start of the body, comes
/// back with it.
pub fn read_head(stream: &mut TcpStream, deadline: Instant) -> Result<(Head, Vec<u8>), Refused> {
    let mut received = Vec::new();
    let end = loop {
        if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if received.len() > MAX_HEAD {
            return Err(Refused::TooLarge);
        }
        let mut buffer = [0; 2048];
        let read = read_some(stream, &mut buffer, deadline)?;
        received.extend_from_slice(&buffer[..read]);
    };
    let rest = received.split_off(end + 4);
    let text = std::str::from_utf8(&received[..end]).map_err(|_| Refused::Malformed)?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some(version), None) = (first.next(), first.next(), first.next(), first.next())
    else {
        return Err(Refused::Malformed);
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(Refused::Malformed);
    }
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Refused::Malformed)?;
        headers.push((name.trim().to_string(), value.trim().to_string()));
    }
    let path = target.split(['?', '#']).next().unwrap_or_default().to_string();
    Ok((Head { method: method.to_string(), path, headers }, rest))
}

/// Reads the body, of at most `max` bytes, by `deadline`. `rest` is what
/// came with the head.
pub fn read_body(
    stream: &mut TcpStream,
    head: &Head,
    rest: Vec<u8>,
    max: usize,
    deadline: Instant,
) -> Result<Vec<u8>, Refused> {
    let chunked =
        head.header("Transfer-Encoding").is_some_and(|coding| coding.to_ascii_lowercase().contains("chunked"));
    let length = match head.header("Content-Length") {
        Some(length) => Some(length.parse::<usize>().map_err(|_| Refused::Malformed)?),
        None => None,
    };
    if !chunked && length.is_none() {
        return Err(Refused::LengthRequired);
    }
    if length.is_some_and(|length| length > max) {
        return Err(Refused::TooLarge);
    }
    if head.header("Expect").is_some_and(|expect| expect.eq_ignore_ascii_case("100-continue")) {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    let mut source = Source { stream, buffered: rest, deadline };
    if !chunked {
        return source.take(length.unwrap_or_default());
    }
    let mut body = Vec::new();
    loop {
        let line = source.line()?;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| Refused::Malformed)?;
        if size == 0 {
            return Ok(body);
        }
        if size > max.saturating_sub(body.len()) {
            return Err(Refused::TooLarge);
        }
        body.extend(source.take(size)?);
        if !source.line()?.is_empty() {
            return Err(Refused::Malformed);
        }
    }
}

struct Source<'a> {
    stream: &'a mut TcpStream,
    buffered: Vec<u8>,
    deadline: Instant,
}

impl Source<'_> {
    fn fill(&mut self) -> Result<(), Refused> {
        let mut buffer = [0; 16 * 1024];
        let read = read_some(self.stream, &mut buffer, self.deadline)?;
        self.buffered.extend_from_slice(&buffer[..read]);
        Ok(())
    }

    fn take(&mut self, length: usize) -> Result<Vec<u8>, Refused> {
        while self.buffered.len() < length {
            self.fill()?;
        }
        let rest = self.buffered.split_off(length);
        Ok(std::mem::replace(&mut self.buffered, rest))
    }

    /// A short line, without its line break.
    fn line(&mut self) -> Result<String, Refused> {
        loop {
            if let Some(end) = self.buffered.windows(2).position(|window| window == b"\r\n") {
                let line = self.take(end + 2)?;
                return String::from_utf8(line[..end].to_vec()).map_err(|_| Refused::Malformed);
            }
            if self.buffered.len() > 256 {
                return Err(Refused::Malformed);
            }
            self.fill()?;
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        507 => "Insufficient Storage",
        _ => "Error",
    }
}

/// Writes one response and closes the connection, giving up at `deadline`.
/// `body` is left out for a HEAD request.
pub fn respond(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(&str, String)],
    body: &[u8],
    with_body: bool,
    deadline: Instant,
) -> io::Result<()> {
    let mut head =
        format!("HTTP/1.1 {status} {}\r\nConnection: close\r\nContent-Length: {}\r\n", reason(status), body.len());
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if with_body {
        out.extend_from_slice(body);
    }
    let mut written = 0;
    while written < out.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_write_timeout(Some(left))?;
        match stream.write(&out[written..])? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            sent => written += sent,
        }
    }
    // What the client is still sending is let through for a moment, so
    // that it reads the answer instead of a broken connection.
    let _ = stream.shutdown(Shutdown::Write);
    let linger = Instant::now() + Duration::from_secs(1);
    let mut buffer = [0; 16 * 1024];
    let mut drained = 0;
    while drained < 1024 * 1024 {
        match read_some(stream, &mut buffer, linger) {
            Ok(read) => drained += read,
            Err(_) => break,
        }
    }
    Ok(())
}
