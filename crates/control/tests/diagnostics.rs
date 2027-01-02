use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sonium_control::diagnostics::{
    redact_source, redact_text, server_findings, source_problem, Diagnosis, ServerFacts,
};
use sonium_control::state::StreamStatus;
use sonium_control::{EventBus, ServerState};
use sonium_protocol::messages::{DspReport, HealthReport};

const WINDOW: Duration = Duration::from_secs(600);

struct House {
    state: ServerState,
    start: Instant,
}

impl House {
    /// Speakers that play the source `radio` in the default zone.
    fn new(speakers: &[&str]) -> Self {
        let state = ServerState::new(Arc::new(EventBus::new()), None, vec![], vec![]);
        let house = Self {
            state,
            // Connecting takes a moment in which reports mean nothing.
            start: Instant::now() + Duration::from_secs(60),
        };
        house.source("radio", "tcp://127.0.0.1:4953");
        house.state.set_group_stream("default", "radio");
        for id in speakers {
            house.connect(id);
        }
        house
            .state
            .set_stream_status("radio", StreamStatus::Playing);
        house
    }

    fn source(&self, id: &str, uri: &str) {
        self.state.register_stream(
            id,
            None,
            "flac",
            "48000:16:2",
            uri,
            1000,
            false,
            20,
            false,
            None,
            false,
        );
    }

    fn connect(&self, id: &str) {
        let addr = "127.0.0.1:5000".parse().unwrap();
        self.state
            .client_connected(id, id, "Sonium", "linux", "aarch64", addr, 2);
        self.state
            .set_client_version(id, env!("CARGO_PKG_VERSION").into());
    }

    /// Two minutes of reports; `report` is asked for every speaker and number.
    fn play(&self, report: impl Fn(&str, usize) -> HealthReport) {
        for i in 0..60 {
            for client in self.state.connected_clients() {
                let at = self.start + Duration::from_secs(2 * i as u64);
                self.state
                    .set_client_health_at(&client.id, report(&client.id, i), at);
            }
        }
    }

    fn diagnosis(&self) -> Diagnosis {
        Diagnosis::new(&self.state, self.start + Duration::from_secs(120), WINDOW)
    }

    /// Code and subject of every finding.
    fn findings(&self) -> Vec<(String, String)> {
        let findings = self.diagnosis().findings;
        let mut found: Vec<_> = findings
            .iter()
            .map(|f| (f.code.to_owned(), f.subject.id.clone()))
            .collect();
        found.sort();
        found
    }

    fn evidence(&self, code: &str) -> Value {
        let findings = self.diagnosis().findings;
        let finding = findings.iter().find(|f| f.code == code);
        serde_json::to_value(&finding.unwrap_or_else(|| panic!("no {code}")).evidence).unwrap()
    }
}

fn good() -> HealthReport {
    HealthReport::new(0, 0, 0, 900, 5, 0).with_queue_metrics(60, 45, 1000)
}

fn late() -> HealthReport {
    HealthReport {
        stale_drop_count: 12,
        jitter_ms: 300,
        buffer_depth_ms: 40,
        ..good()
    }
}

fn found(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| ((*a).into(), (*b).into()))
        .collect()
}

#[test]
fn a_healthy_house_has_no_findings() {
    let house = House::new(&["a", "b", "c"]);
    house.play(|_, _| good());
    assert_eq!(house.findings(), []);
    assert_eq!(house.diagnosis().speakers.len(), 3);
}

#[test]
fn one_speaker_with_late_audio_has_a_bad_network() {
    let house = House::new(&["a", "b", "c"]);
    house.play(|id, i| {
        if id == "b" && i % 4 == 0 {
            late()
        } else {
            good()
        }
    });
    assert_eq!(house.findings(), found(&[("late_audio", "b")]));
    let evidence = house.evidence("late_audio");
    assert_eq!(evidence["bad_intervals"], 15);
    assert_eq!(evidence["intervals"], 60);
    assert_eq!(evidence["jitter_ms"], 300);
    assert_eq!(evidence["buffer_ms"], 1000);
}

#[test]
fn a_single_dropout_is_not_a_problem() {
    let house = House::new(&["a", "b"]);
    house.play(|id, i| if id == "b" && i == 20 { late() } else { good() });
    assert_eq!(house.findings(), []);
}

#[test]
fn speakers_that_fail_together_point_to_the_source() {
    let house = House::new(&["a", "b", "c"]);
    house.play(|_, i| if i % 5 == 0 { late() } else { good() });
    assert_eq!(house.findings(), found(&[("source_interrupted", "radio")]));
}

