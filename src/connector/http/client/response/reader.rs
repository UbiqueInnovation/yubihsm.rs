//! Read HTTP responses from an `io::Read`.

use super::Body;
use crate::connector::http::{client::Error, HttpResponse};
use std::{io::Read, str};

const MAX_RESPONSE_SIZE: usize = 65536;

/// Read HTTP responses from the server.
pub struct Reader {
    buffer: Vec<u8>,
    body_offset: Option<usize>,
}

impl Reader {
    /// Consume a response, retaining bounded diagnostics even when parsing fails.
    pub(crate) fn new(
        readable: &mut dyn Read,
        snapshot: &mut HttpResponse,
        on_failure: impl FnMut(std::time::Duration),
    ) -> Result<Self, Error> {
        *snapshot = HttpResponse::default();
        let mut reader = Self {
            buffer: Vec::new(),
            body_offset: None,
        };
        let result = reader.read(readable, snapshot, on_failure);
        if let Some(offset) = reader.body_offset {
            let body = &reader.buffer[offset..];
            snapshot.body = body[..body.len().min(4096)].to_vec();
            snapshot.truncated |= body.len() > 4096;
        }
        result.map(|_| reader)
    }

    pub(crate) fn into_body(self) -> Body {
        Body(self.buffer[self.body_offset.expect("headers parsed")..].to_vec())
    }

    fn fill(&mut self, readable: &mut dyn Read, limit: usize) -> Result<(), Error> {
        let mut chunk = [0u8; 4096];
        let remaining = limit.saturating_sub(self.buffer.len()).min(chunk.len());
        if remaining == 0 {
            fail!(ResponseError, "response exceeds buffer limit");
        }
        let count = readable.read(&mut chunk[..remaining])?;
        if count == 0 {
            fail!(ResponseError, "connection closed before complete response");
        }
        self.buffer.extend_from_slice(&chunk[..count]);
        Ok(())
    }

    fn read(
        &mut self,
        readable: &mut dyn Read,
        snapshot: &mut HttpResponse,
        mut on_failure: impl FnMut(std::time::Duration),
    ) -> Result<(), Error> {
        loop {
            self.fill(readable, MAX_RESPONSE_SIZE)?;
            if let Some(offset) = self
                .buffer
                .windows(4)
                .position(|bytes| bytes == b"\r\n\r\n")
            {
                self.body_offset = Some(offset + 4);
                break;
            }
            if self.buffer.len() >= MAX_RESPONSE_SIZE {
                fail!(ResponseError, "response headers exceed buffer limit");
            }
        }
        let offset = self.body_offset.unwrap();
        let headers = str::from_utf8(&self.buffer[..offset])?;
        let mut lines = headers.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        snapshot.status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok());
        let success = status_line == "HTTP/1.1 200 OK";
        let mut content_length = 0;
        let mut has_content_length = false;
        let mut unsupported_encoding = false;
        let mut header_bytes = 0;
        for line in lines.filter(|line| !line.is_empty()) {
            let (name, value) = match line.split_once(':') {
                Some((name, value)) => (name.trim(), value.trim()),
                None => continue,
            };
            header_bytes += name.len() + value.len();
            if header_bytes <= 8192 {
                snapshot.headers.push((name.to_string(), value.to_string()));
            }
            if name.eq_ignore_ascii_case("content-length") {
                has_content_length = true;
                content_length = value.parse()?;
            }
            if name.eq_ignore_ascii_case("transfer-encoding") {
                unsupported_encoding = true;
            }
        }
        if !success {
            // Diagnostic reads are bounded to the prefix; never drain an arbitrary error body.
            let started = std::time::Instant::now();
            let prefix_len = content_length.min(4096);
            while self.buffer.len() < offset + prefix_len && !unsupported_encoding {
                let remaining =
                    std::time::Duration::from_millis(250).saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    snapshot.truncated = true;
                    break;
                }
                on_failure(remaining);
                if self.fill(readable, offset + prefix_len).is_err() {
                    snapshot.truncated = true;
                    break;
                }
            }
            snapshot.truncated |=
                !has_content_length || content_length > 4096 || unsupported_encoding;
            fail!(ResponseError, "unexpected HTTP response status");
        }
        if unsupported_encoding {
            snapshot.truncated = true;
            fail!(ResponseError, "unsupported transfer encoding");
        }
        if content_length > MAX_RESPONSE_SIZE - offset {
            snapshot.truncated = true;
            fail!(ResponseError, "response body exceeds buffer limit");
        }
        while self.buffer.len() < offset + content_length {
            if let Err(error) = self.fill(readable, offset + content_length) {
                snapshot.truncated = true;
                return Err(error);
            }
        }
        self.buffer.truncate(offset + content_length);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};

    struct Fragmented(Cursor<Vec<u8>>);
    impl Read for Fragmented {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let limit = bytes.len().min(3);
            self.0.read(&mut bytes[..limit])
        }
    }

    #[test]
    fn captures_fragmented_error_headers_and_body() {
        let mut input = Fragmented(Cursor::new(b"HTTP/1.1 502 Bad Gateway\r\ncontent-type: text/plain\r\ncontent-length: 12\r\nSet-Cookie: secret\r\n\r\nupstream off".to_vec()));
        let mut snapshot = HttpResponse::default();
        assert!(Reader::new(&mut input, &mut snapshot, |_| {}).is_err());
        assert_eq!(snapshot.status, Some(502));
        assert_eq!(snapshot.body, b"upstream off");
        assert_eq!(snapshot.headers.len(), 3);
        assert!(!snapshot.truncated);
    }

    #[test]
    fn caps_error_body_and_preserves_success_body_across_reads() {
        let mut bytes = b"HTTP/1.1 503 Unavailable\r\nContent-Length: 1000000\r\n\r\n".to_vec();
        bytes.extend(vec![b'x'; 5000]);
        let mut snapshot = HttpResponse::default();
        assert!(Reader::new(&mut Cursor::new(bytes), &mut snapshot, |_| {}).is_err());
        assert_eq!(snapshot.body.len(), 4096);
        assert!(snapshot.truncated);
        let mut input = Fragmented(Cursor::new(
            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabcdef".to_vec(),
        ));
        let body = Reader::new(&mut input, &mut snapshot, |_| {})
            .unwrap()
            .into_body()
            .into_vec();
        assert_eq!(body, b"abcdef");
    }
}
