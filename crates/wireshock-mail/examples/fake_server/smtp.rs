//! Fake ESMTP submission server: accepts mail for anyone and files it into
//! the shared store (Sent for mail from the test user, INBOX for mail to it).

use crate::proto::{crlf, now_secs, rfc2822};
use crate::store::{Shared, PASS, USER};
use base64::Engine;
use std::io;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const MAX_MESSAGE: usize = 35_882_577;

pub async fn serve(stream: TcpStream, store: Shared, save_sent: bool) {
    let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    eprintln!("[smtp {peer}] connected");
    if let Err(e) = session(stream, store, save_sent, &peer).await {
        eprintln!("[smtp {peer}] error: {e}");
    }
    eprintln!("[smtp {peer}] disconnected");
}

fn b64(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(s.trim().as_bytes())
        .unwrap_or_default()
}

/// Extract the address from `FROM:<a@b> SIZE=10` / `TO:<a@b>`.
fn path_arg(rest: &str) -> Option<String> {
    let after = rest.split_once(':')?.1.trim();
    if let (Some(l), Some(r)) = (after.find('<'), after.find('>')) {
        return Some(after[l + 1..r].trim().to_string());
    }
    Some(after.split_whitespace().next().unwrap_or("").to_string())
}

async fn session(stream: TcpStream, store: Shared, save_sent: bool, peer: &str) -> io::Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut rd = BufReader::new(rd);
    wr.write_all(b"220 fake.local ESMTP WireShock fake SMTP ready\r\n").await?;
    let mut helo = String::from("unknown");
    let mut authed = false;
    let mut from: Option<String> = None;
    let mut rcpts: Vec<String> = Vec::new();

    // Read one line (without CRLF); None on EOF.
    async fn line(rd: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> io::Result<Option<String>> {
        let mut buf = Vec::new();
        if rd.read_until(b'\n', &mut buf).await? == 0 {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string()))
    }

    while let Some(cmd) = line(&mut rd).await? {
        let (verb, rest) = match cmd.split_once(' ') {
            Some((v, r)) => (v.to_ascii_uppercase(), r.trim().to_string()),
            None => (cmd.to_ascii_uppercase(), String::new()),
        };
        if verb == "AUTH" {
            eprintln!("[smtp {peer}] C: AUTH {} ****", rest.split_whitespace().next().unwrap_or(""));
        } else {
            eprintln!("[smtp {peer}] C: {}", cmd.chars().take(200).collect::<String>());
        }
        let reply: String = match verb.as_str() {
            "EHLO" => {
                helo = rest.clone();
                "250-fake.local Hello\r\n250-PIPELINING\r\n250-8BITMIME\r\n250-SIZE 35882577\r\n250-ENHANCEDSTATUSCODES\r\n250-AUTH PLAIN LOGIN\r\n250 SMTPUTF8\r\n".into()
            }
            "HELO" => {
                helo = rest.clone();
                "250 fake.local\r\n".into()
            }
            "AUTH" if authed => "503 5.5.1 Already authenticated\r\n".into(),
            "AUTH" => {
                let mut words = rest.split_whitespace();
                let mech = words.next().unwrap_or("").to_ascii_uppercase();
                let ir = words.next().map(str::to_string);
                let creds: Option<(String, String)> = match mech.as_str() {
                    "PLAIN" => {
                        let resp = match ir {
                            Some(r) => r,
                            None => {
                                wr.write_all(b"334 \r\n").await?;
                                line(&mut rd).await?.unwrap_or_default()
                            }
                        };
                        if resp.trim() == "*" {
                            None
                        } else {
                            let d = b64(&resp);
                            let p: Vec<&[u8]> = d.split(|&c| c == 0).collect();
                            (p.len() == 3).then(|| {
                                (String::from_utf8_lossy(p[1]).into_owned(), String::from_utf8_lossy(p[2]).into_owned())
                            })
                        }
                    }
                    "LOGIN" => {
                        let user = match ir {
                            Some(u) => u,
                            None => {
                                wr.write_all(b"334 VXNlcm5hbWU6\r\n").await?;
                                line(&mut rd).await?.unwrap_or_default()
                            }
                        };
                        wr.write_all(b"334 UGFzc3dvcmQ6\r\n").await?;
                        let pass = line(&mut rd).await?.unwrap_or_default();
                        Some((
                            String::from_utf8_lossy(&b64(&user)).into_owned(),
                            String::from_utf8_lossy(&b64(&pass)).into_owned(),
                        ))
                    }
                    _ => {
                        wr.write_all(b"504 5.5.4 Unrecognized authentication type\r\n").await?;
                        continue;
                    }
                };
                match creds {
                    Some((u, p)) if u.eq_ignore_ascii_case(USER) && p == PASS => {
                        authed = true;
                        "235 2.7.0 Authentication successful\r\n".into()
                    }
                    None if mech == "PLAIN" => "501 5.7.0 Authentication cancelled\r\n".into(),
                    _ => "535 5.7.8 Authentication credentials invalid\r\n".into(),
                }
            }
            "MAIL" => match path_arg(&rest) {
                Some(f) => {
                    if !authed {
                        eprintln!("[smtp {peer}] note: MAIL without AUTH (accepted)");
                    }
                    from = Some(f);
                    rcpts.clear();
                    "250 2.1.0 OK\r\n".into()
                }
                None => "501 5.5.4 Syntax: MAIL FROM:<address>\r\n".into(),
            },
            "RCPT" => {
                if from.is_none() {
                    "503 5.5.1 Need MAIL first\r\n".into()
                } else {
                    match path_arg(&rest) {
                        Some(r) if !r.is_empty() => {
                            rcpts.push(r);
                            "250 2.1.5 OK\r\n".into()
                        }
                        _ => "501 5.5.4 Syntax: RCPT TO:<address>\r\n".into(),
                    }
                }
            }
            "DATA" => {
                if from.is_none() {
                    "503 5.5.1 Need MAIL first\r\n".into()
                } else if rcpts.is_empty() {
                    "554 5.5.1 No valid recipients\r\n".into()
                } else {
                    wr.write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n").await?;
                    let mut data = Vec::new();
                    loop {
                        let mut buf = Vec::new();
                        if rd.read_until(b'\n', &mut buf).await? == 0 {
                            return Ok(());
                        }
                        let trimmed = buf.strip_suffix(b"\n").unwrap_or(&buf);
                        let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
                        if trimmed == b"." {
                            break;
                        }
                        let content = if trimmed.starts_with(b".") { &trimmed[1..] } else { trimmed };
                        if data.len() < MAX_MESSAGE + 1024 {
                            data.extend_from_slice(content);
                            data.extend_from_slice(b"\r\n");
                        }
                    }
                    let f = from.take().unwrap_or_default();
                    let to = std::mem::take(&mut rcpts);
                    if data.len() > MAX_MESSAGE {
                        "552 5.3.4 Message too big\r\n".into()
                    } else {
                        let id = deliver(&store, &f, &to, crlf(&data), &helo, save_sent);
                        eprintln!("[smtp {peer}] accepted message {id} from <{f}> to {to:?} ({} bytes)", data.len());
                        format!("250 2.0.0 OK queued as {id}\r\n")
                    }
                }
            }
            "RSET" => {
                from = None;
                rcpts.clear();
                "250 2.0.0 OK\r\n".into()
            }
            "NOOP" => "250 2.0.0 OK\r\n".into(),
            "VRFY" => "252 2.1.5 Cannot VRFY user\r\n".into(),
            "STARTTLS" => "454 4.7.0 TLS not available on the fake server\r\n".into(),
            "QUIT" => {
                wr.write_all(b"221 2.0.0 Bye\r\n").await?;
                return Ok(());
            }
            _ => "500 5.5.2 Command not recognized\r\n".into(),
        };
        wr.write_all(reply.as_bytes()).await?;
        wr.flush().await?;
    }
    Ok(())
}

/// File an accepted message; returns a queue id.
fn deliver(store: &Shared, from: &str, rcpts: &[String], raw: Vec<u8>, helo: &str, save_sent: bool) -> String {
    let now = now_secs();
    let mut st = store.lock().unwrap();
    let id = format!("FAKE{:08X}", st.modseq as u32 ^ (now as u32));
    if save_sent && from.eq_ignore_ascii_case(USER) {
        st.append("Sent", &["\\Seen".to_string()], now, raw.clone());
    }
    if rcpts.iter().any(|r| r.eq_ignore_ascii_case(USER)) {
        let mut inbound = format!("Received: from {helo} by fake.local with ESMTP id {id};\r\n\t{}\r\n", rfc2822(now)).into_bytes();
        inbound.extend_from_slice(&raw);
        st.append("INBOX", &[], now, inbound);
    }
    id
}
