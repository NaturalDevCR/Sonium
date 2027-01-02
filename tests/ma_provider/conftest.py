"""
A real Music Assistant and a real Sonium server, with speakers that note what they hear.

Needs the requirements of Music Assistant 2.11, ffmpeg and a built `sonium-server`
(`cargo build -p sonium-server`, or its path in SONIUM_SERVER_BIN).
See providers/sonium/README.md for how to run these tests.
"""

from __future__ import annotations

import array
import asyncio
import contextlib
import json
import math
import os
import shutil
import socket
import struct
import time
import wave
from collections.abc import AsyncGenerator, Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any

import aiohttp
import pytest
from aiohttp import web

if TYPE_CHECKING:
    from music_assistant.mass import MusicAssistant

pytest_plugins = ["music_assistant.testing"]

REPOSITORY = Path(__file__).parents[2]
PASSWORD = "correct-horse-battery"
HEADER = struct.Struct("<HHHiiiiI")
CODEC_HEADER, WIRE_CHUNK, SERVER_SETTINGS, HELLO = 1, 2, 3, 5


async def until(what: str, done: Callable[[], Any], timeout: float = 10) -> Any:
    """Wait until `done` returns something true, and return that."""
    deadline = time.monotonic() + timeout
    while not (result := done()):
        assert time.monotonic() < deadline, f"timed out: {what}"
        await asyncio.sleep(0.02)
    return result


def free_port() -> int:
    """Return a TCP port nobody listens on."""
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


