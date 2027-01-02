//! What is wrong, and where: findings from what the server already knows.
//!
//! A finding has a code, a subject and the measurements that led to it. How to
//! say it, and what to do about it, is up to the user interface.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::backup::{LastRestore, Outcome};
use crate::health_history::Sample;
use crate::state::{ClientInfo, ServerState, StreamStatus};

/// One bad report may be a door that closed. More are a problem.
const MIN_BAD_INTERVALS: usize = 2;
/// From this share of bad reports on, listening is no fun.
const SEVERE_SHARE: f64 = 0.25;
/// Two speakers in a room this far apart are heard as an echo.
const SYNC_LIMIT_US: u32 = 10_000;
const MIN_SYNC_SAMPLES: usize = 5;
const MIN_RECONNECTS: usize = 3;
const MIN_SOURCE_ERRORS: usize = 3;
/// Reports of two speakers about the same moment arrive up to 2 s apart.
const SAME_MOMENT: Duration = Duration::from_millis(2500);

const LOW_DISK: u64 = 200 << 20;
const FULL_DISK: u64 = 20 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubjectKind {
    Server,
    Source,
    Zone,
    Speaker,
}

#[derive(Debug, Clone, Serialize)]
pub struct Subject {
    pub kind: SubjectKind,
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub code: &'static str,
    pub severity: Severity,
    pub subject: Subject,
    pub evidence: Map<String, Value>,
}

impl Finding {
    fn new(code: &'static str, severity: Severity, subject: Subject, evidence: Value) -> Self {
        let Value::Object(evidence) = evidence else {
            unreachable!("evidence is an object")
        };
        Self {
            code,
            severity,
            subject,
            evidence,
        }
    }
}

/// What one speaker reported while it was playing.
#[derive(Debug, Clone, Serialize)]
pub struct SpeakerCheck {
    pub id: String,
    pub name: String,
    pub zone_id: String,
    pub connected: bool,
    pub stream_id: Option<String>,
    /// Reports with music, one every 2 seconds.
    pub intervals: usize,
    pub late_intervals: usize,
    pub device_intervals: usize,
    pub jitter_ms: u32,
    /// The least audio that was ever left to play.
    pub lowest_queue_ms: u32,
    pub buffer_ms: u32,
    /// How far from its schedule it plays.
    pub error_ms: f64,
    pub latency_ms: i32,
    pub dsp: bool,
    #[serde(skip)]
    late_at: Vec<Instant>,
}

impl SpeakerCheck {
    fn new(client: &ClientInfo, stream_id: Option<String>, samples: &[Sample]) -> Self {
        // Only what it plays now: another source had its own problems.
        let samples: Vec<&Sample> = samples
            .iter()
            .filter(|s| Some(&s.stream_id) == stream_id.as_ref())
            .collect();
        let mut errors: Vec<u32> = samples.iter().map(|s| s.playout_error_us).collect();
        errors.sort_unstable();
        let typical_error = match errors.len() {
            0..MIN_SYNC_SAMPLES => 0,
            len => errors[len / 2],
        };
        Self {
            id: client.id.clone(),
            name: client.label().to_owned(),
            zone_id: client.group_id.clone(),
            connected: client.is_connected(),
            stream_id,
            intervals: samples.len(),
            late_intervals: samples.iter().filter(|s| s.late).count(),
            device_intervals: samples.iter().filter(|s| s.device).count(),
            jitter_ms: samples.iter().map(|s| s.jitter_ms).max().unwrap_or(0),
            lowest_queue_ms: samples.iter().map(|s| s.queue_ms).min().unwrap_or(0),
            buffer_ms: samples.last().map_or(0, |s| s.buffer_ms),
            error_ms: f64::from(typical_error / 100) / 10.0,
            latency_ms: client.latency_ms,
            dsp: client.dsp.enabled && client.dsp.supported,
            late_at: samples.iter().filter(|s| s.late).map(|s| s.at).collect(),
        }
    }

    fn subject(&self) -> Subject {
        Subject {
            kind: SubjectKind::Speaker,
            id: self.id.clone(),
            name: self.name.clone(),
        }
    }

    fn is_late(&self) -> bool {
        self.late_intervals >= MIN_BAD_INTERVALS
    }

    fn is_slow(&self) -> bool {
        self.device_intervals >= MIN_BAD_INTERVALS
    }

