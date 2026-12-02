//! A server-sent events reader (the WHATWG `text/event-stream` format) over byte chunks.
//!
//! It only frames: a block of lines up to a blank line is one event, with the `event` name and
//! the `data` lines joined by `\n`. What the data means is [`crate::wire`]'s business.

/// One event.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SseEvent {
    pub name: Option<String>,
    pub data: String,
}

/// The stream is not usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SseError {
    /// An event is longer than the cap.
    TooLong,
    /// A line is not UTF-8.
    NotUtf8,
}

/// Cuts a byte stream into events. Feed it chunks of any size; it keeps what is not complete.
#[derive(Debug)]
pub struct SseReader {
    buf: Vec<u8>,
    name: Option<String>,
    data: Vec<String>,
    event_bytes: usize,
    cap: usize,
}

impl SseReader {
    /// A reader that refuses an event longer than `cap` bytes.
    pub fn new(cap: usize) -> Self {
        Self {
            buf: Vec::new(),
            name: None,
            data: Vec::new(),
            event_bytes: 0,
            cap,
        }
    }

    /// Feed a chunk and take the events it completes.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, SseError> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut start = 0;
        while let Some(rel) = self.buf[start..].iter().position(|&b| b == b'\n') {
            let end = start + rel;
            let mut line = &self.buf[start..end];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            let line = std::str::from_utf8(line)
                .map_err(|_| SseError::NotUtf8)?
                .to_owned();
            start = end + 1;
            self.event_bytes += line.len() + 1;
            if self.event_bytes > self.cap {
                return Err(SseError::TooLong);
            }
            if let Some(ev) = self.line(&line) {
                out.push(ev);
            }
        }
        self.buf.drain(..start);
        if self.buf.len() + self.event_bytes > self.cap {
            return Err(SseError::TooLong);
        }
        Ok(out)
    }

    fn line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            self.event_bytes = 0;
            let name = self.name.take();
            if self.data.is_empty() && name.is_none() {
                return None;
            }
            return Some(SseEvent {
                name,
                data: std::mem::take(&mut self.data).join("\n"),
            });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.name = Some(value.to_owned()),
            "data" => self.data.push(value.to_owned()),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(chunks: &[&[u8]]) -> Result<Vec<SseEvent>, SseError> {
        let mut r = SseReader::new(1 << 20);
        let mut out = Vec::new();
        for c in chunks {
            out.extend(r.push(c)?);
        }
        Ok(out)
    }

    fn ev(name: Option<&str>, data: &str) -> SseEvent {
        SseEvent {
            name: name.map(str::to_owned),
            data: data.to_owned(),
        }
    }

    #[test]
    fn one_event() {
        assert_eq!(
            all(&[b"event: a\ndata: {\"x\":1}\n\n"]).unwrap(),
            [ev(Some("a"), "{\"x\":1}")]
        );
    }

    #[test]
    fn chunks_may_cut_anywhere() {
        let whole = b"event: a\r\ndata: one\r\ndata: two\r\n\r\ndata: three\n\n";
        for cut in 0..whole.len() {
            let (a, b) = whole.split_at(cut);
            assert_eq!(
                all(&[a, b]).unwrap(),
                [ev(Some("a"), "one\ntwo"), ev(None, "three")],
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn comments_and_unknown_fields_are_skipped() {
        assert_eq!(
            all(&[b": keep-alive\n\nid: 7\nretry: 5\ndata: x\n\n"]).unwrap(),
            [ev(None, "x")]
        );
    }

    #[test]
    fn an_event_over_the_cap_is_refused() {
        let mut r = SseReader::new(64);
        assert_eq!(r.push(&[b'a'; 200]).unwrap_err(), SseError::TooLong);
        let mut r = SseReader::new(64);
        let mut line = b"data: ".to_vec();
        line.extend_from_slice(&[b'a'; 100]);
        line.push(b'\n');
        assert_eq!(r.push(&line).unwrap_err(), SseError::TooLong);
    }

    #[test]
    fn a_line_that_is_not_utf8_is_refused() {
        assert_eq!(
            all(&[b"data: \xff\xfe\n\n"]).unwrap_err(),
            SseError::NotUtf8
        );
    }
}
