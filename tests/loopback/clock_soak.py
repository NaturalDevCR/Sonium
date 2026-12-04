#!/usr/bin/env python3
"""Measure local software playout with two CLI clients and digital silence."""

import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import time
from urllib.request import ProxyHandler, Request, build_opener

REPO = Path(__file__).resolve().parents[2]
CLIENT_NAMES = ("clock-soak-1", "clock-soak-2")
SAMPLE_INTERVAL = 2
HEALTH_WINDOW_SECONDS = 12
SOURCE_BURST_FRAME = 900
SOURCE_BURST_CHUNKS = 15
BUFFER_MS = 1200
PROFILE_TEST_CASES = {"multiroom": ("tcp", 1_000), "resilient": ("rist", 500)}


def emit_burst_pcm():
    """Write 20 ms chunks and insert extra audio duration without delaying the source."""
    chunk = bytes(3_840)
    start = time.monotonic()
    frame = 0
    while True:
        time.sleep(max(0, start + frame * 0.020 - time.monotonic()))
        if frame == SOURCE_BURST_FRAME:
            sys.stdout.buffer.write(chunk * SOURCE_BURST_CHUNKS)
            sys.stdout.buffer.flush()
            print("Submitted 300 ms of extra PCM at the 18-second source mark", file=sys.stderr, flush=True)
        sys.stdout.buffer.write(chunk)
        sys.stdout.buffer.flush()
        frame += 1


def free_ports(transport):
    # Hold the sockets together so the TCP roles cannot choose the same port.
    with ExitStack() as stack:
        ports = []
        kinds = [socket.SOCK_STREAM, socket.SOCK_STREAM]
        if transport != "tcp":
            kinds.append(socket.SOCK_DGRAM)
        for kind in kinds:
            sock = stack.enter_context(socket.socket(type=kind))
            sock.bind(("127.0.0.1", 0))
            ports.append(sock.getsockname()[1])
    media, control, *udp = ports
    return media, control, udp[0] if udp else 0


class Control:
    def __init__(self, port):
        self.url = f"http://127.0.0.1:{port}"
        self.token = None
        self.opener = build_opener(ProxyHandler({}))

    def request(self, path, data=None):
        headers = {"Content-Type": "application/json"}
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        body = json.dumps(data).encode() if data is not None else None
        with self.opener.open(Request(self.url + path, body, headers), timeout=3) as reply:
            if reply.headers.get_content_type() == "application/json":
                return json.load(reply)
            return reply.read().decode()

    def connected(self):
        clients = self.request("/api/clients")
        return {client["hostname"]: client for client in clients if client["status"] == "connected"}


def await_ready(check, message):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except OSError:
            pass
        time.sleep(0.1)
    raise RuntimeError(message)


def child_environment():
    env = {key: value for key, value in os.environ.items() if not key.startswith("SONIUM_")}
    env["RUST_LOG"] = "info"
    return env


def start_process(stack, output, name, command, **kwargs):
    log = stack.enter_context((output / f"{name}.log").open("w", encoding="utf-8"))
    process = subprocess.Popen(
        command, stdout=log, stderr=subprocess.STDOUT, env=child_environment(), **kwargs,
    )
    stack.callback(stop_process, process)
    return process


def stop_process(process):
    if process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


def scrape_integer(metrics, series):
    for row in metrics.splitlines():
        if row.startswith(series + " "):
            return int(float(row[len(series):]))
    return None


def resources(processes):
    names = {process.pid: name for name, process in processes.items()}
    pids = ",".join(str(pid) for pid in names)
    output = subprocess.check_output(["ps", "-p", pids, "-o", "pid=,%cpu=,rss="], text=True)
    return {
        names[int(pid)]: {"cpu_pct": float(cpu), "rss_kib": int(rss)}
        for pid, cpu, rss in (line.split() for line in output.splitlines() if line.strip())
    }


def sampled_audio(clients, names=CLIENT_NAMES):
    return all(
        health.get("playout_sampled") and health.get("clock_uncertainty_us") is not None
        for health in (clients.get(name, {}).get("health") or {} for name in names)
    )


