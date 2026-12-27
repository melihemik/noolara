//! The client's side of a WebSocket, as much of it as the DevTools of a browser on the same computer
//! need: messages of text, one after the other.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;

const TEXT: u8 = 1;
const CLOSE: u8 = 8;
const FIRST_CONTROL: u8 = 8;

/// Say hello to `ws://127.0.0.1:1234/path`. What comes back can be read while others write.
pub(super) fn connect(url: &str) -> io::Result<(Writer<TcpStream>, Reader<BufReader<TcpStream>>)> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("{what}: {url}"));
    let (host, path) = url.strip_prefix("ws://").and_then(|rest| rest.split_once('/')).ok_or_else(|| invalid("not an address"))?;
    let mut stream = TcpStream::connect(host)?;
    stream.set_nodelay(true)?;
    // The key is only there to tell apart what caches have answered, and nobody is in between.
    let key = "bm9vbGFyYSBub29sYXJhIQ==";
    let upgrade = format!("Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13");
    stream.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n{upgrade}\r\n\r\n").as_bytes())?;
    let mut answer = BufReader::with_capacity(1 << 16, stream.try_clone()?);
    let mut line = String::new();
    answer.read_line(&mut line)?;
    if line.split_whitespace().nth(1) != Some("101") {
        return Err(invalid(&format!("{:?} is the answer of", line.trim_end())));
    }
    while !line.trim_end().is_empty() {
        line.clear();
        answer.read_line(&mut line)?;
    }
    Ok((Writer(stream), Reader(answer)))
}

pub(super) struct Writer<W>(W);

impl<W: Write> Writer<W> {
    pub fn write(&mut self, text: &str) -> io::Result<()> {
        // Clients have to say that they have masked the text; with zeros it stays the same.
        const IS_MASKED: u8 = 0x80;
        let mut frame = vec![0x80 | TEXT];
        match text.len() {
            length @ ..=125 => frame.push(IS_MASKED | length as u8),
            length @ ..=0xffff => {
                frame.push(IS_MASKED | 126);
                frame.extend((length as u16).to_be_bytes());
            }
            length => {
                frame.push(IS_MASKED | 127);
                frame.extend((length as u64).to_be_bytes());
            }
        }
        frame.extend([0; 4]);
        frame.extend(text.as_bytes());
        self.0.write_all(&frame)?;
        self.0.flush()
    }
}

pub(super) struct Reader<R>(R);

impl<R: Read> Reader<R> {
    /// The next message. `None` when there won't be any more.
    pub fn read(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut message = Vec::new();
        loop {
            let [head, length] = self.bytes()?;
            let length = match length & 0x7f {
                126 => u16::from_be_bytes(self.bytes()?).into(),
                127 => u64::from_be_bytes(self.bytes()?),
                length => length.into(),
            };
            let kind = head & 0x0f;
            if kind == CLOSE {
                return Ok(None);
            }
            let start = message.len();
            let read = self.0.by_ref().take(length).read_to_end(&mut message)?;
            if (read as u64) < length {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if kind >= FIRST_CONTROL {
                // It may come between the parts of a message, but isn't one of them.
                message.truncate(start);
            } else if head & 0x80 != 0 {
                return Ok(Some(message));
            }
        }
    }

    fn bytes<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut bytes = [0; N];
        self.0.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_of_all_sizes() {
        for length in [0, 1, 125, 126, 65_535, 65_536, 200_000] {
            let text = "x".repeat(length);
            let mut frame = Vec::new();
            Writer(&mut frame).write(&text).unwrap();
            // The server's messages are the same, without a mask.
            let head = frame.len() - length - 4;
            frame.drain(head..head + 4);
            frame[1] &= 0x7f;
            assert_eq!(Reader(&*frame).read().unwrap().map(|message| message.len()), Some(length));
            assert_eq!(Reader(&frame[..frame.len() - 1]).read().unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        }
    }

    #[test]
    fn messages_in_parts() {
        let frames = [&[0x01, 3][..], b"one", &[0x89, 2], b"hi", &[0x00, 1], b" ", &[0x80, 3], b"two", &[0x81, 5], b"three", &[0x88, 0]];
        let frames = frames.concat();
        let mut reader = Reader(&*frames);
        assert_eq!(reader.read().unwrap().as_deref(), Some(&b"one two"[..]));
        assert_eq!(reader.read().unwrap().as_deref(), Some(&b"three"[..]));
        assert_eq!(reader.read().unwrap(), None);
    }
}
