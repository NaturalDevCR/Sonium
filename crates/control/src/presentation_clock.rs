//! A server presentation generation shared by media producers and sessions.
use std::sync::Arc;
use std::time::Instant;

use sonium_common::config::SyncMode;
use sonium_protocol::messages::PtpTimeline;
use sonium_sync::{
    external_clock::ExternalClock, system_clock::SystemTimeSource, time_provider::now_us,
    TimeSource,
};
use tokio::sync::watch;
use uuid::Uuid;

pub struct PresentationEpoch {
    pub id: Uuid,
    pub mode: SyncMode,
    pub group_servo: bool,
    pub ptp_identity: Option<PtpTimeline>,
    system: Option<Arc<SystemTimeSource>>,
    native_anchor: Option<(Instant, i64)>,
    retired: watch::Sender<bool>,
}

impl PresentationEpoch {
    pub fn new(requested: SyncMode, mode: SyncMode, external: Option<&ExternalClock>) -> Self {
        let group_servo = requested == SyncMode::Native;
        Self {
            id: Uuid::new_v4(),
            mode,
            group_servo,
            ptp_identity: external.and_then(|clock| clock.ptp_identity.clone()),
            system: external.map(|clock| clock.timeline.clone()),
            native_anchor: (mode == SyncMode::Native && !group_servo)
                .then(|| (Instant::now(), now_us())),
            retired: watch::channel(false).0,
        }
    }

    pub fn retire(&self) -> bool {
        !self.retired.send_replace(true)
    }

    pub async fn retired(&self) {
        let mut retiring = self.retired.subscribe();
        let _ = retiring.wait_for(|retired| *retired).await;
    }

    pub fn can_admit(&self) -> bool {
        self.media_now_us().is_some() && self.system.as_ref().is_none_or(|clock| clock.is_locked())
    }

    pub fn is_usable(&self) -> bool {
        self.media_now_us().is_some()
    }

    pub fn media_now_us(&self) -> Option<i64> {
        if *self.retired.borrow() {
            return None;
        }
        let now_us = match &self.system {
            Some(clock) => clock.scheduling_now_if_usable()?,
            None => self.native_now_us(),
        };
        (self.group_servo || Self::is_wire_time(now_us)).then_some(now_us)
    }

    pub fn now_us(&self) -> i64 {
        self.system
            .as_ref()
            .map_or_else(|| self.native_now_us(), |clock| clock.now_server_us())
    }

    pub fn is_wire_time(unix_us: i64) -> bool {
        (0..(i64::from(i32::MAX) + 1) * 1_000_000).contains(&unix_us)
    }

    fn native_now_us(&self) -> i64 {
        match self.native_anchor {
            Some((anchor, epoch_us)) => {
                epoch_us.saturating_add(anchor.elapsed().as_micros().try_into().unwrap_or(i64::MAX))
            }
            None => now_us(),
        }
    }
}
