// stree — Single-command static file server for local development. Serves a directory over HTTP.
//
// Copyright (c) 2026 S-Tech Solutions — https://stech-sol.com
// SPDX-License-Identifier: MIT
// https://github.com/s-tech-labs/stree · https://labs.stech-sol.com/tools/stree

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const VERSION: &str = "0.1.1";
const DESCRIPTION: &str =
    "Single-command static file server for local development. Serves a directory over HTTP.";

const HELP: &str = "\
Usage:
  stree [options]

Options:
  -p, --port <PORT>   Port to listen on, 0 picks a free port (default: 8080)
  -d, --dir <DIR>     Directory to serve (default: .)
  -b, --bind <ADDR>   Address to listen on; 0.0.0.0 shares on your LAN
                      (default: 127.0.0.1)
  -c, --cors          Enable CORS headers
  -q, --quiet         Suppress request logging
  -h, --help          Show this help and exit
  -V, --version       Show version and licence and exit

Examples:
  stree
  stree --port 3000 --dir ./public
  stree --port 8080 --cors
  stree --bind 0.0.0.0 --port 8000
  stree -p 0 -d ./site -q

Notes:
  Only GET, HEAD and OPTIONS are allowed, and no request can reach a file
  outside the served directory. With --bind 0.0.0.0 anyone on your network
  can read the files. Requests are logged to stderr. Press Ctrl+C to stop.

Exit status:
  0  Help or version shown (the server runs until stopped)
  1  The directory does not exist or the address could not be bound
  2  Usage error (bad option or argument)

Manual: https://labs.stech-sol.com/tools/stree
";

/// Longest request line or header line accepted, in bytes.
const MAX_LINE: usize = 8 * 1024;
/// Largest request head (request line plus headers) accepted, in bytes.
const MAX_HEAD: usize = 32 * 1024;
/// Most header lines accepted in one request.
const MAX_HEADERS: usize = 100;
/// Connections served at once; further connections get a 503.
const MAX_CONNECTIONS: usize = 256;
/// How long a client may take to send its request.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a single write to a stalled client may block.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

const ALLOWED_METHODS: &str = "GET, HEAD, OPTIONS";

/// The --version banner, built from VERSION and DESCRIPTION so it cannot drift.
/// It is also printed when the server starts.
fn version_text() -> String {
    format!(
        "==> S-Tech Labs / stree v{VERSION} <==

  Description:  {DESCRIPTION}
  Repo:         https://github.com/s-tech-labs/stree
  License:      MIT
  Copyright:    (c) 2026 S-Tech Solutions — https://stech-sol.com

  Part of S-Tech Labs — https://labs.stech-sol.com
"
    )
}

fn help_text() -> String {
    format!("stree v{VERSION} — {DESCRIPTION}\n\n{HELP}")
}

/// Prints help or version text. A closed pipe (`stree --help | head`) is not an error.
fn print_stdout(text: &str) {
    let mut out = io::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|_| out.flush());
}

/// Reports a usage error and exits with status 2.
fn usage_error(msg: &str) -> ! {
    eprintln!("stree: {msg}");
    eprintln!("Run 'stree --help' for usage.");
    std::process::exit(2);
}

#[derive(Debug, PartialEq)]
struct Config {
    port: u16,
    dir: String,
    bind: IpAddr,
    cors: bool,
    quiet: bool,
}

#[derive(Debug, PartialEq)]
enum Command {
    Help,
    Version,
    Serve(Config),
}

/// Parses the arguments that follow the program name.
fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut config = Config {
        port: 8080,
        dir: String::from("."),
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        cors: false,
        quiet: false,
    };

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut value = || {
            i += 1;
            args.get(i)
                .map(|s| s.as_str())
                .ok_or_else(|| format!("option '{arg}' requires a value"))
        };
        match arg {
            "-V" | "--version" => return Ok(Command::Version),
            "-h" | "--help" => return Ok(Command::Help),
            "-p" | "--port" => {
                let v = value()?;
                config.port = v.parse().map_err(|_| format!("invalid port '{v}'"))?;
            }
            "-d" | "--dir" => config.dir = value()?.to_string(),
            "-b" | "--bind" => {
                let v = value()?;
                config.bind = v.parse().map_err(|_| {
                    format!(
                        "invalid bind address '{v}' (expected an IP such as 127.0.0.1 or 0.0.0.0)"
                    )
                })?;
            }
            "-c" | "--cors" => config.cors = true,
            "-q" | "--quiet" => config.quiet = true,
            _ if arg.starts_with('-') => return Err(format!("unknown option '{arg}'")),
            _ => return Err(format!("unexpected argument '{arg}'")),
        }
        i += 1;
    }

    Ok(Command::Serve(config))
}

