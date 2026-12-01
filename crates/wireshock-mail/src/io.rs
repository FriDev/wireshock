//! Small runtime-agnostic buffered reader shared by the protocol clients.
//!
//! The clients keep the raw stream (so it can be handed back for a STARTTLS
//! upgrade) and a separate read-ahead buffer. Reads are done in 16 KiB
//! chunks; large literals are read straight into the destination vector in
//! 1 MiB steps, so a lying `{n}` header cannot make us pre-allocate `n` bytes.

use crate::{MailError, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const CHUNK: usize = 16 * 1024;
const LITERAL_STEP: usize = 1 << 20;

/// Maximum length of one protocol line (without literals). Gmail can send
/// very long `* SEARCH` lines, so this is generous.
pub(crate) const MAX_LINE: usize = 1024 * 1024;
/// Maximum size of a single literal / message we accept.
pub(crate) const MAX_LITERAL: usize = 48 * 1024 * 1024;

#[derive(Debug, Default)]
pub(crate) struct ReadBuf {
    buf: Vec<u8>,
    start: usize,
    end: usize,
}

impl ReadBuf {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Bytes already received but not yet consumed.
    pub(crate) fn pending(&self) -> usize {
        self.end - self.start
    }

    /// Wait until at least one unread byte is buffered. Cancel-safe: if the
    /// future is dropped while waiting, no data is lost.
    pub(crate) async fn wait_data<S: AsyncRead + Unpin>(&mut self, stream: &mut S) -> Result<()> {
        if self.pending() == 0 {
            self.fill(stream).await?;
        }
        Ok(())
    }

    async fn fill<S: AsyncRead + Unpin>(&mut self, stream: &mut S) -> Result<()> {
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
        } else if self.start > 0 && self.buf.len() - self.end < CHUNK {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
        }
        if self.buf.len() < self.end + CHUNK {
            self.buf.resize(self.end + CHUNK, 0);
        }
        let n = stream.read(&mut self.buf[self.end..]).await?;
        if n == 0 {
            return Err(MailError::Closed);
        }
        self.end += n;
        Ok(())
    }

    /// Append one line (including the trailing `\n`, if any) to `out`.
    pub(crate) async fn read_line<S: AsyncRead + Unpin>(
        &mut self,
        stream: &mut S,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let base = out.len();
        loop {
            let avail = &self.buf[self.start..self.end];
            if let Some(i) = avail.iter().position(|&b| b == b'\n') {
                if out.len() - base + i + 1 > MAX_LINE {
                    return Err(MailError::Protocol("line too long".into()));
                }
                out.extend_from_slice(&avail[..=i]);
                self.start += i + 1;
                return Ok(());
            }
            out.extend_from_slice(avail);
            self.start = self.end;
            if out.len() - base > MAX_LINE {
                return Err(MailError::Protocol("line too long".into()));
            }
            self.fill(stream).await?;
        }
    }

    /// Append exactly `n` bytes to `out`.
    pub(crate) async fn read_exact_into<S: AsyncRead + Unpin>(
        &mut self,
        stream: &mut S,
        n: usize,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if n > MAX_LITERAL {
            return Err(MailError::Protocol(format!("literal too large ({n} bytes)")));
        }
        let take = n.min(self.pending());
        out.extend_from_slice(&self.buf[self.start..self.start + take]);
        self.start += take;
        let mut rem = n - take;
        while rem > 0 {
            let step = rem.min(LITERAL_STEP);
            let old = out.len();
            out.resize(old + step, 0);
            match stream.read_exact(&mut out[old..]).await {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Err(MailError::Closed)
                }
                Err(e) => return Err(e.into()),
            }
            rem -= step;
        }
        Ok(())
    }
}

pub(crate) async fn write_all<S: AsyncWrite + Unpin>(stream: &mut S, data: &[u8]) -> Result<()> {
    stream.write_all(data).await?;
    stream.flush().await?;
    Ok(())
}

/// Strip a trailing CRLF / LF.
pub(crate) fn trim_eol(line: &[u8]) -> &[u8] {
    let mut l = line;
    if l.last() == Some(&b'\n') {
        l = &l[..l.len() - 1];
    }
    if l.last() == Some(&b'\r') {
        l = &l[..l.len() - 1];
    }
    l
}

/// Normalise line endings to CRLF (bare LF and bare CR become CRLF).
pub(crate) fn normalize_crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 32 + 2);
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        match b {
            b'\r' => {
                out.extend_from_slice(b"\r\n");
                if data.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
            }
            b'\n' => out.extend_from_slice(b"\r\n"),
            _ => out.push(b),
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf() {
        assert_eq!(normalize_crlf(b"a\nb\r\nc\rd"), b"a\r\nb\r\nc\r\nd");
        assert_eq!(normalize_crlf(b""), b"");
        assert_eq!(trim_eol(b"abc\r\n"), b"abc");
        assert_eq!(trim_eol(b"abc\n"), b"abc");
    }

    #[tokio::test]
    async fn lines_and_literals() {
        let (mut a, mut b) = tokio::io::duplex(64);
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let big2 = big.clone();
        let w = tokio::spawn(async move {
            b.write_all(b"first line\r\nsecond").await.unwrap();
            b.write_all(b" line\r\n").await.unwrap();
            b.write_all(&big2).await.unwrap();
            b.write_all(b"tail\r\n").await.unwrap();
        });
        let mut rb = ReadBuf::new();
        let mut l = Vec::new();
        rb.read_line(&mut a, &mut l).await.unwrap();
        assert_eq!(l, b"first line\r\n");
        l.clear();
        rb.read_line(&mut a, &mut l).await.unwrap();
        assert_eq!(l, b"second line\r\n");
        let mut lit = Vec::new();
        rb.read_exact_into(&mut a, big.len(), &mut lit).await.unwrap();
        assert_eq!(lit, big);
        l.clear();
        rb.read_line(&mut a, &mut l).await.unwrap();
        assert_eq!(l, b"tail\r\n");
        w.await.unwrap();
        l.clear();
        assert!(matches!(rb.read_line(&mut a, &mut l).await, Err(MailError::Closed)));
    }
}
