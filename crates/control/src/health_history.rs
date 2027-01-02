//! The last minutes of what every speaker reported about its playback.
//!
//! One report says that something went wrong; only several tell a dropout
//! from a problem, and only those of other speakers tell where it is.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use sonium_protocol::messages::HealthReport;

pub const KEPT: Duration = Duration::from_secs(600);
/// Speakers fill their buffer after connecting or changing the source, and
/// what they report until then says nothing.
const SETTLING: Duration = Duration::from_secs(6);
/// Single lost packets are normal on Wi-Fi, and the client conceals them.
const TOLERATED_GAPS: u32 = 2;

/// One report while there was something to play.
#[derive(Debug, Clone)]
pub struct Sample {
    pub at: Instant,
    pub stream_id: String,
    /// Audio arrived after its time, or not at all.
    pub late: bool,
    /// The sound card was not served in time.
    pub device: bool,
    pub jitter_ms: u32,
    pub queue_ms: u32,
    pub buffer_ms: u32,
    /// How far from its schedule the audio was played, at the 95th percentile.
    pub playout_error_us: u32,
}

#[derive(Debug)]
struct Speaker {
    samples: VecDeque<Sample>,
    reconnects: VecDeque<Instant>,
    settled_at: Instant,
    stream_id: Option<String>,
    /// This counter grows for as long as the connection lasts.
    sequence_gaps: Option<u32>,
}

#[derive(Debug, Default)]
pub struct HealthHistory {
    speakers: HashMap<String, Speaker>,
}

impl HealthHistory {
    pub fn connected(&mut self, client_id: &str, now: Instant) {
        let settled_at = now + SETTLING;
        let Some(speaker) = self.speakers.get_mut(client_id) else {
            let speaker = Speaker {
                samples: VecDeque::new(),
                reconnects: VecDeque::new(),
                settled_at,
                stream_id: None,
                sequence_gaps: None,
            };
            self.speakers.insert(client_id.to_owned(), speaker);
            return;
        };
        speaker.reconnects.push_back(now);
        speaker.settled_at = settled_at;
        speaker.stream_id = None;
        speaker.sequence_gaps = None;
        while speaker
            .reconnects
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) > KEPT)
        {
            speaker.reconnects.pop_front();
        }
    }

    /// `stream_id` is what the speaker plays, if that is playing anything.
    pub fn record(
        &mut self,
        client_id: &str,
        stream_id: Option<&str>,
        report: &HealthReport,
        now: Instant,
    ) {
        let Some(speaker) = self.speakers.get_mut(client_id) else {
            return;
        };
        while speaker
            .samples
            .front()
            .is_some_and(|s| now.saturating_duration_since(s.at) > KEPT)
        {
            speaker.samples.pop_front();
        }

        let gaps = report.rtp_sequence_gaps;
        let lost = gaps.saturating_sub(speaker.sequence_gaps.replace(gaps).unwrap_or(gaps));
        let Some(stream_id) = stream_id else {
            return;
        };
        if speaker.stream_id.as_deref() != Some(stream_id) {
            if speaker.stream_id.is_some() {
                speaker.settled_at = now + SETTLING;
            }
            speaker.stream_id = Some(stream_id.to_owned());
        }
        let queue_ms = report.total_playout_queue_ms();
        let nothing_to_play = queue_ms == 0 && report.underrun_count == 0;
        if now < speaker.settled_at || nothing_to_play {
            return;
        }

        let device = report.callback_starvation_count > 0 || report.audio_callback_xrun_count > 0;
        let late =
            report.underrun_count > 0 || report.stale_drop_count > 0 || lost > TOLERATED_GAPS;
        speaker.samples.push_back(Sample {
            at: now,
            stream_id: stream_id.to_owned(),
            // While the sound card stands still, the queue runs over its time as well.
            late: late && !device,
            device,
            jitter_ms: report.jitter_ms,
            queue_ms,
            buffer_ms: report.target_playout_latency_ms,
            playout_error_us: report.playout_error_us_p95,
        });
    }

    pub fn forget(&mut self, client_id: &str) {
        self.speakers.remove(client_id);
    }

    pub fn samples(&self, client_id: &str, since: Option<Instant>) -> Vec<Sample> {
        let Some(speaker) = self.speakers.get(client_id) else {
            return vec![];
        };
        let recent = |s: &&Sample| since.is_none_or(|since| s.at >= since);
        speaker.samples.iter().filter(recent).cloned().collect()
    }

    pub fn reconnects(&self, client_id: &str, since: Option<Instant>) -> usize {
        self.speakers.get(client_id).map_or(0, |speaker| {
            let recent = |at: &&Instant| since.is_none_or(|since| **at >= since);
            speaker.reconnects.iter().filter(recent).count()
        })
    }
}