fn guess_mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" | "svgz" => "image/svg+xml",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "txt" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "yaml" | "yml" => "text/yaml; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// Decodes `%XX` escapes. Returns `None` for malformed escapes.
fn percent_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Encodes everything except RFC 3986 unreserved characters.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// An HTTP status code and its reason phrase.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Status(u16, &'static str);

const OK: Status = Status(200, "OK");
const NO_CONTENT: Status = Status(204, "No Content");
const MOVED: Status = Status(301, "Moved Permanently");
const BAD_REQUEST: Status = Status(400, "Bad Request");
const FORBIDDEN: Status = Status(403, "Forbidden");
const NOT_FOUND: Status = Status(404, "Not Found");
const METHOD_NOT_ALLOWED: Status = Status(405, "Method Not Allowed");
const REQUEST_TIMEOUT: Status = Status(408, "Request Timeout");
const URI_TOO_LONG: Status = Status(414, "URI Too Long");
const HEADERS_TOO_LARGE: Status = Status(431, "Request Header Fields Too Large");
const INTERNAL_ERROR: Status = Status(500, "Internal Server Error");
const UNAVAILABLE: Status = Status(503, "Service Unavailable");
const VERSION_NOT_SUPPORTED: Status = Status(505, "HTTP Version Not Supported");

#[derive(Debug, PartialEq)]
struct Request {
    method: String,
    target: String,
}

/// Reads one line of at most `limit` bytes. `Ok(None)` means the line was
/// too long.
fn read_line_limited<R: BufRead>(reader: &mut R, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    reader.take(limit as u64 + 1).read_until(b'\n', &mut line)?;
    if line.len() > limit {
        return Ok(None);
    }
    Ok(Some(line))
}

fn io_status(e: &io::Error) -> Status {
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => REQUEST_TIMEOUT,
        _ => BAD_REQUEST,
    }
}

/// Reads the request line and headers, enforcing the size limits. Headers
/// are read so that the connection can be closed cleanly, then discarded.
fn read_request<R: BufRead>(reader: &mut R) -> Result<Request, Status> {
    let line = read_line_limited(reader, MAX_LINE)
        .map_err(|e| io_status(&e))?
        .ok_or(URI_TOO_LONG)?;
    let line = std::str::from_utf8(&line).map_err(|_| BAD_REQUEST)?;
    let line = line.trim_end_matches(['\r', '\n']);
    let mut parts = line.split(' ');
    let (method, target, version) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(m), Some(t), Some(v), None) if !m.is_empty() && !t.is_empty() => (m, t, v),
        _ => return Err(BAD_REQUEST),
    };
    if !version.starts_with("HTTP/1.") {
        return Err(VERSION_NOT_SUPPORTED);
    }

    let mut head_size = line.len();
    let mut headers = 0;
    loop {
        let header = read_line_limited(reader, MAX_LINE)
            .map_err(|e| io_status(&e))?
            .ok_or(HEADERS_TOO_LARGE)?;
        if header.is_empty() {
            // The client closed the connection before finishing the request.
            return Err(BAD_REQUEST);
        }
        if header == b"\r\n" || header == b"\n" {
            break;
        }
        head_size += header.len();
        headers += 1;
        if head_size > MAX_HEAD || headers > MAX_HEADERS {
            return Err(HEADERS_TOO_LARGE);
        }
    }

    Ok(Request {
        method: method.to_string(),
        target: target.to_string(),
    })
}

/// A request path, decoded and split into safe segments.
#[derive(Debug, PartialEq)]
struct UrlPath {
    segments: Vec<String>,
    trailing_slash: bool,
}