def exercise_recovery(api, processes, restart_client, restart_server, output):
    """Suspend one bridged client past the probe lease, then restart both roles."""
    name, peer = CLIENT_NAMES
    await_ready(lambda: sampled_audio(api.connected()), "Clients did not reach verified playback")
    results = []

    def measure(event, previous, affected, start):
        def ready():
            clients = api.connected()
            return set(clients) == set(CLIENT_NAMES) and sampled_audio(clients) and all(
                (clients[client]["connected_at"] != previous[client]["connected_at"])
                == (client in affected)
                for client in CLIENT_NAMES
            )
        await_ready(ready, f"{event} did not restore sampled playout on expected connections")
        results.append({"fault": event, "recovery_seconds": round(time.monotonic() - start, 3)})
        (output / "recovery.json").write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
        print(f"{event} recovered in {results[-1]['recovery_seconds']:.3f}s", flush=True)

    previous = api.connected()
    process = processes[name]
    process.send_signal(signal.SIGSTOP)
    try:
        time.sleep(6.25)
    finally:
        process.send_signal(signal.SIGCONT)
    measure("expired native probe lease after client pause", previous, {name}, time.monotonic())

    previous = api.connected()
    stop_process(processes[peer])
    await_ready(lambda: set(api.connected()) == {name}, "Client shutdown did not leave its peer connected")
    start = time.monotonic()
    processes[peer] = restart_client(peer)
    measure("client restart", previous, {peer}, start)

    previous = api.connected()
    start = time.monotonic()
    processes["server"], producer = restart_server()
    measure("server shutdown and restart", previous, set(CLIENT_NAMES), start)
    return producer