    fn severity(&self, bad: usize) -> Severity {
        if bad as f64 >= SEVERE_SHARE * self.intervals as f64 {
            Severity::Error
        } else {
            Severity::Warning
        }
    }

    /// Most of its dropouts happened when the other one had some as well.
    fn fails_together_with(&self, other: &Self) -> bool {
        let near = |a: &Instant| {
            other.late_at.iter().any(|b| {
                a.saturating_duration_since(*b)
                    .max(b.saturating_duration_since(*a))
                    <= SAME_MOMENT
            })
        };
        2 * self.late_at.iter().filter(|a| near(a)).count() > self.late_at.len()
    }

    fn findings(&self, others_fine: usize) -> Option<Finding> {
        let evidence = |bad: usize| {
            json!({
                "bad_intervals": bad, "intervals": self.intervals,
                "jitter_ms": self.jitter_ms, "lowest_queue_ms": self.lowest_queue_ms,
                "buffer_ms": self.buffer_ms, "others_fine": others_fine, "dsp": self.dsp,
            })
        };
        let bad = |code, bad: usize| {
            let severity = self.severity(bad);
            Some(Finding::new(code, severity, self.subject(), evidence(bad)))
        };
        if self.is_slow() && self.device_intervals >= self.late_intervals {
            return bad("device_slow", self.device_intervals);
        }
        if self.is_late() {
            return bad("late_audio", self.late_intervals);
        }
        (self.error_ms * 1000.0 >= f64::from(SYNC_LIMIT_US)).then(|| {
            Finding::new(
                "out_of_sync",
                Severity::Warning,
                self.subject(),
                json!({"error_ms": self.error_ms, "latency_ms": self.latency_ms}),
            )
        })
    }
}

/// Everything that is wrong with sources, zones and speakers.
#[derive(Debug, Clone, Serialize)]
pub struct Diagnosis {
    pub findings: Vec<Finding>,
    pub speakers: Vec<SpeakerCheck>,
}

impl Diagnosis {
    /// Look at the time since `window` before `now`.
    pub fn new(state: &ServerState, now: Instant, window: Duration) -> Self {
        let since = now.checked_sub(window);
        let mut clients = state.all_clients();
        clients.sort_by(|a, b| (a.label(), &a.id).cmp(&(b.label(), &b.id)));
        let mut findings = source_findings(state, since);
        findings.extend(zone_findings(state, &clients));

        let history = state.health_history();
        let speakers: Vec<SpeakerCheck> = clients
            .iter()
            .map(|client| {
                let samples = history.samples(&client.id, since);
                SpeakerCheck::new(client, state.client_music_stream_id(&client.id), &samples)
            })
            .collect();
        findings.extend(playback_findings(state, &speakers));

        for client in clients.iter().filter(|c| c.is_connected()) {
            let subject = || Subject {
                kind: SubjectKind::Speaker,
                id: client.id.clone(),
                name: client.label().to_owned(),
            };
            let reconnects = history.reconnects(&client.id, since);
            if reconnects >= MIN_RECONNECTS {
                findings.push(Finding::new(
                    "unstable_connection",
                    Severity::Warning,
                    subject(),
                    json!({"reconnects": reconnects, "minutes": window.as_secs() / 60}),
                ));
            }
            if let Some(error) = client.dsp.report.as_ref().and_then(|r| r.error.as_ref()) {
                findings.push(Finding::new(
                    "dsp_failed",
                    Severity::Warning,
                    subject(),
                    json!({"error": error}),
                ));
            }
            if is_outdated(client) {
                findings.push(Finding::new(
                    "client_outdated",
                    Severity::Warning,
                    subject(),
                    json!({
                        "version": client.version, "server": env!("CARGO_PKG_VERSION"),
                        "dsp_supported": client.dsp.supported,
                    }),
                ));
            }
        }
        findings.sort_by_key(|f| f.severity);
        Self { findings, speakers }
    }

    /// Only one zone, its speakers and what they play.
    pub fn for_zone(mut self, zone_id: &str) -> Self {
        self.speakers.retain(|s| s.zone_id == zone_id);
        let speakers = &self.speakers;
        self.findings.retain(|finding| {
            let id = &finding.subject.id;
            match finding.subject.kind {
                SubjectKind::Server => false,
                SubjectKind::Zone => id == zone_id,
                SubjectKind::Source => speakers.iter().any(|s| s.stream_id.as_ref() == Some(id)),
                SubjectKind::Speaker => speakers.iter().any(|s| s.id == *id),
            }
        });
        self
    }
}

