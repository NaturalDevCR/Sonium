use bytes::Bytes;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::broadcast;

use crate::auto_buffer::StreamBuffer;
use crate::metrics;

/// Encoded audio frame ready to send on the wire.
#[derive(Clone, Debug)]
pub struct AudioFrame {
    pub wire_bytes: Bytes,
}

/// Fan-out hub for a single stream: encodes once, delivers to all sessions.
pub struct Broadcaster {
    pub stream_id: String,
    /// Playout buffer of everyone listening to this stream.
    pub buffer: Arc<StreamBuffer>,
    sender: broadcast::Sender<AudioFrame>,
    codec_header: Mutex<Option<Bytes>>,
}

/// Broadcast channel capacity.
///
/// At 20 ms/chunk this is ~40 seconds of audio.  A generous capacity
/// prevents `RecvError::Lagged` for sessions that are temporarily slow
/// (e.g. TCP write backpressure on a congested link).
const BROADCAST_CAPACITY: usize = 2048;

impl Broadcaster {
    pub fn new(stream_id: impl Into<String>, buffer_ms: u32) -> Self {
        Self::with_buffer(stream_id, Arc::new(StreamBuffer::new(buffer_ms)))
    }

    /// A stream that plays in sync with another one because it shares its buffer.
    pub fn with_buffer(stream_id: impl Into<String>, buffer: Arc<StreamBuffer>) -> Self {
        let (sender, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            stream_id: stream_id.into(),
            buffer,
            sender,
            codec_header: Mutex::new(None),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AudioFrame> {
        self.sender.subscribe()
    }

    #[cfg(test)]
    pub fn receiver_count(&self) -> usize {
        self.sender.receiver_count()
    }

    pub fn publish(&self, wire_bytes: Bytes) {
        metrics::ENCODED_CHUNKS
            .with_label_values(&[&self.stream_id])
            .inc();
        let _ = self.sender.send(AudioFrame { wire_bytes });
    }

    pub fn set_codec_header(&self, bytes: Bytes) {
        *self.codec_header.lock() = Some(bytes);
    }

    pub fn codec_header(&self) -> Option<Bytes> {
        self.codec_header.lock().clone()
    }
}

/// Registry of all active stream broadcasters, keyed by stream ID.
pub type BroadcasterRegistry = RwLock<HashMap<String, Arc<Broadcaster>>>;

pub fn new_registry() -> Arc<BroadcasterRegistry> {
    Arc::new(RwLock::new(HashMap::new()))
}

pub fn register(registry: &Arc<BroadcasterRegistry>, bc: Arc<Broadcaster>) {
    registry.write().insert(bc.stream_id.clone(), bc);
}

pub fn unregister(registry: &Arc<BroadcasterRegistry>, stream_id: &str) {
    registry.write().remove(stream_id);
}

pub fn lookup(registry: &Arc<BroadcasterRegistry>, stream_id: &str) -> Option<Arc<Broadcaster>> {
    registry.read().get(stream_id).cloned()
}