#[test]
fn speakers_that_fail_at_different_times_have_their_own_problem() {
    let house = House::new(&["a", "b"]);
    house.play(|id, i| {
        let turn = if id == "a" { 0 } else { 6 };
        if i % 12 == turn {
            late()
        } else {
            good()
        }
    });
    assert_eq!(
        house.findings(),
        found(&[("late_audio", "a"), ("late_audio", "b")])
    );
}

#[test]
fn a_late_sound_card_with_a_good_network_is_an_overloaded_device() {
    let house = House::new(&["a", "b"]);
    house.play(|id, i| {
        let mut report = good();
        if id == "a" && i % 3 == 0 {
            report.callback_starvation_count = 2;
            // The card stood still, so the queue ran over its time as well.
            report.stale_drop_count = 1;
        }
        report
    });
    assert_eq!(house.findings(), found(&[("device_slow", "a")]));
    assert_eq!(house.evidence("device_slow")["dsp"], false);
}

/// These counters keep growing while the client is connected.
#[test]
fn lost_packets_count_from_the_report_before() {
    let house = House::new(&["a", "b"]);
    house.play(|_, _| HealthReport {
        rtp_sequence_gaps: 500,
        ..good()
    });
    assert_eq!(house.findings(), []);

    let house = House::new(&["a", "b"]);
    house.play(|id, i| HealthReport {
        rtp_sequence_gaps: if id == "a" { 10 * i as u32 } else { 0 },
        ..good()
    });
    assert_eq!(house.findings(), found(&[("late_audio", "a")]));
}

#[test]
fn silence_is_not_judged() {
    let house = House::new(&["a", "b"]);
    house.state.set_stream_status("radio", StreamStatus::Idle);
    house.play(|_, _| HealthReport::new(3, 0, 0, 0, 0, 0));
    assert_eq!(house.findings(), []);
    assert_eq!(house.diagnosis().speakers[0].intervals, 0);
}

#[test]
fn a_speaker_off_its_schedule_is_out_of_sync() {
    let house = House::new(&["a", "b"]);
    house.state.set_latency("a", 80);
    house.play(|id, _| good().with_playout_error(0, if id == "a" { 30_000 } else { 900 }, 0, 0, 0));
    assert_eq!(house.findings(), found(&[("out_of_sync", "a")]));
    let evidence = house.evidence("out_of_sync");
    assert_eq!(
        (&evidence["error_ms"], &evidence["latency_ms"]),
        (&json!(30.0), &json!(80))
    );
}

#[test]
fn a_speaker_that_keeps_reconnecting_is_named() {
    let house = House::new(&["a", "b"]);
    for _ in 0..3 {
        house.state.client_disconnected("a");
        house.connect("a");
    }
    assert_eq!(house.findings(), found(&[("unstable_connection", "a")]));
}

#[test]
fn old_clients_and_processing_errors_are_named() {
    let house = House::new(&["a", "b"]);
    house.state.set_client_version("a", "0.1.2".into());
    assert_eq!(house.findings(), found(&[("client_outdated", "a")]));
    // Something later than the server, or another program, is no reason to complain.
    house.state.set_client_version("a", "99.0.0".into());
    assert_eq!(house.findings(), []);
}

#[test]
fn a_zone_with_speakers_needs_a_source_that_exists() {
    let house = House::new(&["a"]);
    let empty = house.state.create_group("Empty", "nowhere");
    assert_eq!(house.findings(), []);
    house.state.set_client_group("a", &empty);
    assert_eq!(house.findings(), found(&[("zone_without_source", &empty)]));
}

#[test]
fn failing_sources_say_why() {
    let house = House::new(&[]);
    house
        .state
        .set_stream_status("radio", StreamStatus::Recovering);
    house.state.note_source_error("radio", "connection refused");
    let now = Instant::now();
    let findings = Diagnosis::new(&house.state, now, WINDOW).findings;
    assert_eq!(findings[0].code, "source_failing");
    assert_eq!(findings[0].evidence["error"], "connection refused");

    // It works again, and it was only one error.
    house
        .state
        .set_stream_status("radio", StreamStatus::Playing);
    assert!(Diagnosis::new(&house.state, now, WINDOW)
        .findings
        .is_empty());
    house.state.note_source_error("radio", "again");
    house.state.note_source_error("radio", "and again");
    let findings = Diagnosis::new(&house.state, now, WINDOW).findings;
    assert_eq!(findings[0].evidence["errors"], 3);
    // Long ago.
    let later = now + WINDOW + Duration::from_secs(5);
    assert!(Diagnosis::new(&house.state, later, WINDOW)
        .findings
        .is_empty());
}

