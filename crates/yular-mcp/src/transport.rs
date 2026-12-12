//! The stdio framing of MCP: one JSON-RPC message per line.
//!
//! The specification says messages are separated by newlines and contain no
//! embedded newlines, so a message is exactly one line. Everything here works
//! on any [`AsyncRead`]/[`AsyncWrite`], which lets the client be tested over
//! in-memory pipes as well as a real process's stdin and stdout.

use std::collections::VecDeque;
use std::io;
use std::sync::Mutex;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::text::{single_line, truncate_chars};

/// How many bytes of an over-long line are kept at each end, so the request
/// id can usually still be found in it (see [`Line::TooLong`]).
const KEPT_END_BYTES: usize = 1024;

/// One line read from the peer, without its line ending.
#[derive(Debug)]
pub(crate) enum Line {
    /// A complete line within the size limit.
    Complete(Vec<u8>),
    /// A line over the size limit. Its middle was discarded while reading, so
    /// memory stays bounded; only its two ends are kept.
    TooLong {
        /// The full length of the line in bytes.
        len: usize,
        /// Its first bytes.
        head: Vec<u8>,
        /// Its last bytes.
        tail: Vec<u8>,
    },
}

/// Reads lines of at most a given size from a byte stream.
pub(crate) struct LineReader<R> {
    inner: BufReader<R>,
    max_line_bytes: usize,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    pub(crate) fn new(reader: R, max_line_bytes: usize) -> Self {
        Self {
            inner: BufReader::new(reader),
            max_line_bytes: max_line_bytes.max(1),
        }
    }

    /// The next line, or `None` at the end of the stream. A last line without
    /// a newline is still returned. A trailing `\r` is removed, so peers that
    /// write Windows line endings are understood too.
    pub(crate) async fn next_line(&mut self) -> io::Result<Option<Line>> {
        let mut line = Vec::new();
        // Set once the line has grown past the limit: total length, head, tail.
        let mut overflow: Option<(usize, Vec<u8>, Vec<u8>)> = None;
        loop {
            let available = self.inner.fill_buf().await?;
            if available.is_empty() {
                if line.is_empty() && overflow.is_none() {
                    return Ok(None);
                }
                break;
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let chunk_len = newline.unwrap_or(available.len());
            let chunk = &available[..chunk_len];
            match overflow.as_mut() {
                Some((len, _, tail)) => {
                    *len += chunk.len();
                    keep_last(tail, chunk);
                }
                None if line.len() + chunk.len() > self.max_line_bytes => {
                    let len = line.len() + chunk.len();
                    let mut head = line.clone();
                    head.extend_from_slice(&chunk[..chunk.len().min(KEPT_END_BYTES)]);
                    head.truncate(KEPT_END_BYTES);
                    let mut tail = std::mem::take(&mut line);
                    keep_last(&mut tail, chunk);
                    overflow = Some((len, head, tail));
                }
                None => line.extend_from_slice(chunk),
            }
            let consumed = chunk_len + usize::from(newline.is_some());
            self.inner.consume(consumed);
            if newline.is_some() {
                break;
            }
        }
        if let Some((len, head, tail)) = overflow {
            return Ok(Some(Line::TooLong { len, head, tail }));
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(Some(Line::Complete(line)))
    }
}

/// Appends `chunk` to `tail` and drops bytes from the front so that at most
/// [`KEPT_END_BYTES`] remain.
fn keep_last(tail: &mut Vec<u8>, chunk: &[u8]) {
    tail.extend_from_slice(chunk);
    if tail.len() > KEPT_END_BYTES {
        let excess = tail.len() - KEPT_END_BYTES;
        tail.drain(..excess);
    }
}

/// Writes one message as a single line. `serde_json` escapes every control
/// character inside strings and its compact form has no line breaks, so the
/// line can never contain an embedded newline.
pub(crate) async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(message).map_err(io::Error::other)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// The last few lines of what a server wrote outside the protocol: its
/// stderr, and any stdout lines that were not JSON-RPC messages. Shown to the
/// user when the server fails, because that is usually where it says why.
#[derive(Debug)]
pub(crate) struct Tail {
    lines: Mutex<VecDeque<String>>,
    capacity: usize,
}

/// The longest line kept in a [`Tail`], in characters.
const MAX_TAIL_LINE_CHARS: usize = 400;

impl Tail {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            lines: Mutex::new(VecDeque::new()),
            capacity: capacity.max(1),
        }
    }

