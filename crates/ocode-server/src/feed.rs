//! The live, sequenced event log of one session: coalesces deltas, keeps the transcript view in
//! step with the sequence numbers and fans events out to subscribers.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ocode_protocol::Event;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::event::Out;
use crate::transcript::Transcript;

pub(crate) const COALESCE_WINDOW: Duration = Duration::from_millis(30);
const COALESCE_BYTES: usize = 8 * 1024;
const SUBSCRIBER_BACKLOG: usize = 1024;

/// A serialized event, shared between the log and every subscriber.
pub(crate) type Line = Arc<str>;

pub(crate) struct Feed {
    session_id: String,
    /// Sequence number of the last event before this log started.
    start: u64,
    last: u64,
    capacity: usize,
    log: VecDeque<(u64, Line)>,
    tx: broadcast::Sender<Line>,
    view: Transcript,
    pending: Option<Event>,
}

impl Feed {
    pub fn new(session_id: String, view: Transcript, capacity: usize) -> Self {
        // Starting at the clock keeps numbers rising across restarts and unloads, so a stale
        // `after` is recognised as too old. Microseconds stay below 2^53 for JavaScript.
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_micros() as u64);
        Self {
            session_id,
            start,
            last: start,
            capacity: capacity.max(1),
            log: VecDeque::new(),
            tx: broadcast::channel(SUBSCRIBER_BACKLOG).0,
            view,
            pending: None,
        }
    }

    /// Returns true when a delta started waiting and the caller has to [`Feed::flush`] later.
    pub fn push(&mut self, event: Out) -> bool {
        if let Out::Core(event) = &event
            && is_delta(event)
        {
            let mut waiting = self.pending.take();
            if let Some(pending) = &mut waiting {
                if merge(pending, event) {
                    self.pending = waiting;
                    if self.pending.as_ref().map_or(0, delta_len) >= COALESCE_BYTES {
                        self.flush();
                    }
                    return false;
                }
                self.pending = waiting;
                self.flush();
            }
            self.pending = Some(event.clone());
            return true;
        }
        self.flush();
        self.append(&event);
        false
    }

    pub fn flush(&mut self) {
        if let Some(event) = self.pending.take() {
            self.append(&Out::Core(event));
        }
    }

    fn append(&mut self, event: &Out) {
        self.view.apply(event);
        self.last += 1;
        let mut value = event.to_json(&self.session_id);
        if let Some(object) = value.as_object_mut() {
            object.insert("seq".into(), Value::from(self.last));
        }
        let line: Line = value.to_string().into();
        if self.log.len() == self.capacity {
            self.log.pop_front();
        }
        self.log.push_back((self.last, line.clone()));
        // Nobody listening is not an error.
        let _ = self.tx.send(line);
    }

    /// Flushes and returns the sequence number the view corresponds to.
    pub fn view(&mut self) -> (u64, &Transcript) {
        self.flush();
        (self.last, &self.view)
    }

    /// The view as it is, without sequencing a waiting delta.
    pub fn current(&self) -> &Transcript {
        &self.view
    }

    /// The events after `after`, or `None` when the log no longer reaches back that far.
    pub fn replay(&mut self, after: u64) -> Option<Vec<Line>> {
        self.flush();
        let oldest = self.log.front().map_or(self.last + 1, |(seq, _)| *seq);
        if after < self.start || after + 1 < oldest || after > self.last {
            return None;
        }
        Some(
            self.log
                .iter()
                .filter(|(seq, _)| *seq > after)
                .map(|(_, line)| line.clone())
                .collect(),
        )
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Line> {
        self.tx.subscribe()
    }

    pub fn subscribers(&self) -> usize {
        self.tx.receiver_count()
    }
}

fn is_delta(event: &Event) -> bool {
    matches!(
        event,
        Event::AgentDelta { .. } | Event::ThinkingDelta { .. } | Event::ToolOutput { .. }
    )
}

fn merge(pending: &mut Event, next: &Event) -> bool {
    match (pending, next) {
        (Event::AgentDelta { text, .. }, Event::AgentDelta { text: more, .. })
        | (Event::ThinkingDelta { text, .. }, Event::ThinkingDelta { text: more, .. }) => {
            text.push_str(more);
            true
        }
        (
            Event::ToolOutput { call_id, chunk, .. },
            Event::ToolOutput {
                call_id: other,
                chunk: more,
                ..
            },
        ) if call_id == other => {
            chunk.push_str(more);
            true
        }
        _ => false,
    }
}

fn delta_len(event: &Event) -> usize {
    match event {
        Event::AgentDelta { text, .. } | Event::ThinkingDelta { text, .. } => text.len(),
        Event::ToolOutput { chunk, .. } => chunk.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocode_core::TaskId;

    fn delta(text: &str) -> Out {
        Out::Core(Event::AgentDelta {
            task_id: TaskId::new("s"),
            text: text.into(),
        })
    }

    fn message() -> Out {
        Out::Failure {
            code: "x",
            message: "y".into(),
        }
    }

    #[test]
    fn deltas_merge_until_flushed_and_keep_their_order() {
        let mut feed = Feed::new("s".into(), Transcript::default(), 16);
        let mut live = feed.subscribe();
        assert!(feed.push(delta("a")));
        assert!(!feed.push(delta("b")));
        assert!(live.try_recv().is_err());
        feed.push(message());
        assert!(live.try_recv().unwrap().contains("\"ab\""));
        assert!(live.try_recv().unwrap().contains("\"error\""));
    }

    #[test]
    fn replay_refuses_gaps_and_foreign_sequence_numbers() {
        let mut feed = Feed::new("s".into(), Transcript::default(), 2);
        let (start, _) = feed.view();
        assert_eq!(feed.replay(start).unwrap().len(), 0);
        for _ in 0..3 {
            feed.push(message());
        }
        assert_eq!(feed.replay(start + 1).unwrap().len(), 2);
        assert!(feed.replay(start).is_none());
        assert!(feed.replay(start + 9).is_none());
        assert!(feed.replay(1).is_none());
    }
}
