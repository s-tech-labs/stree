// Tests for stree: every website example and flag, help, version and exit status, end to end.
//
// Copyright (c) 2026 S-Tech Solutions — https://stech-sol.com
// SPDX-License-Identifier: MIT

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

const DESCRIPTION: &str =
    "Single-command static file server for local development. Serves a directory over HTTP.";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("stree-cli-{}-{n}", std::process::id()));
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

/// A `public/` folder with an index page and a stylesheet.
fn site() -> TempDir {
    let tmp = TempDir::new();
    let public = tmp.0.join("public");
    fs::create_dir(&public).unwrap();
    fs::write(public.join("index.html"), "<h1>hello</h1>").unwrap();
    fs::write(public.join("app.css"), "h1{color:red}").unwrap();
    tmp
}

/// A running `stree` process, stopped when dropped. Tests start it with
/// `--port 0` (the OS picks a free port) and read the address from the
/// startup messages on stderr.
struct Server {
    child: Child,
    addr: String,
    banner: Vec<String>,
    log: Receiver<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(cwd: &Path, args: &[&str]) -> Server {
    let mut child = Command::new(env!("CARGO_BIN_EXE_stree"))
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start stree");
    let stderr: ChildStderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut banner = Vec::new();
    loop {
        let line = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("stree did not start");
        banner.push(line.clone());
        if line.starts_with("Press Ctrl+C") {
            break;
        }
    }
    let serving = banner.iter().find(|l| l.starts_with("Serving ")).unwrap();
    let addr = serving.rsplit("http://").next().unwrap().to_string();
    Server {
        child,
        addr,
        banner,
        log: rx,
    }
}

fn get(server: &Server, target: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(&server.addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(s, "GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut buf = String::new();
    s.read_to_string(&mut buf).unwrap();
    let (head, body) = buf.split_once("\r\n\r\n").unwrap();
    (
        head[9..12].parse().unwrap(),
        head.to_string(),
        body.to_string(),
    )
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stree"))
        .args(args)
        .output()
        .expect("run stree")
}

#[test]
fn example_default_serves_current_directory_on_localhost() {
    // stree   (run inside the folder to serve; --port 0 avoids clashes in tests)
    let tmp = site();
    let server = start(&tmp.0.join("public"), &["--port", "0"]);
    assert!(server.addr.starts_with("127.0.0.1:"), "{}", server.addr);
    let (status, _, body) = get(&server, "/");
    assert_eq!((status, body.as_str()), (200, "<h1>hello</h1>"));

    // Requests are logged to stderr unless --quiet is given.
    let line = server.log.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(line.contains("GET / 200"), "{line}");
}

#[test]
fn example_port_and_dir() {
    // stree --port 3000 --dir ./public
    let tmp = site();
    let server = start(&tmp.0, &["--port", "0", "--dir", "./public", "--quiet"]);
    let (status, head, body) = get(&server, "/app.css");
    assert_eq!((status, body.as_str()), (200, "h1{color:red}"));
    assert!(head.contains("Content-Type: text/css; charset=utf-8"));
    assert!(!head.contains("Access-Control-Allow-Origin"));
    assert!(server.log.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn example_cors() {
    // stree --port 8080 --cors
    let tmp = site();
    let server = start(&tmp.0.join("public"), &["-p", "0", "-c", "-q"]);
    assert!(server.banner.iter().any(|l| l == "CORS enabled"));
    let (_, head, _) = get(&server, "/app.css");
    assert!(head.contains("Access-Control-Allow-Origin: *"));
}

#[test]
fn short_dir_and_bind_flags() {
    let tmp = site();
    let public = tmp.0.join("public");
    let server = start(
        Path::new("/"),
        &[
            "-p",
            "0",
            "-d",
            public.to_str().unwrap(),
            "-b",
            "127.0.0.1",
            "-q",
        ],
    );
    assert!(server.addr.starts_with("127.0.0.1:"));
    let (status, _, _) = get(&server, "/index.html");
    assert_eq!(status, 200);
}

#[test]
fn files_outside_the_directory_are_not_served() {
    let tmp = site();
    fs::write(tmp.0.join("secret.txt"), "TOP SECRET").unwrap();
    let server = start(&tmp.0, &["-p", "0", "-d", "public", "-q"]);
    let (status, _, body) = get(&server, "/../secret.txt");
    assert_eq!(status, 403);
    assert!(!body.contains("TOP SECRET"));
    let (status, _, _) = get(&server, "/%2e%2e/secret.txt");
    assert_eq!(status, 403);
}

#[test]
fn version_flag_prints_the_banner() {
    let expected = format!(
        "==> S-Tech Labs / stree v{} <==

  Description:  {DESCRIPTION}
  Repo:         https://github.com/s-tech-labs/stree
  License:      MIT
  Copyright:    (c) 2026 S-Tech Solutions — https://stech-sol.com

  Part of S-Tech Labs — https://labs.stech-sol.com
",
        env!("CARGO_PKG_VERSION")
    );
    for flag in ["--version", "-V"] {
        let out = run(&[flag]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
        assert!(out.stderr.is_empty());
    }
}

#[test]
fn help_flag_documents_every_option() {
    let out = run(&["--help"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(run(&["-h"]).stdout, out.stdout);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();

    let title = format!("stree v{} — {DESCRIPTION}\n\n", env!("CARGO_PKG_VERSION"));
    assert!(text.starts_with(&title), "{text}");
    for option in [
        "-p, --port <PORT>",
        "-d, --dir <DIR>",
        "-b, --bind <ADDR>",
        "-c, --cors",
        "-q, --quiet",
        "-h, --help",
        "-V, --version",
    ] {
        assert!(
            text.contains(&format!("\n  {option}  ")),
            "help is missing {option}"
        );
    }
    for example in [
        "stree",
        "stree --port 3000 --dir ./public",
        "stree --port 8080 --cors",
        "stree --bind 0.0.0.0 --port 8000",
    ] {
        assert!(
            text.contains(&format!("\n  {example}\n")),
            "help is missing {example}"
        );
    }

    // Sections appear once each, in the house order.
    let mut from = 0;
    for heading in [
        "\nUsage:\n",
        "\nOptions:\n",
        "\nExamples:\n",
        "\nExit status:\n",
    ] {
        assert_eq!(text.matches(heading).count(), 1, "{heading:?}");
        let at = text.find(heading).unwrap();
        assert!(at > from, "{heading:?} is out of order");
        from = at;
    }
    assert!(text.contains("\n  2  Usage error (bad option or argument)\n"));
    assert!(text.ends_with("\n\nManual: https://labs.stech-sol.com/tools/stree\n"));
    for line in text.lines().skip(1) {
        assert!(line.chars().count() <= 80, "line too long: {line}");
    }
}

#[test]
fn unknown_option_is_a_usage_error() {
    let out = run(&["--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "stree: unknown option '--bogus'\nRun 'stree --help' for usage.\n"
    );
}

#[test]
fn bad_arguments_exit_with_2() {
    for (args, message) in [
        (
            &["--port", "notaport"][..],
            "stree: invalid port 'notaport'\n",
        ),
        (&["--port"][..], "stree: option '--port' requires a value\n"),
        (
            &["--bind", "not-an-ip"][..],
            "stree: invalid bind address 'not-an-ip'",
        ),
        (&["public"][..], "stree: unexpected argument 'public'\n"),
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with(message), "{args:?}: {err}");
        assert!(
            err.ends_with("\nRun 'stree --help' for usage.\n"),
            "{args:?}: {err}"
        );
    }
}

#[test]
fn missing_directory_exits_with_1() {
    let tmp = TempDir::new();
    let missing = tmp.0.join("missing");
    let out = run(&["--port", "0", "--dir", missing.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not exist"));
}