    /// Remembers one line, made safe to print: control characters (such as
    /// terminal escape sequences) become spaces and long lines are cut.
    pub(crate) fn push(&self, line: &str) {
        let line = truncate_chars(single_line(line).trim_end(), MAX_TAIL_LINE_CHARS);
        if line.trim().is_empty() {
            return;
        }
        let mut lines = self.lock();
        if lines.len() == self.capacity {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// The remembered lines, oldest first.
    pub(crate) fn lines(&self) -> Vec<String> {
        self.lock().iter().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<String>> {
        // A poisoned lock still holds usable lines.
        self.lines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Reads a server's stderr until it closes, keeping the last lines in `tail`.
/// Reading continuously matters: a process whose stderr pipe fills up blocks
/// on its next write and would stop answering.
pub(crate) async fn drain_into_tail<R: AsyncRead + Unpin>(reader: R, tail: &Tail) {
    let mut lines = LineReader::new(reader, 64 * 1024);
    while let Ok(Some(line)) = lines.next_line().await {
        match line {
            Line::Complete(bytes) => tail.push(&String::from_utf8_lossy(&bytes)),
            Line::TooLong { head, .. } => tail.push(&String::from_utf8_lossy(&head)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    async fn read_all(input: &[u8], max: usize) -> Vec<Line> {
        let (mut writer, reader) = tokio::io::duplex(64);
        let input = input.to_vec();
        let feeder = tokio::spawn(async move {
            writer.write_all(&input).await.unwrap();
        });
        let mut lines = LineReader::new(reader, max);
        let mut out = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            out.push(line);
        }
        feeder.await.unwrap();
        out
    }

    #[tokio::test]
    async fn splits_on_newlines_and_drops_carriage_returns() {
        let lines = read_all(b"one\r\ntwo\n\nlast", 100).await;
        let texts: Vec<String> = lines
            .into_iter()
            .map(|line| match line {
                Line::Complete(bytes) => String::from_utf8(bytes).unwrap(),
                Line::TooLong { .. } => panic!("unexpected long line"),
            })
            .collect();
        assert_eq!(texts, ["one", "two", "", "last"]);
    }

    #[tokio::test]
    async fn an_over_long_line_keeps_only_its_ends_and_reading_goes_on() {
        let mut input = b"start".to_vec();
        input.extend(std::iter::repeat_n(b'x', 10_000));
        input.extend_from_slice(b"end\nnext\n");
        let lines = read_all(&input, 100).await;
        assert_eq!(lines.len(), 2);
        match &lines[0] {
            Line::TooLong { len, head, tail } => {
                assert_eq!(*len, 10_008);
                assert!(head.starts_with(b"start"));
                assert!(head.len() <= KEPT_END_BYTES);
                assert!(tail.ends_with(b"end"));
                assert!(tail.len() <= KEPT_END_BYTES);
            }
            Line::Complete(_) => panic!("the line should be too long"),
        }
        assert!(matches!(&lines[1], Line::Complete(bytes) if bytes == b"next"));
    }

    #[test]
    fn the_tail_keeps_the_last_lines_and_makes_them_printable() {
        let tail = Tail::new(2);
        tail.push("first");
        tail.push("  ");
        tail.push("second\u{1b}[0m");
        tail.push(&"z".repeat(1000));
        let lines = tail.lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "second [0m");
        assert_eq!(lines[1].chars().count(), MAX_TAIL_LINE_CHARS + 1);
    }
}