impl UrlPath {
    /// The canonical URL for this path, with every segment re-encoded.
    fn href(&self, trailing_slash: bool) -> String {
        let mut href = String::from("/");
        href.push_str(
            &self
                .segments
                .iter()
                .map(|s| percent_encode(s))
                .collect::<Vec<_>>()
                .join("/"),
        );
        if trailing_slash && !self.segments.is_empty() {
            href.push('/');
        }
        href
    }

    fn display(&self) -> String {
        let mut path = format!("/{}", self.segments.join("/"));
        if !self.segments.is_empty() {
            path.push('/');
        }
        path
    }
}

/// Parses a request target such as `/docs/a%20b.html?v=1`. The query and
/// fragment are ignored. `..` segments, NUL bytes, control characters and
/// malformed escapes are rejected, so a path can never leave the served
/// directory by name.
fn parse_target(target: &str) -> Result<UrlPath, Status> {
    if !target.starts_with('/') || !target.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(BAD_REQUEST);
    }
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let decoded = percent_decode(path).ok_or(BAD_REQUEST)?;
    let decoded = String::from_utf8(decoded).map_err(|_| BAD_REQUEST)?;
    if decoded.chars().any(|c| c.is_control()) {
        return Err(BAD_REQUEST);
    }

    let mut segments = Vec::new();
    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(FORBIDDEN),
            _ if cfg!(windows) && seg.contains(['\\', ':']) => return Err(FORBIDDEN),
            _ => segments.push(seg.to_string()),
        }
    }
    Ok(UrlPath {
        segments,
        trailing_slash: decoded.ends_with('/'),
    })
}

/// A response body: nothing, some bytes, or a file streamed from disk.
enum Body {
    Empty,
    Bytes(Vec<u8>),
    File(fs::File, u64),
}

struct Response {
    status: Status,
    headers: Vec<(&'static str, String)>,
    body: Body,
}

impl Response {
    fn new(status: Status) -> Self {
        Response {
            status,
            headers: Vec::new(),
            body: Body::Empty,
        }
    }