fn is_outdated(client: &ClientInfo) -> bool {
    let parse = |version: &str| -> Option<Vec<u64>> {
        version.split('.').map(|part| part.parse().ok()).collect()
    };
    let server = parse(env!("CARGO_PKG_VERSION"));
    client.client_name == "Sonium" && parse(&client.version).is_some_and(|v| Some(v) < server)
}

fn playback_findings(state: &ServerState, speakers: &[SpeakerCheck]) -> Vec<Finding> {
    let mut findings = vec![];
    let playing = || speakers.iter().filter(|s| s.connected && s.intervals > 0);
    let streams: BTreeSet<&String> = playing().filter_map(|s| s.stream_id.as_ref()).collect();
    for stream_id in streams {
        let listeners: Vec<&SpeakerCheck> = playing()
            .filter(|s| s.stream_id.as_ref() == Some(stream_id))
            .collect();
        let together = listeners.len() > 1
            && listeners
                .iter()
                .all(|s| s.is_late() && listeners.iter().all(|other| s.fails_together_with(other)));
        if together {
            let worst = listeners
                .iter()
                .max_by_key(|s| s.late_intervals)
                .expect("there are listeners");
            findings.push(Finding::new(
                "source_interrupted",
                worst.severity(worst.late_intervals),
                source(state, stream_id),
                json!({
                    "bad_intervals": worst.late_intervals, "intervals": worst.intervals,
                    "speakers": listeners.len(), "buffer_ms": worst.buffer_ms,
                }),
            ));
            continue;
        }
        let fine = listeners
            .iter()
            .filter(|s| !s.is_late() && !s.is_slow())
            .count();
        findings.extend(listeners.iter().filter_map(|s| s.findings(fine)));
    }
    findings
}

// ── Sources and zones ─────────────────────────────────────────────────────

fn source(state: &ServerState, id: &str) -> Subject {
    let streams = state.all_streams();
    let stream = streams.iter().find(|s| s.id == id);
    Subject {
        kind: SubjectKind::Source,
        id: id.to_owned(),
        name: stream
            .and_then(|s| s.display_name.clone())
            .unwrap_or_else(|| id.to_owned()),
    }
}

fn source_findings(state: &ServerState, since: Option<Instant>) -> Vec<Finding> {
    let mut findings = vec![];
    let mut streams = state.all_streams();
    streams.retain(|s| !s.temporary && is_configured(&s.source));
    streams.sort_by(|a, b| a.id.cmp(&b.id));
    for stream in streams {
        let subject = source(state, &stream.id);
        if let Some((code, evidence)) = source_problem(&stream.source) {
            findings.push(Finding::new(code, Severity::Error, subject, evidence));
            continue;
        }
        let errors = state.source_errors(&stream.id, since);
        let last = errors.last().cloned();
        let failing = match stream.status {
            StreamStatus::Error => true,
            StreamStatus::Playing => errors.len() >= MIN_SOURCE_ERRORS,
            _ => !errors.is_empty(),
        };
        if failing {
            findings.push(Finding::new(
                "source_failing",
                Severity::Error,
                subject,
                json!({"error": last, "errors": errors.len()}),
            ));
        }
    }
    findings
}

/// Saved settings of a source that is not in the configuration any more make a
/// stream as well, but without an address.
fn is_configured(source: &str) -> bool {
    source != "Unknown"
}

fn zone_findings(state: &ServerState, clients: &[ClientInfo]) -> Vec<Finding> {
    let streams = state.all_streams();
    let exists = |id: &str| {
        let known = |s: &&crate::state::StreamInfo| s.id == id && is_configured(&s.source);
        streams.iter().any(|s| known(&s))
    };
    state
        .all_groups()
        .into_iter()
        .filter(|g| clients.iter().any(|c| c.group_id == g.id) && !exists(&g.stream_id))
        .map(|group| {
            Finding::new(
                "zone_without_source",
                Severity::Error,
                Subject {
                    kind: SubjectKind::Zone,
                    id: group.id,
                    name: group.name,
                },
                json!({"source": group.stream_id}),
            )
        })
        .collect()
}

