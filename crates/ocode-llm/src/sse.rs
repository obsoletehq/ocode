//! Incremental Server-Sent Events parser, independent of the transport.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some((line_end, terminator_len)) = find_line(&self.buffer) {
            let line_bytes: Vec<u8> = self.buffer.drain(..line_end + terminator_len).collect();
            let line = String::from_utf8_lossy(&line_bytes[..line_end]);
            self.process_line(&line, &mut events);
        }
        events
    }

    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let bytes = std::mem::take(&mut self.buffer);
            let line = String::from_utf8_lossy(&bytes);
            let line = line.trim_end_matches('\r');
            self.process_line(line, &mut events);
        }
        self.dispatch(&mut events);
        events
    }

    fn process_line(&mut self, line: &str, events: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(events);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event_name = Some(value.to_owned()),
            "data" => self.data_lines.push(value.to_owned()),
            _ => {}
        }
    }

    fn dispatch(&mut self, events: &mut Vec<SseEvent>) {
        let event_name = self.event_name.take();
        let data_lines = std::mem::take(&mut self.data_lines);
        if data_lines.is_empty() {
            return;
        }
        events.push(SseEvent {
            event: event_name,
            data: data_lines.join("\n"),
        });
    }
}

fn find_line(buffer: &[u8]) -> Option<(usize, usize)> {
    for (index, byte) in buffer.iter().enumerate() {
        match byte {
            b'\n' => return Some((index, 1)),
            b'\r' => {
                if index + 1 < buffer.len() {
                    let terminator_len = if buffer[index + 1] == b'\n' { 2 } else { 1 };
                    return Some((index, terminator_len));
                }
                return None;
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_event_and_data_lines_into_one_event() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"event: message_start\ndata: {\"a\":1}\n\n");
        assert_eq!(
            events,
            vec![SseEvent {
                event: Some("message_start".into()),
                data: "{\"a\":1}".into(),
            }]
        );
    }

    #[test]
    fn multi_line_data_is_joined_with_newlines() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: first\ndata: second\n\n");
        assert_eq!(
            events,
            vec![SseEvent {
                event: None,
                data: "first\nsecond".into(),
            }]
        );
    }

    #[test]
    fn chunk_boundaries_split_lines_and_crlf() {
        let mut parser = SseParser::new();
        assert!(parser.feed(b"event: delta\r").is_empty());
        assert!(parser.feed(b"\ndata: {\"x\"").is_empty());
        let events = parser.feed(b":1}\r\n\r\n");
        assert_eq!(
            events,
            vec![SseEvent {
                event: Some("delta".into()),
                data: "{\"x\":1}".into(),
            }]
        );
    }

    #[test]
    fn comments_and_unknown_fields_are_ignored() {
        let mut parser = SseParser::new();
        let events = parser.feed(b": keepalive\nid: 7\nretry: 100\ndata: value\n\n");
        assert_eq!(
            events,
            vec![SseEvent {
                event: None,
                data: "value".into(),
            }]
        );
    }

    #[test]
    fn done_sentinel_is_returned_as_data() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: [DONE]\n\n");
        assert_eq!(events[0].data, "[DONE]");
    }

    #[test]
    fn finish_flushes_trailing_event_without_blank_line() {
        let mut parser = SseParser::new();
        assert!(parser.feed(b"data: tail").is_empty());
        let events = parser.finish();
        assert_eq!(
            events,
            vec![SseEvent {
                event: None,
                data: "tail".into(),
            }]
        );
        assert!(parser.finish().is_empty());
    }

    #[test]
    fn utf8_split_across_chunks_is_decoded() {
        let mut parser = SseParser::new();
        let bytes = "data: \u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}\n\n".as_bytes();
        assert!(parser.feed(&bytes[..8]).is_empty());
        let events = parser.feed(&bytes[8..]);
        assert_eq!(
            events[0].data,
            "\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}"
        );
    }
}