    fn text(status: Status) -> Self {
        let mut r = Response::new(status);
        r.headers
            .push(("Content-Type", "text/plain; charset=utf-8".to_string()));
        r.body = Body::Bytes(format!("{} {}\n", status.0, status.1).into_bytes());
        r
    }

    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

struct Server {
    /// The served directory, canonicalised (absolute, no symlinks).
    root: PathBuf,
    cors: bool,
    quiet: bool,
}

impl Server {
    fn new(dir: &Path, cors: bool, quiet: bool) -> io::Result<Server> {
        let root = fs::canonicalize(dir)?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a directory",
            ));
        }
        Ok(Server { root, cors, quiet })
    }

    /// Maps URL segments to a canonical path inside the root. Symlinks are
    /// resolved first, so a link that points outside the root is refused.
    fn resolve(&self, segments: &[String]) -> Result<PathBuf, Status> {
        let mut path = self.root.clone();
        for seg in segments {
            path.push(seg);
        }
        let canonical = fs::canonicalize(&path).map_err(|e| match e.kind() {
            io::ErrorKind::PermissionDenied => FORBIDDEN,
            _ => NOT_FOUND,
        })?;
        if !canonical.starts_with(&self.root) {
            return Err(FORBIDDEN);
        }
        Ok(canonical)
    }

    fn respond(&self, req: &Request) -> Response {
        match req.method.as_str() {
            "GET" | "HEAD" => match parse_target(&req.target) {
                Ok(url) => self.get(&url),
                Err(status) => Response::text(status),
            },
            "OPTIONS" if self.cors => Response::new(NO_CONTENT)
                .header("Allow", ALLOWED_METHODS)
                .header("Access-Control-Max-Age", "86400"),
            "OPTIONS" => Response::new(NO_CONTENT).header("Allow", ALLOWED_METHODS),
            _ => Response::text(METHOD_NOT_ALLOWED).header("Allow", ALLOWED_METHODS),
        }
    }

    fn get(&self, url: &UrlPath) -> Response {
        let path = match self.resolve(&url.segments) {
            Ok(p) => p,
            Err(status) => return Response::text(status),
        };
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => return Response::text(NOT_FOUND),
        };

        if meta.is_dir() {
            if !url.trailing_slash && !url.segments.is_empty() {
                return Response::text(MOVED).header("Location", url.href(true));
            }
            if let Ok(index) = self.resolve_index(&path) {
                return serve_file(&index);
            }
            return self.listing(&path, url);
        }
        if meta.is_file() {
            return serve_file(&path);
        }
        // FIFOs, sockets and devices are never opened: reading them could block.
        Response::text(FORBIDDEN)
    }

    fn resolve_index(&self, dir: &Path) -> Result<PathBuf, Status> {
        let index = fs::canonicalize(dir.join("index.html")).map_err(|_| NOT_FOUND)?;
        if !index.starts_with(&self.root) || !index.is_file() {
            return Err(NOT_FOUND);
        }
        Ok(index)
    }

    fn listing(&self, dir: &Path, url: &UrlPath) -> Response {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => return Response::text(INTERNAL_ERROR),
        };
        let mut names: Vec<(String, bool)> = entries
            .filter_map(|e| e.ok())
            .map(|e| {
                let is_dir = e.path().is_dir();
                (e.file_name().to_string_lossy().into_owned(), is_dir)
            })
            .collect();
        names.sort();

        let title = html_escape(&format!("Directory listing: {}", url.display()));
        let mut items = Vec::new();
        if !url.segments.is_empty() {
            items.push("<li><a href=\"../\">../</a></li>".to_string());
        }
        for (name, is_dir) in names {
            let suffix = if is_dir { "/" } else { "" };
            items.push(format!(
                "<li><a href=\"{}{suffix}\">{}{suffix}</a></li>",
                percent_encode(&name),
                html_escape(&name)
            ));
        }
        let html = format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
             <style>body{{font-family:sans-serif;margin:2em}}a{{display:block;padding:2px 0}}</style>\
             </head><body><h1>{title}</h1><ul>\n{}\n</ul></body></html>\n",
            items.join("\n")
        );
        let mut r = Response::new(OK);
        r.headers
            .push(("Content-Type", "text/html; charset=utf-8".to_string()));
        r.headers.push((
            "Content-Security-Policy",
            "default-src 'none'; style-src 'unsafe-inline'".to_string(),
        ));
        r.body = Body::Bytes(html.into_bytes());
        r
    }

    fn handle(&self, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let peer = stream
            .peer_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "unknown".to_string());

        let request = {
            let mut reader = BufReader::new(&mut stream);
            // A connection that closes or idles without sending anything
            // (such as a browser's speculative pre-connect) gets no reply.
            if !matches!(reader.fill_buf(), Ok(b) if !b.is_empty()) {
                return;
            }
            read_request(&mut reader)
        };
        let (response, method, target) = match request {
            Ok(req) => (self.respond(&req), req.method, req.target),
            Err(status) => (Response::text(status), "-".to_string(), "-".to_string()),
        };
        let status = response.status;
        let head_only = method == "HEAD";
        let _ = self.write_response(&mut stream, response, head_only);
        finish(stream);

        if !self.quiet {
            eprintln!(
                "[{peer}] {} {} {}",
                method.escape_default(),
                target.escape_default(),
                status.0
            );
        }
    }

    fn write_response(
        &self,
        stream: &mut TcpStream,
        response: Response,
        head_only: bool,
    ) -> io::Result<()> {
        let length = match &response.body {
            Body::Empty => 0,
            Body::Bytes(b) => b.len() as u64,
            Body::File(_, len) => *len,
        };
        let mut head = format!("HTTP/1.1 {} {}\r\n", response.status.0, response.status.1);
        for (name, value) in &response.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!("Content-Length: {length}\r\n"));
        head.push_str("Connection: close\r\n");
        head.push_str("Cache-Control: no-cache\r\n");
        head.push_str("X-Content-Type-Options: nosniff\r\n");
        if self.cors {
            head.push_str("Access-Control-Allow-Origin: *\r\n");
            head.push_str(&format!(
                "Access-Control-Allow-Methods: {ALLOWED_METHODS}\r\n"
            ));
            head.push_str("Access-Control-Allow-Headers: *\r\n");
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;

        // HEAD gets the same headers, including Content-Length, but no body.
        if head_only {
            return stream.flush();
        }
        match response.body {
            Body::Empty => {}
            Body::Bytes(bytes) => stream.write_all(&bytes)?,
            Body::File(file, len) => {
                // Never send more than the advertised length, even if the file grows.
                io::copy(&mut file.take(len), stream)?;
            }
        }
        stream.flush()
    }
}

