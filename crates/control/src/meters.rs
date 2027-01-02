//! Live levels of the speaker processing, for whoever watches them right now.
//!
//! A client measures the audio when it arrives, which is the whole buffer before it is heard.
//! Every reading therefore says when it is due, and viewers show it then.
//! Without viewers a client does not measure at all.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use sonium_dsp::{Meters, Spectrum};
use sonium_protocol::messages::DspMeters;
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;

/// A second of readings. A viewer that is further behind misses some.
const QUEUE: usize = 16;
/// Longer than any buffer. Protects against clients with a wrong clock.
const MAX_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct Reading {
    pub due: Instant,
    /// The message for the browser.
    pub json: Arc<str>,
}

#[derive(Serialize)]
struct Payload<'a> {
    r#type: &'static str,
    client_id: &'a str,
    meters: &'a Meters,
    spectrum: Option<&'a Spectrum>,
}

struct Watched {
    viewers: usize,
    sender: broadcast::Sender<Reading>,
}

pub struct MeterHub {
    watched: Mutex<HashMap<String, Watched>>,
    changes: watch::Sender<()>,
}

impl Default for MeterHub {
    fn default() -> Self {
        Self {
            watched: Mutex::default(),
            changes: watch::channel(()).0,
        }
    }
}

impl MeterHub {
    /// Look at a client until the returned value is dropped.
    pub fn watch(self: &Arc<Self>, client_id: &str) -> MeterWatch {
        let receiver = {
            let mut watched = self.watched.lock();
            let entry = watched
                .entry(client_id.to_owned())
                .or_insert_with(|| Watched {
                    viewers: 0,
                    sender: broadcast::channel(QUEUE).0,
                });
            entry.viewers += 1;
            entry.sender.subscribe()
        };
        self.changes.send_replace(());
        MeterWatch {
            hub: self.clone(),
            client_id: client_id.to_owned(),
            receiver,
        }
    }

    pub fn is_watched(&self, client_id: &str) -> bool {
        self.watched.lock().contains_key(client_id)
    }

    /// Notifies when [`Self::is_watched`] may have changed.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// `now_us` is the time on the clock that the client synchronises with.
    pub fn publish(&self, client_id: &str, reading: &DspMeters, now_us: i64) {
        let Some(sender) = self
            .watched
            .lock()
            .get(client_id)
            .map(|watched| watched.sender.clone())
        else {
            return;
        };
        let wait = Duration::from_micros(reading.playout_us.saturating_sub(now_us).max(0) as u64);
        let Ok(json) = serde_json::to_string(&Payload {
            r#type: "dsp_meters",
            client_id,
            meters: &reading.meters,
            spectrum: reading.spectrum.as_ref(),
        }) else {
            return;
        };
        let _ = sender.send(Reading {
            due: Instant::now() + wait.min(MAX_WAIT),
            json: json.into(),
        });
    }
}

pub struct MeterWatch {
    hub: Arc<MeterHub>,
    client_id: String,
    receiver: broadcast::Receiver<Reading>,
}

impl MeterWatch {
    /// The next reading, as soon as it arrives. It may be due much later.
    pub async fn next(&mut self) -> Reading {
        loop {
            match self.receiver.recv().await {
                Ok(reading) => return reading,
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                // The hub keeps the sender while this exists.
                Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
            }
        }
    }
}

impl Drop for MeterWatch {
    fn drop(&mut self) {
        let mut watched = self.hub.watched.lock();
        if let Some(entry) = watched.get_mut(&self.client_id) {
            entry.viewers -= 1;
            if entry.viewers == 0 {
                watched.remove(&self.client_id);
            }
        }
        drop(watched);
        self.hub.changes.send_replace(());
    }
}
