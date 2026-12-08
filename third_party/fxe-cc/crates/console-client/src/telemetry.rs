/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Telemetry: a bounded queue of events that outlives the process when the
//! host gives a state directory, and its upload in batches. An event leaves
//! the queue when the console has acknowledged it, or when a bound drops it.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use console_address::paths;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::error::ClientError;
use crate::host::HttpMethod;
use crate::session::now;
use crate::{lock, write_file, Inner, Result};

const STORE_FILE: &str = "telemetry.json";

const MAX_EVENTS: usize = 1_000;
/// Of the names and payloads of the queued events.
const MAX_BYTES: usize = 1_000_000;
const MAX_AGE_SECONDS: u64 = 14 * 24 * 60 * 60;

/// Of the name and payload of one event.
const MAX_EVENT_BYTES: usize = 100_000;

const BATCH_EVENTS: usize = 100;
const FIRST_BACKOFF_SECONDS: u64 = 60;
const MAX_BACKOFF_SECONDS: u64 = 60 * 60;

/// What a call to `flush_telemetry` did.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TelemetryFlush {
    /// The events the console acknowledged.
    pub sent: u32,
    /// The events still queued.
    pub pending: u32,
    /// Set while uploads are held back after a failed one: the seconds until
    /// a flush sends again.
    pub retry_after: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Event {
    id: String,
    name: String,
    /// In seconds since the Unix epoch.
    recorded_at: u64,
    payload: Value,
    #[serde(skip)]
    bytes: usize,
}

impl Event {
    fn measured(mut self) -> Self {
        self.bytes = self.name.len() + self.payload.to_string().len();
        self
    }
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Queue {
    console_address: String,
    /// The events a bound or the console's refusal has dropped since the
    /// last batch the console acknowledged.
    dropped: u64,
    events: VecDeque<Event>,
}

impl Queue {
    /// Drop the oldest events until the queue is within its bounds.
    fn trim(&mut self, now: u64) {
        let mut bytes: usize = self.events.iter().map(|event| event.bytes).sum();
        while let Some(oldest) = self.events.front() {
            let expired = oldest.recorded_at.saturating_add(MAX_AGE_SECONDS) < now;
            if !expired && self.events.len() <= MAX_EVENTS && bytes <= MAX_BYTES {
                break;
            }
            bytes -= oldest.bytes;
            self.events.pop_front();
            self.dropped += 1;
        }
    }

    fn batch(&self) -> Vec<Event> {
        self.events.iter().take(BATCH_EVENTS).cloned().collect()
    }

    fn remove(&mut self, batch: &[Event]) {
        self.events
            .retain(|event| !batch.iter().any(|sent| sent.id == event.id));
    }
}

#[derive(Default)]
pub(crate) struct Telemetry {
    state: Mutex<State>,
    /// Held while the queue is uploaded, so that no event is sent twice by
    /// two flushes.
    flushing: futures_util::lock::Mutex<()>,
}

#[derive(Default)]
struct State {
    /// `None` until the queue was read from the state directory.
    queue: Option<Queue>,
    failures: u32,
    /// When uploads resume after a failed one, in seconds since the Unix
    /// epoch.
    retry_at: u64,
}

impl State {
    fn failed(&mut self, now: u64) {
        let backoff = FIRST_BACKOFF_SECONDS
            .saturating_mul(1 << self.failures.min(16))
            .min(MAX_BACKOFF_SECONDS);
        self.failures += 1;
        self.retry_at = now.saturating_add(backoff);
    }

    fn retry_after(&self, now: u64) -> Option<u64> {
        (self.retry_at > now).then(|| self.retry_at - now)
    }
}

impl Inner {
    pub(crate) fn record_telemetry(&self, name: String, payload_json: &str) -> Result<()> {
        if name.is_empty() {
            return Err(ClientError::invalid_argument("telemetry: no event name"));
        }
        let payload: Value = serde_json::from_str(payload_json)
            .map_err(|e| ClientError::invalid_argument(format!("telemetry payload: {e}")))?;
        if !payload.is_object() {
            return Err(ClientError::invalid_argument(
                "telemetry payload: not a JSON object",
            ));
        }
        let now = now();
        let event = Event {
            id: Uuid::new_v4().hyphenated().to_string(),
            name,
            recorded_at: now,
            payload,
            bytes: 0,
        }
        .measured();
        if event.bytes > MAX_EVENT_BYTES {
            return Err(ClientError::invalid_argument(
                "telemetry payload: too large",
            ));
        }

        let mut state = lock(&self.telemetry.state);
        let queue = self.telemetry_queue(&mut state);
        queue.events.push_back(event);
        queue.trim(now);
        if let Err(e) = self.write_telemetry(queue) {
            queue.events.pop_back();
            return Err(e);
        }
        Ok(())
    }

