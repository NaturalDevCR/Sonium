#!/usr/bin/env python3
"""Exercise Sonium's clock configuration and playback on Linux/macOS loopback."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import platform
import secrets
import select
import socket
import struct
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener
from uuid import UUID


LOOPBACK = "127.0.0.1"
TIMEOUT = 10
HEADER = struct.Struct("<HHHiiiiI")
CODEC_HEADER, WIRE_CHUNK, SETTINGS, TIME, HELLO, GROUP_SYNC = 1, 2, 3, 4, 5, 10
PCM = struct.pack("<80h", *range(-40, 40))


def listen_ports():
    with socket.socket() as media, socket.socket() as control:
        media.bind((LOOPBACK, 0))
        control.bind((LOOPBACK, 0))
        return media.getsockname()[1], control.getsockname()[1]


def server_config(media_port, control_port, sync):
    return f"""[server]
bind = "{LOOPBACK}"
control_bind = "{LOOPBACK}"
stream_port = {media_port}
control_port = {control_port}
mdns = false

[[streams]]
id = "default"
source = "-"
codec = "pcm"
chunk_ms = 10
silence_on_idle = false
sample_format = {{ rate = 8000, bits = 16, channels = 1 }}

{sync}
"""


def clock_config(mode, missing_socket, *, fallback=False):
    strict = "false" if fallback else "true"
    lines = ["[sync]", f'mode = "{mode}"', f"strict = {strict}"]
    if fallback:
        lines += ['fallback = ["native"]', "auto_recover = false"]
    if mode.startswith("ptp_"):
        lines += [
            "[sync.ptp]",
            'interface = "lo"',
            f"uds_path = {json.dumps(str(missing_socket))}",
        ]
    if mode == "ptp_hardware":
        lines += ['clock_device = "auto"']
    return "\n".join(lines)


def command(server, config):
    return [str(server), "--config", str(config), "--log", "error"]


def child_environment():
    return {key: value for key, value in os.environ.items() if not key.startswith("SONIUM_")}


def run_command(argv, *, expected=None, stdin=None):
    result = subprocess.run(
        argv,
        env=child_environment(),
        input=stdin,
        stdin=subprocess.DEVNULL if stdin is None else None,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=TIMEOUT,
    )
    if expected is not None:
        assert result.returncode == expected, result.stdout
    return result


def check_configurations(server, config, missing_socket, ports):
    for mode in ("native", "system", "ptp_software", "ptp_hardware"):
        config.write_text(server_config(*ports, clock_config(mode, missing_socket)), encoding="utf-8")
        result = run_command(command(server, config) + ["--check-config"], expected=0)
        assert "configuration is valid" in result.stdout, result.stdout

    invalid = (
        (
            '[sync]\nmode = "system"\nstrict = true\nfallback = ["native"]',
            "requires an external mode with strict = false",
        ),
        ('[sync]\nmode = "ptp_software"', "[sync.ptp] is required"),
        (
            clock_config("ptp_hardware", missing_socket).replace('"auto"', '"/dev/ptp01"'),
            "clock_device must be auto or /dev/ptpN",
        ),
    )
    for sync, diagnostic in invalid:
        config.write_text(server_config(*ports, sync), encoding="utf-8")
        result = run_command(command(server, config) + ["--check-config"])
        assert result.returncode != 0 and diagnostic in result.stdout, result.stdout


def check_strict_startup(server, config, missing_socket, ports, os_name):
    modes = ["ptp_software", "ptp_hardware"]
    if os_name == "Darwin":
        modes.append("system")
    for mode in modes:
        config.write_text(server_config(*ports, clock_config(mode, missing_socket)), encoding="utf-8")
        result = run_command(command(server, config))
        assert result.returncode != 0, f"{mode} started without a required clock: {result.stdout}"
        if os_name == "Darwin":
            diagnostic = (
                "system clock health is unknown"
                if mode == "system"
                else f"{mode} requires LinuxPTP on Linux"
            )
            assert diagnostic in result.stdout, result.stdout
        else:
            diagnostics = ["install LinuxPTP's pmc command", "cannot open management socket"]
            if mode == "ptp_hardware":
                diagnostics.append("does not report usable hardware timestamping")
            assert any(diagnostic in result.stdout for diagnostic in diagnostics), result.stdout


@contextmanager
def running_server(server, config, log):
    with log.open("wb") as output:
        proc = subprocess.Popen(
            command(server, config),
            env=child_environment(),
            stdin=subprocess.PIPE,
            stdout=output,
            stderr=subprocess.STDOUT,
        )
        try:
            try:
                yield proc
            finally:
                if proc.poll() is None:
                    proc.terminate()
                proc.stdin.close()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=2)
        except Exception as error:
            messages = log.read_text(encoding="utf-8", errors="replace")
            raise AssertionError(f"{error}\nServer output:\n{messages[-8_000:]}") from error


def request(port, path, token=None, body=None, *, method=None):
    headers = {"Authorization": f"Bearer {token}"} if token else {}
    data = None
    if isinstance(body, str):
        data = body.encode("utf-8")
        headers["Content-Type"] = "text/plain"
    elif body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    opener = build_opener(ProxyHandler({}))
    req = Request(f"http://{LOOPBACK}:{port}{path}", data=data, headers=headers, method=method)
    with opener.open(req, timeout=2) as reply:
        return reply.read()


def wait_for_api(proc, port):
    deadline = time.monotonic() + TIMEOUT
    while time.monotonic() < deadline and proc.poll() is None:
        try:
            request(port, "/health")
            return
        except HTTPError:
            raise
        except (URLError, OSError):
            time.sleep(0.04)
    raise AssertionError("Server did not expose its loopback health endpoint")


def login(port, username, password):
    return json.loads(request(port, "/api/auth/login", body={
        "username": username,
        "password": password,
    }))


def viewer_clock(port, password):
    user = login(port, "clock-smoke-viewer", password)
    assert user["user"]["role"] == "viewer", user["user"]
    return json.loads(request(port, "/api/status", user["token"]))["clock"]


def send(sock, kind, message_id, payload):
    sent_us = time.time_ns() // 1_000
    sec, usec = divmod(sent_us, 1_000_000)
    sock.sendall(HEADER.pack(kind, message_id, 0, sec, usec, 0, 0, len(payload)) + payload)
    return sent_us


def read_exact(sock, size, deadline):
    data = bytearray()
    while len(data) < size:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("Timed out reading a Sonium frame")
        sock.settimeout(remaining)
        part = sock.recv(size - len(data))
        if not part:
            raise EOFError("Sonium closed the media session")
        data += part
    return data


def receive(sock, deadline):
    fields = HEADER.unpack(read_exact(sock, HEADER.size, deadline))
    size = fields[-1]
    assert size <= 65_536, f"Unexpected loopback payload size: {size}"
    return fields, read_exact(sock, size, deadline)


def verify_peer(proc, port, name, *, group_servo):
    hello = json.dumps({
        "MAC": "", "HostName": name, "Version": "clock-smoke", "ClientName": name,
        "OS": platform.system(), "Arch": platform.machine(), "Instance": 1, "ID": name,
        "SnapStreamProtocolVersion": 2,
    }).encode("utf-8")
    with socket.create_connection((LOOPBACK, port), timeout=TIMEOUT) as sock:
        send(sock, HELLO, 1, struct.pack("<I", len(hello)) + hello)
        sent_us = send(sock, TIME, 42, bytes(8))
        deadline = time.monotonic() + TIMEOUT
        marker = None
        seen = set()
        expected = {CODEC_HEADER, SETTINGS, TIME, WIRE_CHUNK}
        if group_servo:
            expected.add(GROUP_SYNC)
        while not expected.issubset(seen):
            fields, body = receive(sock, deadline)
            kind, _, reference, _, _, received_sec, received_usecs, _ = fields
            if kind == SETTINGS and marker is None:
                length, = struct.unpack_from("<I", body)
                assert length == len(body) - 4, "Incorrect settings JSON length"
                settings = json.loads(body[4:])
                marker = settings["presentation_clock"]
                assert marker["version"] == 1 and marker["mode"] == "native", marker
                assert marker["group_servo"] is group_servo, marker
                assert "system_clock_version" not in settings, settings
                proc.stdin.write(PCM)
                proc.stdin.flush()
            elif kind == TIME:
                assert reference == 42 and len(body) == 8, (fields, body)
                sec, usec = struct.unpack("<ii", body)
                assert received_sec > 0 and 0 <= received_usecs < 1_000_000
                assert sent_us + sec * 1_000_000 + usec == received_sec * 1_000_000 + received_usecs
            elif kind == WIRE_CHUNK:
                sec, usec, length = struct.unpack_from("<iiI", body)
                assert sec > 0 and 0 <= usec < 1_000_000
                assert length == len(PCM) and body[12:] == PCM, "PCM changed in the TCP path"
            elif kind == GROUP_SYNC:
                assert group_servo, "Externally configured fallback emitted legacy GroupSync"
                assert len(body) in (20, 24), "Invalid legacy GroupSync size"
            seen.add(kind)

        if not group_servo:
            quiet_until = time.monotonic() + 0.35
            while (remaining := quiet_until - time.monotonic()) > 0:
                if not select.select([sock], [], [], remaining)[0]:
                    break
                fields, _ = receive(sock, time.monotonic() + 2)
                assert fields[0] != GROUP_SYNC, "Fallback emitted legacy GroupSync"
        return UUID(marker["generation"])


def verify_profile_transition(server, root, config, admin_password):
    media_port, control_port = listen_ports()
    original = server_config(media_port, control_port, "")
    config.write_text(original, encoding="utf-8")
    rollback = config.with_name(config.name + ".profile-rollback")
    with running_server(server, config, root / "profile-preview.log") as proc:
        wait_for_api(proc, control_port)
        token = login(control_port, "admin", admin_password)["token"]
        catalog = json.loads(request(control_port, "/api/config/profiles", token))
        assert len(catalog["profiles"]) == 6, catalog
        assert catalog["running_selection"] is None, catalog
        preview = json.loads(request(control_port, "/api/config/profiles/preview", token, {
            "config": original, "profile": {"name": "multiroom", "version": 1},
        }))
        assert preview["valid"] and preview["requires_restart"], preview
        assert preview["values"]["buffer_ms"] == 1000, preview
        assert config.read_text(encoding="utf-8") == original
        staged = preview["draft"]
        request(control_port, "/api/config/raw", token, staged, method="PUT")
        assert rollback.exists()
        catalog = json.loads(request(control_port, "/api/config/profiles", token))
        assert catalog["running_selection"] is None, catalog

    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as busy_udp:
        busy_udp.bind((LOOPBACK, 0))
        with running_server(server, config, root / "profile-start.log") as proc:
            wait_for_api(proc, control_port)
            assert not rollback.exists()
            token = login(control_port, "admin", admin_password)["token"]
            catalog = json.loads(request(control_port, "/api/config/profiles", token))
            assert catalog["running_selection"]["name"] == "multiroom", catalog
            assert catalog["effective"]["transport"] == "tcp", catalog
            verify_peer(proc, media_port, "multiroom-profile", group_servo=True)
            conflicting = staged + (
                '\n[server.transport]\nmode = "rtp_udp"\n'
                f'udp_port = {busy_udp.getsockname()[1]}\n'
            )
            request(control_port, "/api/config/raw", token, conflicting, method="PUT")
            assert rollback.exists()

        failure = run_command(command(server, config))
        assert failure.returncode != 0, failure.stdout
        assert "restored previous configuration" in failure.stdout, failure.stdout
        assert config.read_text(encoding="utf-8") == staged
        assert not rollback.exists()

    with running_server(server, config, root / "profile-restored.log") as proc:
        wait_for_api(proc, control_port)
        verify_peer(proc, media_port, "restored-profile", group_servo=True)


def smoke(server, root, os_name):
    config = root / "server.toml"
    missing_socket = root / "absent-ptp4l.sock"
    ports = listen_ports()
    check_configurations(server, config, missing_socket, ports)

    admin_password = secrets.token_urlsafe(24)
    viewer_password = secrets.token_urlsafe(24)
    config.write_text(server_config(*ports, clock_config("native", missing_socket)), encoding="utf-8")
    run_command(command(server, config) + ["--init-admin"], expected=0, stdin=admin_password + "\n")
    check_strict_startup(server, config, missing_socket, ports, os_name)
    assert not missing_socket.exists()

    generations = []
    for mode in ("native", "ptp_software"):
        fallback = mode != "native"
        media_port, control_port = listen_ports()
        sync = clock_config(mode, missing_socket, fallback=fallback)
        config.write_text(server_config(media_port, control_port, sync), encoding="utf-8")
        with running_server(server, config, root / f"{mode}.log") as proc:
            wait_for_api(proc, control_port)
            if not fallback:
                try:
                    request(control_port, "/api/status")
                except HTTPError as error:
                    assert error.code == 401, error
                else:
                    raise AssertionError("Clock status was readable without viewer authentication")
                admin = login(control_port, "admin", admin_password)
                request(control_port, "/api/users", admin["token"], {
                    "username": "clock-smoke-viewer",
                    "password": viewer_password,
                    "role": "viewer",
                })
            clock = viewer_clock(control_port, viewer_password)
            assert clock["configured_mode"] == mode and clock["effective_mode"] == "native", clock
            assert clock["state"] == "native" and clock["uncertainty_us"] is None, clock
            assert clock["recovery"] == ("fallback" if fallback else "normal"), clock
            assert clock["fallback_total"] == int(fallback), clock
            if fallback:
                providers = {provider["mode"]: provider for provider in clock["providers"]}
                primary_status = "unsupported" if os_name == "Darwin" else "unavailable"
                assert providers[mode]["status"] == primary_status, providers
                assert providers["native"]["authorized"], providers
                assert clock["fallback_history"][-1]["from"] == mode, clock
                assert clock["fallback_history"][-1]["to"] == "native", clock
                assert clock["phc_device"] is None and clock["grandmaster"] is None, clock
            first = verify_peer(proc, media_port, f"{mode}-first", group_servo=not fallback)
            second = verify_peer(proc, media_port, f"{mode}-second", group_servo=not fallback)
            assert first == second, f"{mode} rotated a healthy generation across connections"
            generations.append(first)
    assert generations[0] != generations[1], "Fresh server startup reused a generation identifier"
    verify_profile_transition(server, root, config, admin_password)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--server",
        type=Path,
        default=Path(__file__).resolve().parents[2] / "target/debug/sonium-server",
        help="path to an already built sonium-server binary",
    )
    args = parser.parse_args()
    if not __debug__:
        parser.error("run without -O or PYTHONOPTIMIZE so assertions are checked")
    os_name = platform.system()
    if os_name not in {"Linux", "Darwin"}:
        parser.error("this deployment smoke test supports Linux and macOS")
    with tempfile.TemporaryDirectory(prefix="sonium-clock-", dir="/tmp") as directory:
        smoke(args.server.resolve(strict=True), Path(directory), os_name)
    print("Clock configuration, strict failure, native TCP PCM, authorized fallback, and profile startup rollback passed.")


if __name__ == "__main__":
    main()