/// Why a source cannot work, as far as that is visible from outside.
pub fn source_problem(uri: &str) -> Option<(&'static str, Value)> {
    if let Some(command) = uri.strip_prefix("pipe://") {
        let program = command.split('?').next().unwrap_or_default();
        let found = if program.contains('/') {
            let path = PathBuf::from(program);
            path.is_file().then_some(path)
        } else {
            let directories = std::env::var_os("PATH").unwrap_or_default();
            std::env::split_paths(&directories)
                .map(|directory| directory.join(program))
                .find(|path| path.is_file())
        };
        return match found {
            None => Some(("source_program_missing", json!({"program": program}))),
            Some(path) if !is_executable(&path) => {
                Some(("source_not_permitted", json!({"path": program})))
            }
            Some(_) => None,
        };
    }
    if uri == "-" || uri.contains("://") {
        return None;
    }
    (!Path::new(uri).exists()).then(|| ("source_path_missing", json!({"path": uri})))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_: &Path) -> bool {
    true
}

// ── The server ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct ServerFacts {
    /// Of the disk with the configuration, if known.
    pub free_bytes: Option<u64>,
    pub log_bytes: u64,
    /// The configuration is not the one the server started with.
    pub restart_pending: bool,
    pub last_restore: Option<LastRestore>,
}

pub fn server_findings(facts: &ServerFacts) -> Vec<Finding> {
    let mut findings = vec![];
    let mut add = |code, severity, evidence| {
        let subject = Subject {
            kind: SubjectKind::Server,
            id: String::new(),
            name: String::new(),
        };
        findings.push(Finding::new(code, severity, subject, evidence));
    };
    if let Some(free) = facts.free_bytes.filter(|free| *free < LOW_DISK) {
        let severity = if free < FULL_DISK {
            Severity::Error
        } else {
            Severity::Warning
        };
        let evidence = json!({"free_mb": free >> 20, "log_mb": facts.log_bytes >> 20});
        add("disk_low", severity, evidence);
    }
    if facts.restart_pending {
        add("restart_pending", Severity::Warning, json!({}));
    }
    let recent = |last: &&LastRestore| {
        last.outcome == Outcome::RolledBack
            && chrono::Utc::now() - last.at < chrono::TimeDelta::days(1)
    };
    if let Some(last) = facts.last_restore.as_ref().filter(recent) {
        let evidence = json!({"error": last.error, "at": last.at});
        add("restore_rolled_back", Severity::Warning, evidence);
    }
    findings
}

/// Bytes that the server may still write in this directory.
#[cfg(unix)]
pub fn free_space(directory: &Path) -> Option<u64> {
    let stat = rustix::fs::statvfs(directory).ok()?;
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

#[cfg(windows)]
pub fn free_space(directory: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: the path ends with a zero, and both unused results may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

// ── Support reports ───────────────────────────────────────────────────────

const HIDDEN: &str = "<hidden>";

/// A source without anything that may be a password or a key.
pub fn redact_source(uri: &str) -> String {
    if let Some(command) = uri.strip_prefix("pipe://") {
        return match command.split_once('?') {
            Some((program, arguments)) => {
                let count = arguments.split('&').count();
                format!("pipe://{program}?<{count} hidden>")
            }
            None => uri.to_owned(),
        };
    }
    if uri.starts_with("meta://") {
        return uri.to_owned();
    }
    let Some((scheme, rest)) = uri.split_once("://") else {
        return uri.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = authority.rsplit('@').next().unwrap_or_default();
    match path {
        "" | "/" => format!("{scheme}://{host}"),
        _ => format!("{scheme}://{host}/{HIDDEN}"),
    }
}

/// An error message without the arguments and addresses of the sources.
pub fn redact_text(text: &str, sources: &[String]) -> String {
    let mut secrets: Vec<&str> = sources
        .iter()
        .filter_map(|source| source.strip_prefix("pipe://")?.split_once('?'))
        .flat_map(|(_, arguments)| arguments.split('&'))
        // Options are not secret, and replacing single letters would leave nothing.
        .filter(|argument| argument.len() > 3 && !argument.starts_with("--"))
        .collect();
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    let mut text = text.to_owned();
    for secret in secrets {
        text = text.replace(secret, HIDDEN);
    }
    text.split(' ')
        .map(|word| match word.contains("://") {
            true => redact_source(word),
            false => word.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}