def collect(api, output, args, media_processes, producer, profile=None):
    transport = args.transport
    expected_mode = "native"
    expected_recovery = "fallback" if args.unavailable_ptp else "normal"
    if args.profile == "resilient":
        clock = api.request("/api/status")["clock"]
        assert clock["configured_mode"] == "system", clock
        assert (clock["effective_mode"], clock["recovery"]) in {
            ("system", "normal"), ("native", "fallback"),
        }, clock
        expected_mode, expected_recovery = clock["effective_mode"], clock["recovery"]

    await_ready(
        lambda: sampled_audio(api.connected()),
        "Two clients did not report sampled output and clock uncertainty. See the logs.",
    )
    baseline_metrics = api.request("/metrics")
    connections = scrape_integer(baseline_metrics, "sonium_total_connections_total")
    health_series = f'sonium_client_health_reports_total{{transport="{transport}"}}'
    baseline_reports = scrape_integer(baseline_metrics, health_series)
    clients = api.connected()
    active_series = (
        f'sonium_client_transport_active{{client_id={json.dumps(client["id"])},transport="{transport}"}}'
        for client in clients.values()
    )
    if connections is None or baseline_reports is None or any(
        scrape_integer(baseline_metrics, series) != 1 for series in active_series
    ):
        raise RuntimeError(f"Server did not report two active {transport} sessions")
    start = time.monotonic()
    deadline = start
    observations_at = {name: 0.0 for name in CLIENT_NAMES}
    report_window = (0.0, baseline_reports)
    manifest = {
        "started_utc": datetime.now(timezone.utc).isoformat(),
        "duration_s": args.seconds,
        "poll_interval_s": SAMPLE_INTERVAL,
        "transport": transport,
        "expected_mode": expected_mode,
        "expected_recovery": expected_recovery,
        "device": args.device,
        "profile": profile["running_selection"] if profile else None,
        "buffer_ms": profile["running"]["buffer_ms"] if profile else BUFFER_MS,
        "chunk_ms": profile["running"]["chunk_ms"] if profile else 20,
        "sample_format": "48000:16:2",
        "platform": {"system": os.uname().sysname, "release": os.uname().release, "arch": os.uname().machine},
        "source": "Paced digital silence with an injected 300 ms burst"
            if args.source_burst else "FFmpeg-paced digital silence",
    }
    (output / "metadata.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"Observing {transport} for {args.seconds}s after both clients report sampled playout", flush=True)
    with (output / "samples.jsonl").open("w", buffering=1, encoding="utf-8") as samples:
        while True:
            if any(proc.poll() is not None for proc in (*media_processes.values(), producer)):
                raise RuntimeError("A Sonium process or the silence source exited")
            clients = api.connected()
            clock = api.request("/api/status")["clock"]
            metrics = api.request("/metrics")
            elapsed = time.monotonic() - start
            sample = {
                "elapsed_s": round(elapsed, 3),
                "clients": {name: client["health"] for name, client in clients.items()},
                "clock_mode": clock["effective_mode"],
                "clock_recovery": clock["recovery"],
                "connections": scrape_integer(metrics, "sonium_total_connections_total"),
                "reports": scrape_integer(metrics, health_series),
                "deadline_misses": scrape_integer(metrics, "sonium_audio_deadline_misses_total"),
                "processes": resources(media_processes),
            }
            print(json.dumps(sample), file=samples)
            if set(clients) != set(CLIENT_NAMES) or sample["connections"] != connections:
                raise RuntimeError(f"Client disconnected or reconnected at {elapsed:.2f}s")
            if (sample["clock_mode"], sample["clock_recovery"]) != (expected_mode, expected_recovery):
                raise RuntimeError(f"Unexpected clock policy at {elapsed:.2f}s")
            for name, last_observed in observations_at.items():
                if sampled_audio(clients, (name,)):
                    observations_at[name] = elapsed
                elif elapsed - last_observed > HEALTH_WINDOW_SECONDS:
                    raise RuntimeError(f"{name} stopped reporting usable timing or sampled playout")
            window_started, previous_reports = report_window
            window_seconds = elapsed - window_started
            if window_seconds >= HEALTH_WINDOW_SECONDS:
                # Each CLI sends one health report every two seconds.
                # Allow a few dropped observations, while rejecting a single reporter's cadence.
                if sample["reports"] is None or sample["reports"] - previous_reports < window_seconds * 0.75:
                    raise RuntimeError(f"Client health report cadence fell below two reporters at {elapsed:.2f}s")
                report_window = (elapsed, sample["reports"])
            if elapsed >= args.seconds:
                break
            deadline = min(start + args.seconds, deadline + SAMPLE_INTERVAL)
            time.sleep(max(0, deadline - time.monotonic()))
    if sample["reports"] is None or sample["reports"] <= baseline_reports:
        raise RuntimeError("No fresh client health reports during the observation window")
    print(f"Completed {elapsed:.2f}s with no reconnects. Results in {output}", flush=True)


def run(args):
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    media, control, udp = free_ports(args.transport)
    api = Control(control)
    # Keep the admin account and server signing key away from exported results.
    with tempfile.TemporaryDirectory(prefix="sonium-clock-", dir="/tmp") as temporary, ExitStack() as stack:
        private = Path(temporary)
        config = private / "server.toml"
        # No reliance on whether the host already has a disciplined system clock.
        # The PTP management socket in this isolated directory cannot be live.
        policy = f'''
[sync]
mode = "ptp_software"
fallback = ["native"]
auto_recover = false
[sync.ptp]
interface = "{'lo' if os.uname().sysname == 'Linux' else 'lo0'}"
uds_path = {json.dumps(str(private / "absent-ptp.sock"))}
''' if args.unavailable_ptp else ""
        if args.profile:
            experimental = "true" if args.profile == "resilient" else "false"
            profile = (f"\n[profile]\nname = {json.dumps(args.profile)}\n"
                       f"version = 1\nallow_experimental = {experimental}\n")
            audio = ""
            transport = f"[server.transport]\nudp_port = {udp}\n"
        else:
            profile = ""
            audio = f"[server.audio]\nbuffer_ms = {BUFFER_MS}\nchunk_ms = 20\n"
            transport = f"[server.transport]\nmode = {json.dumps(args.transport)}\nudp_port = {udp}\n"
        config.write_text(f'''
[server]
bind = "127.0.0.1"
control_bind = "127.0.0.1"
stream_port = {media}
control_port = {control}
mdns = false
{audio}{transport}[[streams]]
id = "default"
source = "-"
codec = "pcm"
silence_on_idle = false
''' + profile + policy, encoding="utf-8")

        server_command = [str(args.server_bin), "--config", str(config)]
        password = secrets.token_urlsafe(24)
        subprocess.run(
            [*server_command, "--init-admin"], input=password, env=child_environment(),
            text=True, check=True, timeout=10,
        )
        def start_server(suffix):
            read_fd, write_fd = os.pipe()
            with os.fdopen(read_fd, "rb") as source, os.fdopen(write_fd, "wb") as sink:
                daemon = start_process(stack, output, "server" + suffix, server_command, stdin=source)
                producer_log = stack.enter_context((output / f"source{suffix}.log").open("w", encoding="utf-8"))
                if args.source_burst:
                    source_command = [sys.executable, str(Path(__file__).resolve()), "--emit-burst-pcm"]
                else:
                    source_command = [
                        "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-re",
                        "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo:n=960",
                        "-f", "s16le", "-acodec", "pcm_s16le", "-",
                    ]
                producer = subprocess.Popen(source_command, stdout=sink, stderr=producer_log)
                stack.callback(stop_process, producer)
            return daemon, producer

        def client_command(instance, name):
            settings = private / f"{name}.toml"
            # The final dot resolves to loopback but keeps network timing probes enabled.
            settings.write_text(f'''
server_host = "localhost."
server_port = {media}
instance = {instance}
client_name = "{name}"
''' + profile + (policy if instance == 2 else ""), encoding="utf-8")
            command = [str(args.client_bin), "--config", str(settings)]
            if args.device:
                command.extend(("--device", args.device))
            return command

        server, producer = start_server("")
        await_ready(lambda: api.request("/health") == "ok", "Sonium control API did not start. See server.log.")
        api.token = api.request("/api/auth/login", {"username": "admin", "password": password})["token"]
        catalog = None
        if args.profile:
            catalog = api.request("/api/config/profiles")
            transport, buffer_ms = PROFILE_TEST_CASES[args.profile]
            assert catalog["running_selection"]["name"] == args.profile, catalog
            assert catalog["running"]["buffer_ms"] == buffer_ms, catalog
            assert catalog["effective"]["transport"] == transport, catalog
        commands = {name: client_command(instance, name) for instance, name in enumerate(CLIENT_NAMES, start=1)}
        processes = {"server": server}
        for name, command in commands.items():
            processes[name] = start_process(stack, output, name, command)

        if args.exercise_recovery:
            def restart_client(name):
                return start_process(stack, output, name + "-restart", commands[name])

            def restart_server():
                stop_process(producer)
                stop_process(processes["server"])
                return start_server("-restart")

            producer = exercise_recovery(api, processes, restart_client, restart_server, output)
        collect(api, output, args, processes, producer, catalog)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path, help="New directory for logs and measurements")
    parser.add_argument("--seconds", type=int, default=600)
    parser.add_argument("--transport", choices=("tcp", "rtp_udp", "rist"))
    parser.add_argument("--device", help="CPAL output-device name or substring")
    parser.add_argument("--server-bin", type=Path, default=REPO / "target/debug/sonium-server")
    parser.add_argument("--client-bin", type=Path, default=REPO / "target/debug/sonium-client")
    parser.add_argument("--unavailable-ptp", action="store_true", help="Exercise explicit native fallback with unavailable PTP")
    parser.add_argument("--exercise-recovery", action="store_true", help="Pause and restart isolated processes before capture")
    parser.add_argument("--profile", choices=PROFILE_TEST_CASES, help="Use a built-in profile on the server and both clients")
    parser.add_argument("--source-burst", action="store_true", help="Insert 300 ms of extra PCM at the 18-second source mark")
    args = parser.parse_args()
    if args.profile:
        transport, _ = PROFILE_TEST_CASES[args.profile]
        if args.unavailable_ptp or (args.transport and args.transport != transport):
            parser.error("--profile uses the preset's clock and transport")
        args.transport = transport
    elif args.transport is None:
        args.transport = "tcp"
    if args.source_burst and args.seconds < 25:
        parser.error("--source-burst requires at least 25 seconds of capture")
    if args.exercise_recovery and not args.unavailable_ptp:
        parser.error("--exercise-recovery requires --unavailable-ptp to exercise probe expiry")
    if args.seconds < 4:
        parser.error("--seconds must be at least four to observe fresh health reports")
    if os.name != "posix":
        parser.error("this harness uses POSIX pipes and ps")
    try:
        socket.getaddrinfo("localhost.", None, type=socket.SOCK_STREAM)
    except socket.gaierror:
        parser.error("localhost. must resolve to loopback to exercise native network timing probes")

    def terminate(_signum, _frame):
        raise SystemExit(143)

    signal.signal(signal.SIGTERM, terminate)
    run(args)


if __name__ == "__main__":
    if sys.argv[1:] == ["--emit-burst-pcm"]:
        emit_burst_pcm()
    else:
        main()
