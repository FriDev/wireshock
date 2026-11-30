//! Scripted fake server for protocol transcript tests.
//!
//! A script is a list of steps replayed against the client over a
//! `tokio::io::duplex` pipe:
//! * `C(line)` — expect the client to send exactly this line (CRLF added).
//!   A trailing `*` in the expectation matches any suffix.
//! * `CB(bytes)` — expect exactly these raw bytes (e.g. literal payloads).
//! * `S(text)` — send these bytes to the client.
#![allow(dead_code)]

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

#[derive(Debug, Clone)]
pub enum Step {
    C(String),
    CB(Vec<u8>),
    S(Vec<u8>),
}

pub fn c(s: &str) -> Step {
    Step::C(s.to_string())
}
pub fn cb(b: &[u8]) -> Step {
    Step::CB(b.to_vec())
}
pub fn s(text: &str) -> Step {
    Step::S(text.as_bytes().to_vec())
}
pub fn sb(b: &[u8]) -> Step {
    Step::S(b.to_vec())
}

/// Create a connected pair: (client end, server future).
pub fn pair(script: Vec<Step>) -> (DuplexStream, impl std::future::Future<Output = ()>) {
    // Small buffer to exercise partial reads / backpressure.
    let (client, server) = tokio::io::duplex(1024);
    (client, run(server, script))
}

async fn read_line(srv: &mut DuplexStream) -> Vec<u8> {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match srv.read(&mut b).await {
            Ok(0) => break,
            Ok(_) => {
                line.push(b[0]);
                if b[0] == b'\n' {
                    break;
                }
            }
            Err(e) => panic!("server read error: {e}"),
        }
    }
    line
}

async fn run(mut srv: DuplexStream, script: Vec<Step>) {
    for (i, step) in script.into_iter().enumerate() {
        match step {
            Step::S(bytes) => {
                if srv.write_all(&bytes).await.is_err() {
                    panic!("step {i}: client went away before server could send {:?}", String::from_utf8_lossy(&bytes));
                }
            }
            Step::C(expected) => {
                let got = read_line(&mut srv).await;
                let got_s = String::from_utf8_lossy(&got).to_string();
                assert!(got_s.ends_with("\r\n"), "step {i}: expected {expected:?}, got {got_s:?} (no CRLF)");
                let got_line = &got_s[..got_s.len() - 2];
                let ok = match expected.strip_suffix('*') {
                    Some(prefix) => got_line.starts_with(prefix),
                    None => got_line == expected,
                };
                assert!(ok, "step {i}: expected client line {expected:?}, got {got_line:?}");
            }
            Step::CB(expected) => {
                let mut buf = vec![0u8; expected.len()];
                srv.read_exact(&mut buf).await.unwrap_or_else(|e| panic!("step {i}: {e}"));
                assert_eq!(
                    String::from_utf8_lossy(&buf),
                    String::from_utf8_lossy(&expected),
                    "step {i}: raw bytes mismatch"
                );
            }
        }
    }
    // Script done: drop -> client sees EOF on further reads.
}
