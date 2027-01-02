from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime
from typing import Optional


@dataclass
class HealthReport:
    underrun_count: int = 0
    overrun_count: int = 0
    jitter_ms: float = 0.0
    buffer_depth_ms: float = 0.0
    latency_ms: float = 0.0

    @classmethod
    def from_dict(cls, d: dict) -> HealthReport:
        return cls(
            underrun_count=d.get("underrun_count", 0),
            overrun_count=d.get("overrun_count", 0),
            jitter_ms=d.get("jitter_ms", 0.0),
            buffer_depth_ms=d.get("buffer_depth_ms", 0.0),
            latency_ms=d.get("latency_ms", 0.0),
        )


@dataclass
class SoniumClient:
    id: str
    hostname: str
    display_name: Optional[str]
    volume: int
    muted: bool
    latency_ms: int
    group_id: str
    status: str
    client_name: str
    os: str
    arch: str
    remote_addr: str
    health: Optional[HealthReport] = None
    # Active one-shot media (announcement / TTS) playing on this client.
    media_id: Optional[str] = None
    media_url: Optional[str] = None
    # Playback of another application this client plays instead of its zone's
    # source; also the id of its stream.
    playback_id: Optional[str] = None

    @property
    def name(self) -> str:
        return self.display_name or self.hostname

    @classmethod
    def from_dict(cls, d: dict) -> SoniumClient:
        health = None
        if d.get("health"):
            health = HealthReport.from_dict(d["health"])
        return cls(
            id=d["id"],
            hostname=d["hostname"],
            display_name=d.get("display_name") or None,
            volume=d.get("volume", 100),
            muted=d.get("muted", False),
            latency_ms=d.get("latency_ms", 0),
            group_id=d.get("group_id", "default"),
            status=d.get("status", "disconnected"),
            client_name=d.get("client_name", "Sonium Client"),
            os=d.get("os", ""),
            arch=d.get("arch", ""),
            remote_addr=d.get("remote_addr", ""),
            health=health,
            playback_id=d.get("playback_id"),
        )


@dataclass
class SoniumGroup:
    id: str
    name: str
    stream_id: str
    client_ids: list[str] = field(default_factory=list)

    @classmethod
    def from_dict(cls, d: dict) -> SoniumGroup:
        return cls(
            id=d["id"],
            name=d["name"],
            stream_id=d.get("stream_id", ""),
            client_ids=list(d.get("client_ids", [])),
        )


@dataclass
class StreamRecovery:
    attempt: int
    retry_in_ms: int

    @classmethod
    def from_dict(cls, d: dict) -> StreamRecovery:
        return cls(
            attempt=int(d.get("attempt", 0)),
            retry_in_ms=int(d.get("retry_in_ms", 0)),
        )


@dataclass
class StreamMetadata:
    """What a stream is playing, as published to the server."""

    title: Optional[str] = None
    artist: Optional[str] = None
    album: Optional[str] = None
    artwork_url: Optional[str] = None
    duration_ms: Optional[int] = None
    position_ms: Optional[int] = None
    position_updated_at: Optional[datetime] = None

    @classmethod
    def from_dict(cls, d: dict) -> StreamMetadata:
        updated_at = d.get("position_updated_at")
        return cls(
            title=d.get("title"),
            artist=d.get("artist"),
            album=d.get("album"),
            artwork_url=d.get("artwork_url"),
            duration_ms=d.get("duration_ms"),
            position_ms=d.get("position_ms"),
            position_updated_at=datetime.fromisoformat(updated_at) if updated_at else None,
        )


@dataclass
class SoniumStream:
    id: str
    display_name: Optional[str]
    codec: str
    format: str
    source: str
    status: str
    recovery: Optional[StreamRecovery] = None
    # Missing on servers that do not publish it.
    metadata: Optional[StreamMetadata] = None

    @property
    def name(self) -> str:
        return self.display_name or self.id

    @classmethod
    def from_dict(cls, d: dict) -> SoniumStream:
        recovery = StreamRecovery.from_dict(d["recovery"]) if d.get("recovery") else None
        metadata = StreamMetadata.from_dict(d["metadata"]) if d.get("metadata") else None
        return cls(
            id=d["id"],
            display_name=d.get("display_name") or None,
            codec=d.get("codec", ""),
            format=d.get("format", ""),
            source=d.get("source", ""),
            status=d.get("status", "idle"),
            recovery=recovery,
            metadata=metadata,
        )


@dataclass
class SoniumData:
    clients: dict[str, SoniumClient] = field(default_factory=dict)
    groups: dict[str, SoniumGroup] = field(default_factory=dict)
    streams: dict[str, SoniumStream] = field(default_factory=dict)
    # Streams of other applications, by playback. Not selectable as a source.
    playback_streams: dict[str, SoniumStream] = field(default_factory=dict)

    def stream(self, stream_id: Optional[str]) -> Optional[SoniumStream]:
        """Any stream, whether it is a source or a playback."""
        return self.streams.get(stream_id) or self.playback_streams.get(stream_id)

    def client_stream_id(self, client: SoniumClient) -> Optional[str]:
        """What a client plays, apart from announcements."""
        group = self.groups.get(client.group_id)
        return client.playback_id or (group.stream_id if group else None)

    def group_stream_id(self, group: SoniumGroup) -> str:
        """What a zone plays: a playback all its online clients share, else its source."""
        clients = [self.clients[cid] for cid in group.client_ids if cid in self.clients]
        playing = {c.playback_id for c in clients if c.status == "connected"}
        return (playing.pop() if len(playing) == 1 else None) or group.stream_id
