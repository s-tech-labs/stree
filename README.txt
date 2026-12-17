stree 0.1.1
Single-command static file server for local development. Serves a directory
over HTTP.

A zero-configuration static file server that serves a directory over HTTP.
Perfect for local development, previewing static sites, or sharing files on a
LAN with --bind 0.0.0.0. Sets correct MIME types based on file extensions,
supports CORS headers, and shows a directory listing for any folder without an
index.html. Single binary, no configuration files needed.

  Version:   0.1.1
  Language:  Rust
  Platform:  Linux x86-64 (static binary)
  Licence:   MIT
  Manual:    https://labs.stech-sol.com/tools/stree
  Source:    https://github.com/s-tech-labs/stree

FEATURES
  - Serves static files with correct MIME types
  - CORS header support for cross-origin requests
  - Custom port and directory configuration
  - Directory listings for folders without an index.html
  - Single binary, no config files needed

INSTALL
  curl -LO https://labs.stech-sol.com/downloads/stree/0.1.1/stree_linux_amd64
  chmod +x stree_linux_amd64
  sudo mv stree_linux_amd64 /usr/local/bin/stree

  Check the download against the published SHA-256 checksums:
    curl -LO https://labs.stech-sol.com/downloads/stree/0.1.1/stree_0.1.1_checksums.txt
    sha256sum --check --ignore-missing stree_0.1.1_checksums.txt

USAGE
  stree v0.1.1 — Single-command static file server for local development. Serves a directory over HTTP.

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

REQUIREMENTS
  - None for the binary. Building needs a stable Rust toolchain with Cargo.
  - Dependencies: Zero external dependencies -- uses std::net, std::fs,
    std::thread

BUILD FROM SOURCE
  git clone https://github.com/s-tech-labs/stree.git
  cd stree
  cargo build --release --locked
  ./target/release/stree --version

TEST
  cargo test --locked

LICENCE
  MIT. Copyright (c) 2026 S-Tech Solutions. See LICENSE.

---
Part of S-Tech Labs (https://labs.stech-sol.com), the open source side of
S-Tech Solutions (https://stech-sol.com). For work bigger than a small tool,
Corporate IO (https://corporate-io.com) is S-Tech's custom software house.