class Speaker:
    """A Sonium client that keeps the level and the time of every chunk it gets."""

    def __init__(self, client_id: str) -> None:
        """Initialize the speaker."""
        self.client_id = client_id
        self.chunks: list[tuple[float, int, int]] = []  # arrival, play time (us), peak
        self._task: asyncio.Task[None] | None = None

    async def connect(self, port: int) -> None:
        """Connect and keep receiving."""
        reader, writer = await asyncio.open_connection("127.0.0.1", port)
        hello = json.dumps(
            {
                "MAC": "",
                "HostName": self.client_id,
                "Version": "1",
                "ClientName": "Sonium",
                "OS": "linux",
                "Arch": "x86_64",
                "Instance": 1,
                "ID": self.client_id,
                "SnapStreamProtocolVersion": 2,
            }
        ).encode()
        payload = struct.pack("<I", len(hello)) + hello
        now = time.time()
        header = HEADER.pack(HELLO, 0, 0, int(now), int(now % 1 * 1e6), 0, 0, len(payload))
        writer.write(header + payload)
        self._task = asyncio.create_task(self._receive(reader, writer))

    async def disconnect(self) -> None:
        """Drop the connection."""
        if self._task:
            self._task.cancel()
            await asyncio.gather(self._task, return_exceptions=True)
            self._task = None

    async def _receive(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        try:
            while True:
                header = HEADER.unpack(await reader.readexactly(HEADER.size))
                payload = await reader.readexactly(header[-1])
                if header[0] == WIRE_CHUNK:
                    sec, usec, size = struct.unpack_from("<iiI", payload)
                    pcm = array.array("h", payload[12 : 12 + size])
                    peak = max(map(abs, pcm), default=0)
                    self.chunks.append((time.time(), sec * 1_000_000 + usec, peak))
        except asyncio.IncompleteReadError, ConnectionError:
            pass
        finally:
            writer.close()

    def level(self, seconds: float = 0.2) -> int:
        """Return the peak level received in the last moments."""
        since = time.time() - seconds
        return max((peak for at, _, peak in self.chunks if at >= since), default=0)


class Sonium:
    """A running Sonium server."""

    def __init__(self, folder: Path, session: aiohttp.ClientSession) -> None:
        """Initialize the server."""
        self.folder = folder
        self.port = free_port()
        self.stream_port = free_port()
        self.session = session
        self.speakers: list[Speaker] = []
        self._token = ""
        self._process: asyncio.subprocess.Process | None = None

    async def start(self) -> None:
        """Start the server and log in."""
        if not (binary := os.environ.get("SONIUM_SERVER_BIN")):
            built = [*REPOSITORY.glob("target/*/sonium-server")]
            binary = max(built, key=lambda path: path.stat().st_mtime, default=None)
        assert binary, "build sonium-server first: cargo build -p sonium-server"
        config = self.folder / "sonium.toml"
        if not config.exists():
            os.mkfifo(self.folder / "zone.fifo")
            config.write_text(
                f"""
                [server]
                bind = "127.0.0.1"
                control_bind = "127.0.0.1"
                stream_port = {self.stream_port}
                control_port = {self.port}
                mdns = false
                [server.audio]
                buffer_ms = 300
                [[streams]]
                id = "default"
                source = "{self.folder / "zone.fifo"}"
                codec = "pcm"
                """
            )
            init = await asyncio.create_subprocess_exec(
                binary,
                "--config",
                config,
                "--init-admin",
                cwd=self.folder,
                stdin=asyncio.subprocess.PIPE,
            )
            await init.communicate(f"{PASSWORD}\n".encode())
        with (self.folder / "server.log").open("ab") as log:
            self._process = await asyncio.create_subprocess_exec(
                binary, "--config", config, cwd=self.folder, stdout=log, stderr=log
            )
        for _ in range(200):
            with contextlib.suppress(aiohttp.ClientError):
                login = {"username": "admin", "password": PASSWORD}
                self._token = (await self.api("POST", "/auth/login", login))["token"]
                return
            await asyncio.sleep(0.05)
        raise AssertionError((self.folder / "server.log").read_text())

    async def stop(self) -> None:
        """Stop the server."""
        if self._process:
            self._process.terminate()
            await self._process.wait()
            self._process = None

    async def api(self, method: str, path: str, body: Any = None) -> Any:
        """Call the control API as an administrator."""
        headers = {"Authorization": f"Bearer {self._token}"} if self._token else {}
        url = f"http://127.0.0.1:{self.port}/api{path}"
        async with self.session.request(method, url, json=body, headers=headers) as response:
            assert response.status < 400, f"{response.status}: {await response.text()}"
            return await response.json() if response.content_type == "application/json" else None

    async def speaker(self, client_id: str) -> Speaker:
        """Connect a speaker."""
        speaker = Speaker(client_id)
        self.speakers.append(speaker)
        await speaker.connect(self.stream_port)
        return speaker

    async def client(self, client_id: str) -> dict[str, Any]:
        """Return what the server reports about a speaker."""
        clients = await self.api("GET", "/clients")
        return next(c for c in clients if c["id"] == client_id)


@pytest.fixture
async def session() -> AsyncGenerator[aiohttp.ClientSession]:
    """Return an HTTP session."""
    async with aiohttp.ClientSession() as http:
        yield http


@pytest.fixture
async def sonium(tmp_path: Path, session: aiohttp.ClientSession) -> AsyncGenerator[Sonium]:
    """Start a Sonium server of its own."""
    folder = tmp_path / "sonium"
    folder.mkdir()
    server = Sonium(folder, session)
    await server.start()
    try:
        yield server
    finally:
        for speaker in server.speakers:
            await speaker.disconnect()
        await server.stop()


@pytest.fixture
async def music(tmp_path: Path) -> AsyncGenerator[str]:
    """Serve tone.wav (20 s) and ding.wav (1 s) and return the address of their folder."""
    assert shutil.which("ffmpeg"), "ffmpeg is required"
    folder = tmp_path / "music"
    folder.mkdir()
    for name, seconds, peak in (("tone", 20, 8000), ("ding", 1, 20000)):
        samples = array.array(
            "h",
            (
                value
                for n in range(48_000 * seconds)
                for value in [int(peak * math.sin(n * math.tau * 440 / 48_000))] * 2
            ),
        )
        with wave.open(str(folder / f"{name}.wav"), "wb") as file:
            file.setparams((2, 2, 48_000, 0, "NONE", ""))
            file.writeframes(samples.tobytes())
    app = web.Application()
    app.router.add_static("/", folder)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    try:
        yield f"http://127.0.0.1:{runner.addresses[0][1]}"
    finally:
        await runner.cleanup()


def login_values(sonium: Sonium, **changes: Any) -> dict[str, Any]:
    """Return what the user enters in the setup form."""
    return {
        "host": "127.0.0.1",
        "port": sonium.port,
        "username": "admin",
        "password": PASSWORD,
        "ssl": False,
        **changes,
    }


@pytest.fixture
async def provider(mass: MusicAssistant, sonium: Sonium) -> AsyncGenerator[Any]:
    """Set up the provider for two speakers, kitchen and office."""
    for name in ("kitchen", "office"):
        await sonium.speaker(name)
    step = await mass.config.setup_provider("sonium")
    step = await mass.config.submit_setup_flow(step.flow_id, login_values(sonium))
    step = (
        await until(
            "set up",
            lambda: (s := mass.config._get_flow(step.flow_id).session.current_step).result and s,
        )
        if not step.result
        else step
    )
    instance = mass.get_provider(step.result["instance_id"])

    def ready() -> bool:
        players = [
            protocol.player for protocol in mass.players.iter_protocols(instance.instance_id)
        ]
        return len(players) == 2 and all(
            player
            and player.available
            and player.can_group_with
            and mass.player_queues.get(player.player_id)
            for player in players
        )

    await until("speakers", ready)
    yield instance