#[test]
fn sources_are_checked_before_they_run() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("music.pcm");
    let path = file.display().to_string();
    let code = |uri: &str| source_problem(uri).map(|(code, _)| code);

    assert_eq!(code(&path), Some("source_path_missing"));
    std::fs::write(&file, "x").unwrap();
    assert_eq!(code(&path), None);
    assert_eq!(
        code(&format!("pipe://{path}.missing?a")),
        Some("source_program_missing")
    );
    assert_eq!(
        code("pipe://no-such-program-anywhere"),
        Some("source_program_missing")
    );
    #[cfg(unix)]
    {
        assert_eq!(
            code(&format!("pipe://{path}?a")),
            Some("source_not_permitted")
        );
        assert_eq!(code("pipe:///bin/sh?-c"), None);
        assert_eq!(code("pipe://sh"), None);
    }
    for fine in ["-", "tcp://127.0.0.1:1", "meta:///a/b"] {
        assert_eq!(code(fine), None, "{fine}");
    }
}

#[test]
fn the_server_itself_is_checked() {
    let codes = |facts: ServerFacts| -> Vec<&'static str> {
        server_findings(&facts).iter().map(|f| f.code).collect()
    };
    let fine = || ServerFacts {
        free_bytes: Some(9 << 30),
        ..Default::default()
    };
    assert!(codes(fine()).is_empty());
    assert!(codes(ServerFacts {
        free_bytes: None,
        ..fine()
    })
    .is_empty());
    assert_eq!(
        codes(ServerFacts {
            free_bytes: Some(90 << 20),
            ..fine()
        }),
        ["disk_low"]
    );
    assert_eq!(
        codes(ServerFacts {
            restart_pending: true,
            ..fine()
        }),
        ["restart_pending"]
    );
}

#[test]
fn a_support_report_contains_no_secrets() {
    for (source, shown) in [
        (
            "pipe:///usr/bin/librespot?-u&me&-p&hunter22",
            "pipe:///usr/bin/librespot?<4 hidden>",
        ),
        ("pipe:///usr/bin/radio", "pipe:///usr/bin/radio"),
        (
            "http://me:pw@host:80/live/KEY?token=x",
            "http://host:80/<hidden>",
        ),
        (
            "tcp://10.0.0.1:4953?mode=server",
            "tcp://10.0.0.1:4953/<hidden>",
        ),
        ("tcp://10.0.0.1:4953", "tcp://10.0.0.1:4953"),
        ("meta:///a/b", "meta:///a/b"),
        ("/tmp/fifo", "/tmp/fifo"),
    ] {
        assert_eq!(redact_source(source), shown);
    }
    let sources = ["pipe:///usr/bin/librespot?-p&hunter22".to_owned()];
    let text = "login with hunter22 failed at https://me:pw@x.org/a?k=1, sorry";
    assert_eq!(
        redact_text(text, &sources),
        "login with <hidden> failed at https://x.org/<hidden> sorry"
    );
}

#[test]
fn a_zone_check_tells_about_every_speaker() {
    let house = House::new(&["a", "b"]);
    let other = house.state.create_group("Other", "radio");
    house.connect("c");
    house.state.set_client_group("c", &other);
    house.play(|id, i| {
        if id == "b" && i % 4 == 0 {
            late()
        } else {
            good()
        }
    });

    let diagnosis = house.diagnosis().for_zone("default");
    let ids: Vec<&str> = diagnosis.speakers.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    let b = &diagnosis.speakers[1];
    assert_eq!(
        (b.intervals, b.late_intervals, b.device_intervals),
        (60, 15, 0)
    );
    assert_eq!(b.stream_id.as_deref(), Some("radio"));
    assert_eq!(diagnosis.findings.len(), 1);
    assert!(house.diagnosis().for_zone(&other).findings.is_empty());
}

#[test]
fn processing_that_a_speaker_refuses_is_named() {
    let house = House::new(&["a", "b"]);
    let revision = house.state.get_client("a").unwrap().dsp.revision;
    let report = DspReport {
        revision,
        active: false,
        latency_us: 0,
        sample_rate: 8000,
        error: Some("8000 Hz is not supported".into()),
    };
    assert!(house.state.report_client_dsp("a", &report));
    let findings = Diagnosis::new(&house.state, Instant::now(), WINDOW).findings;
    let [finding] = &findings[..] else {
        panic!("{findings:?}");
    };
    assert_eq!((finding.code, &*finding.subject.id), ("dsp_failed", "a"));
    assert_eq!(finding.evidence["error"], "8000 Hz is not supported");
}