fn serve_file(path: &Path) -> Response {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Response::text(FORBIDDEN),
        Err(_) => return Response::text(NOT_FOUND),
    };
    let meta = match file.metadata() {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Response::text(FORBIDDEN),
        Err(_) => return Response::text(INTERNAL_ERROR),
    };
    let mut r = Response::new(OK);
    r.headers
        .push(("Content-Type", guess_mime_type(path).to_string()));
    r.body = Body::File(file, meta.len());
    r
}

/// Closes the connection gracefully: stop sending, then discard anything the
/// client still sends (such as an unread request body) for a short time, so
/// the close does not reset the connection before the client reads the reply.
fn finish(mut stream: TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut buf = [0u8; 4096];
    let mut drained = 0;
    while drained < 64 * 1024 {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}

/// Decrements the active-connection count when a handler finishes.
struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Accepts connections forever, one thread per connection.
fn serve(listener: TcpListener, server: Arc<Server>) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(s) => s,
            Err(_) => {
                // Usually out of file descriptors: back off instead of spinning.
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let Status(code, reason) = UNAVAILABLE;
            let _ = write!(
                stream,
                "HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let guard = ActiveGuard(Arc::clone(&active));
        let server = Arc::clone(&server);
        let _ = thread::Builder::new()
            .name("stree-conn".to_string())
            .spawn(move || {
                let _guard = guard;
                server.handle(stream);
            });
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let config = match parse_args(&args) {
        Ok(Command::Serve(c)) => c,
        Ok(Command::Help) => {
            print_stdout(&help_text());
            return;
        }
        Ok(Command::Version) => {
            print_stdout(&version_text());
            return;
        }
        Err(e) => usage_error(&e),
    };

    let server = match Server::new(Path::new(&config.dir), config.cors, config.quiet) {
        Ok(s) => s,
        Err(_) => {
            eprintln!(
                "Error: directory '{}' does not exist or is not a directory",
                config.dir
            );
            std::process::exit(1);
        }
    };

    let addr = SocketAddr::new(config.bind, config.port);
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Error: cannot bind to {}: {}", addr, e);
            std::process::exit(1);
        }
    };
    let local = listener.local_addr().unwrap_or(addr);

    print_stdout(&version_text());
    eprintln!("Serving {} on http://{}", server.root.display(), local);
    if config.bind.is_unspecified() {
        eprintln!(
            "Warning: listening on all interfaces; anyone on your network can read these files."
        );
    }
    if config.cors {
        eprintln!("CORS enabled");
    }
    eprintln!("Press Ctrl+C to stop.");

    serve(listener, Arc::new(server));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn config(list: &[&str]) -> Config {
        match parse_args(&args(list)) {
            Ok(Command::Serve(c)) => c,
            other => panic!("expected a config, got {other:?}"),
        }
    }

    #[test]
    fn version_constant_matches_manifest() {
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn defaults_are_local_only() {
        let c = config(&[]);
        assert_eq!(c.port, 8080);
        assert_eq!(c.dir, ".");
        assert_eq!(c.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(!c.cors);
        assert!(!c.quiet);
    }

    #[test]
    fn every_flag_long_and_short() {
        // stree --port 3000 --dir ./public
        let c = config(&["--port", "3000", "--dir", "./public"]);
        assert_eq!((c.port, c.dir.as_str()), (3000, "./public"));

        // stree --port 8080 --cors
        let c = config(&["--port", "8080", "--cors", "--quiet", "--bind", "0.0.0.0"]);
        assert!(c.cors && c.quiet);
        assert_eq!(c.bind, IpAddr::V4(Ipv4Addr::UNSPECIFIED));

        let c = config(&["-p", "9000", "-d", "site", "-c", "-q", "-b", "::1"]);
        assert_eq!((c.port, c.dir.as_str()), (9000, "site"));
        assert!(c.cors && c.quiet);
        assert_eq!(c.bind, "::1".parse::<IpAddr>().unwrap());

        assert_eq!(parse_args(&args(&["-V"])), Ok(Command::Version));
        assert_eq!(parse_args(&args(&["--version"])), Ok(Command::Version));
        assert_eq!(parse_args(&args(&["-h"])), Ok(Command::Help));
        assert_eq!(parse_args(&args(&["--help"])), Ok(Command::Help));
    }

    #[test]
    fn invalid_arguments() {
        for bad in [
            &["--port"][..],
            &["--port", "70000"],
            &["--port", "http"],
            &["--dir"],
            &["--bind", "localhost:80"],
            &["--bogus"],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn mime_types() {
        assert_eq!(
            guess_mime_type(Path::new("index.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            guess_mime_type(Path::new("style.CSS")),
            "text/css; charset=utf-8"
        );
        assert_eq!(
            guess_mime_type(Path::new("app.js")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(guess_mime_type(Path::new("data.json")), "application/json");
        assert_eq!(guess_mime_type(Path::new("image.png")), "image/png");
        assert_eq!(guess_mime_type(Path::new("mod.wasm")), "application/wasm");
        assert_eq!(
            guess_mime_type(Path::new("unknown.xyz")),
            "application/octet-stream"
        );
        assert_eq!(
            guess_mime_type(Path::new("Makefile")),
            "application/octet-stream"
        );
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("hello%20world").unwrap(), b"hello world");
        assert_eq!(percent_decode("caf%C3%A9").unwrap(), "café".as_bytes());
        assert_eq!(percent_decode("simple").unwrap(), b"simple");
        assert_eq!(percent_decode("").unwrap(), b"");
        assert_eq!(percent_decode("bad%2"), None);
        assert_eq!(percent_decode("bad%zz"), None);
    }

    #[test]
    fn encoding_and_escaping() {
        assert_eq!(percent_encode("a b&c.txt"), "a%20b%26c.txt");
        assert_eq!(
            html_escape("<a href=\"x\">'&'</a>"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }

    #[test]
    fn targets_are_normalised() {
        let url = parse_target("/docs/./a%20b.html?v=1#top").unwrap();
        assert_eq!(url.segments, vec!["docs", "a b.html"]);
        assert!(!url.trailing_slash);
        assert!(parse_target("/docs/").unwrap().trailing_slash);
        assert!(parse_target("/").unwrap().segments.is_empty());
    }

    #[test]
    fn traversal_and_junk_targets_are_rejected() {
        for bad in [
            "/../etc/passwd",
            "/a/../../x",
            "/%2e%2e/x",
            "/..%2fx",
            "/a/%2E%2E/%2E%2E/x",
        ] {
            assert_eq!(parse_target(bad), Err(FORBIDDEN), "{bad}");
        }
        for bad in [
            "etc/passwd",
            "http://example.com/",
            "/a%00b",
            "/%0d%0aX:1",
            "/bad%zz",
            "/%ff",
        ] {
            assert_eq!(parse_target(bad), Err(BAD_REQUEST), "{bad}");
        }
    }

    #[test]
    fn request_head_limits() {
        let ok = read_request(&mut "GET /a HTTP/1.1\r\nHost: x\r\n\r\n".as_bytes()).unwrap();
        assert_eq!(
            ok,
            Request {
                method: "GET".into(),
                target: "/a".into()
            }
        );

        let long_target = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_LINE));
        assert_eq!(read_request(&mut long_target.as_bytes()), Err(URI_TOO_LONG));

        let many = format!(
            "GET / HTTP/1.1\r\n{}\r\n",
            "X-A: b\r\n".repeat(MAX_HEADERS + 1)
        );
        assert_eq!(read_request(&mut many.as_bytes()), Err(HEADERS_TOO_LARGE));

        let huge = format!("GET / HTTP/1.1\r\nX-A: {}\r\n\r\n", "b".repeat(MAX_LINE));
        assert_eq!(read_request(&mut huge.as_bytes()), Err(HEADERS_TOO_LARGE));

        assert_eq!(
            read_request(&mut "GET / HTTP/1.1\r\n".as_bytes()),
            Err(BAD_REQUEST)
        );
        assert_eq!(
            read_request(&mut "GET /\r\n\r\n".as_bytes()),
            Err(BAD_REQUEST)
        );
        assert_eq!(
            read_request(&mut "GET / SPDY/3\r\n\r\n".as_bytes()),
            Err(VERSION_NOT_SUPPORTED)
        );
    }

    // ----- live server tests on 127.0.0.1 with an OS-assigned port -----

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = env::temp_dir().join(format!("stree-unit-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// site/ (served)          outside/secret.txt (must never be served)
    ///   index.html
    ///   style.css
    ///   café.txt
    ///   docs/guide.txt
    ///   docs/"<b>&.txt
    fn fixture() -> (TempDir, PathBuf) {
        let tmp = TempDir::new();
        let site = tmp.0.join("site");
        fs::create_dir_all(site.join("docs")).unwrap();
        fs::create_dir_all(tmp.0.join("outside")).unwrap();
        fs::write(site.join("index.html"), "<h1>home</h1>").unwrap();
        fs::write(site.join("style.css"), "body{}").unwrap();
        fs::write(site.join("café.txt"), "accent").unwrap();
        fs::write(site.join("docs/guide.txt"), "guide").unwrap();
        fs::write(site.join("docs/\"<b>&.txt"), "tricky").unwrap();
        fs::write(tmp.0.join("outside/secret.txt"), "TOP SECRET").unwrap();
        (tmp, site)
    }

    fn start(dir: &Path, cors: bool) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = Arc::new(Server::new(dir, cors, true).unwrap());
        thread::spawn(move || serve(listener, server));
        addr
    }

    struct Reply {
        status: u16,
        head: String,
        body: String,
    }

    impl Reply {
        fn header(&self, name: &str) -> Option<String> {
            let prefix = format!("{}: ", name.to_lowercase());
            self.head
                .lines()
                .find(|l| l.to_lowercase().starts_with(&prefix))
                .map(|l| l[prefix.len()..].to_string())
        }
    }

    fn raw(addr: SocketAddr, request: &str) -> Reply {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).unwrap();
        let text = String::from_utf8_lossy(&buf).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = head[9..12].parse().unwrap();
        Reply {
            status,
            head: head.to_string(),
            body: body.to_string(),
        }
    }

    fn get(addr: SocketAddr, target: &str) -> Reply {
        raw(
            addr,
            &format!("GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        )
    }

    #[test]
    fn serves_index_files_and_mime_types() {
        let (_tmp, site) = fixture();
        let addr = start(&site, false);

        let r = get(addr, "/");
        assert_eq!(r.status, 200);
        assert_eq!(r.body, "<h1>home</h1>");
        assert_eq!(
            r.header("Content-Type").unwrap(),
            "text/html; charset=utf-8"
        );
        assert_eq!(r.header("Content-Length").unwrap(), "13");

        let r = get(addr, "/style.css?v=2");
        assert_eq!((r.status, r.body.as_str()), (200, "body{}"));
        assert_eq!(r.header("Content-Type").unwrap(), "text/css; charset=utf-8");

        let r = get(addr, "/caf%C3%A9.txt");
        assert_eq!((r.status, r.body.as_str()), (200, "accent"));

        assert_eq!(get(addr, "/missing.txt").status, 404);
    }

    #[test]
    fn directory_listing_with_safe_links() {
        let (_tmp, site) = fixture();
        let addr = start(&site, false);

        let r = get(addr, "/docs");
        assert_eq!(r.status, 301);
        assert_eq!(r.header("Location").unwrap(), "/docs/");

        let r = get(addr, "/docs/");
        assert_eq!(r.status, 200);
        assert!(r.body.contains("<a href=\"../\">../</a>"));
        assert!(r.body.contains("<a href=\"guide.txt\">guide.txt</a>"));
        assert!(r
            .body
            .contains("<a href=\"%22%3Cb%3E%26.txt\">&quot;&lt;b&gt;&amp;.txt</a>"));
        assert!(!r.body.contains("<b>"));

        let r = get(addr, "/docs/guide.txt");
        assert_eq!((r.status, r.body.as_str()), (200, "guide"));
    }

    #[test]
    fn root_listing_when_there_is_no_index() {
        let (_tmp, site) = fixture();
        fs::remove_file(site.join("index.html")).unwrap();
        let addr = start(&site, false);
        let r = get(addr, "/");
        assert_eq!(r.status, 200);
        assert!(r.body.contains("<a href=\"docs/\">docs/</a>"));
        assert!(r.body.contains("<a href=\"style.css\">style.css</a>"));
        assert!(!r.body.contains("../"));
    }

    #[test]
    fn path_traversal_is_blocked() {
        let (_tmp, site) = fixture();
        let addr = start(&site, false);
        for target in [
            "/../outside/secret.txt",
            "/docs/../../outside/secret.txt",
            "/%2e%2e/outside/secret.txt",
            "/%2E%2E%2Foutside%2Fsecret.txt",
            "/..%5c..%5coutside%5csecret.txt",
        ] {
            let r = get(addr, target);
            assert!(
                r.status == 403 || r.status == 404,
                "{target} -> {}",
                r.status
            );
            assert!(!r.body.contains("TOP SECRET"), "{target} leaked");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_escape_the_root() {
        let (tmp, site) = fixture();
        std::os::unix::fs::symlink(tmp.0.join("outside/secret.txt"), site.join("leak.txt"))
            .unwrap();
        std::os::unix::fs::symlink(tmp.0.join("outside"), site.join("leakdir")).unwrap();
        std::os::unix::fs::symlink(site.join("style.css"), site.join("alias.css")).unwrap();
        let addr = start(&site, false);

        assert_eq!(get(addr, "/leak.txt").status, 403);
        assert_eq!(get(addr, "/leakdir/secret.txt").status, 403);
        assert_eq!(get(addr, "/leakdir/").status, 403);
        // Links that stay inside the root still work.
        assert_eq!(get(addr, "/alias.css").body, "body{}");
    }

    #[test]
    fn head_options_and_other_methods() {
        let (_tmp, site) = fixture();
        let addr = start(&site, false);

        let r = raw(addr, "HEAD /style.css HTTP/1.1\r\n\r\n");
        assert_eq!(r.status, 200);
        assert_eq!(r.header("Content-Length").unwrap(), "6");
        assert_eq!(r.body, "");

        let r = raw(addr, "OPTIONS / HTTP/1.1\r\n\r\n");
        assert_eq!(r.status, 204);
        assert_eq!(r.header("Allow").unwrap(), ALLOWED_METHODS);

        let r = raw(addr, "POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello");
        assert_eq!(r.status, 405);
        assert!(r.header("Access-Control-Allow-Origin").is_none());
    }

    #[test]
    fn cors_headers_when_enabled() {
        let (_tmp, site) = fixture();
        let addr = start(&site, true);

        let r = get(addr, "/style.css");
        assert_eq!(r.header("Access-Control-Allow-Origin").unwrap(), "*");

        let r = raw(
            addr,
            "OPTIONS /style.css HTTP/1.1\r\nOrigin: http://example.test\r\n\r\n",
        );
        assert_eq!(r.status, 204);
        assert_eq!(r.header("Access-Control-Allow-Origin").unwrap(), "*");
        assert_eq!(
            r.header("Access-Control-Allow-Methods").unwrap(),
            ALLOWED_METHODS
        );
    }

    #[test]
    fn oversized_requests_are_refused() {
        let (_tmp, site) = fixture();
        let addr = start(&site, false);
        let r = get(addr, &format!("/{}", "a".repeat(MAX_LINE + 10)));
        assert_eq!(r.status, 414);
        let r = raw(
            addr,
            &format!(
                "GET / HTTP/1.1\r\nX-Big: {}\r\n\r\n",
                "b".repeat(MAX_LINE + 10)
            ),
        );
        assert_eq!(r.status, 431);
    }

    #[test]
    fn a_stalled_client_does_not_block_others() {
        let (_tmp, site) = fixture();
        let addr = start(&site, false);
        // Connects and sends half a request, then waits.
        let mut slow = TcpStream::connect(addr).unwrap();
        slow.write_all(b"GET / HT").unwrap();
        let r = get(addr, "/style.css");
        assert_eq!(r.status, 200);
        drop(slow);
    }
}