    pub(crate) async fn flush_telemetry(self: &Arc<Self>) -> Result<TelemetryFlush> {
        let _flushing = self.telemetry.flushing.lock().await;
        let mut sent = 0;
        loop {
            let now = now();
            let (batch, dropped) = {
                let mut state = lock(&self.telemetry.state);
                let retry_after = state.retry_after(now);
                let queue = self.telemetry_queue(&mut state);
                queue.trim(now);
                let nothing_to_send = queue.events.is_empty() && queue.dropped == 0;
                if !self.uploads_telemetry || nothing_to_send || retry_after.is_some() {
                    return Ok(TelemetryFlush {
                        sent,
                        pending: queue.events.len() as u32,
                        retry_after,
                    });
                }
                (queue.batch(), queue.dropped)
            };

            let body = json!({
                "client_session_id": self.client_session_id(),
                "dropped": dropped,
                "events": batch,
            });
            let uploaded = self
                .authorized(
                    HttpMethod::Post,
                    paths::TELEMETRY_EVENTS,
                    Some(body.to_string().into_bytes()),
                    true,
                )
                .await;

            let mut state = lock(&self.telemetry.state);
            let refused = match uploaded {
                Ok(_) => false,
                // The console will never take this batch, so it must not hold
                // up the events behind it.
                Err(ClientError::Http {
                    status: 400 | 415 | 422,
                }) => true,
                Err(e) => {
                    state.failed(now);
                    return Err(e);
                }
            };
            state.failures = 0;
            let queue = self.telemetry_queue(&mut state);
            queue.remove(&batch);
            if refused {
                queue.dropped += batch.len() as u64;
            } else {
                queue.dropped -= dropped.min(queue.dropped);
                sent += batch.len() as u32;
            }
            // An event that could not be taken off the stored queue is sent
            // again by the next run, which its id lets the console ignore.
            let _ = self.write_telemetry(queue);
            if refused {
                return Ok(TelemetryFlush {
                    sent,
                    pending: queue.events.len() as u32,
                    retry_after: None,
                });
            }
        }
    }

    pub(crate) fn forget_telemetry(&self) {
        let mut state = lock(&self.telemetry.state);
        *state = State {
            queue: Some(self.empty_queue()),
            ..State::default()
        };
        if let Some(path) = self.telemetry_path() {
            let _ = std::fs::remove_file(path);
        }
    }

    fn telemetry_queue<'a>(&self, state: &'a mut State) -> &'a mut Queue {
        state.queue.get_or_insert_with(|| {
            self.telemetry_path()
                .and_then(|path| std::fs::read(path).ok())
                .and_then(|bytes| serde_json::from_slice::<Queue>(&bytes).ok())
                .filter(|queue| queue.console_address == self.console_address)
                .map(|mut queue| {
                    queue.events = queue.events.into_iter().map(Event::measured).collect();
                    queue
                })
                .unwrap_or_else(|| self.empty_queue())
        })
    }

    fn empty_queue(&self) -> Queue {
        Queue {
            console_address: self.console_address.clone(),
            ..Queue::default()
        }
    }

    fn telemetry_path(&self) -> Option<PathBuf> {
        Some(Path::new(self.state_dir.as_deref()?).join(STORE_FILE))
    }

    fn write_telemetry(&self, queue: &Queue) -> Result<()> {
        let Some(path) = self.telemetry_path() else {
            return Ok(());
        };
        serde_json::to_vec(queue)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_file(&path, bytes))
            .map_err(|e| ClientError::Persist {
                detail: e.to_string(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: usize, recorded_at: u64, payload_bytes: usize) -> Event {
        Event {
            id: id.to_string(),
            name: "e".to_owned(),
            recorded_at,
            payload: json!({ "p": "x".repeat(payload_bytes) }),
            bytes: 0,
        }
        .measured()
    }

    fn ids(queue: &Queue) -> Vec<&str> {
        queue.events.iter().map(|event| event.id.as_str()).collect()
    }

    #[test]
    fn the_oldest_events_are_dropped_beyond_the_count() {
        let mut queue = Queue {
            events: (0..MAX_EVENTS + 3).map(|id| event(id, 10, 0)).collect(),
            ..Queue::default()
        };
        queue.trim(10);
        assert_eq!(queue.events.len(), MAX_EVENTS);
        assert_eq!(queue.events[0].id, "3");
        assert_eq!(queue.dropped, 3);
    }

    #[test]
    fn the_oldest_events_are_dropped_beyond_the_size() {
        let mut queue = Queue {
            events: (0..5).map(|id| event(id, 10, MAX_BYTES / 4)).collect(),
            ..Queue::default()
        };
        queue.trim(10);
        assert_eq!(ids(&queue), ["2", "3", "4"]);
        assert_eq!(queue.dropped, 2);
    }

    #[test]
    fn events_expire() {
        let mut queue = Queue {
            events: [event(0, 100, 0), event(1, 200, 0)].into(),
            ..Queue::default()
        };
        queue.trim(100 + MAX_AGE_SECONDS);
        assert_eq!(queue.dropped, 0);
        queue.trim(101 + MAX_AGE_SECONDS);
        assert_eq!(ids(&queue), ["1"]);
        assert_eq!(queue.dropped, 1);
    }

    #[test]
    fn a_batch_takes_the_oldest_events() {
        let mut queue = Queue {
            events: (0..BATCH_EVENTS + 2).map(|id| event(id, 10, 0)).collect(),
            ..Queue::default()
        };
        let batch = queue.batch();
        assert_eq!(batch.len(), BATCH_EVENTS);
        queue.remove(&batch);
        assert_eq!(ids(&queue), ["100", "101"]);
    }

    #[test]
    fn failed_uploads_back_off_up_to_an_hour() {
        let mut state = State::default();
        assert_eq!(state.retry_after(1_000), None);
        state.failed(1_000);
        assert_eq!(state.retry_after(1_000), Some(60));
        assert_eq!(state.retry_after(1_060), None);
        state.failed(1_060);
        assert_eq!(state.retry_after(1_060), Some(120));
        for _ in 0..40 {
            state.failed(2_000);
        }
        assert_eq!(state.retry_after(2_000), Some(MAX_BACKOFF_SECONDS));
    }
}
