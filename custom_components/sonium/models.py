from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Optional, Self


@dataclass
class HealthReport:
    underrun_count: int = 0
    overrun_count: int = 0
    jitter_ms: float = 0.0
    buffer_depth_ms: float = 0.0
    latency_ms: float = 0.0
    clock_uncertainty_us: int | None = None

    @classmethod
    def from_dict(cls, d: dict) -> HealthReport:
        return cls(
            underrun_count=d.get("underrun_count", 0),
            overrun_count=d.get("overrun_count", 0),
            jitter_ms=d.get("jitter_ms", 0.0),
            buffer_depth_ms=d.get("buffer_depth_ms", 0.0),
            latency_ms=d.get("latency_ms", 0.0),
            clock_uncertainty_us=d.get("clock_uncertainty_us"),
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
class SoniumStream:
    id: str
    display_name: Optional[str]
    codec: str
    format: str
    source: str
    status: str
    recovery: Optional[StreamRecovery] = None

    @property
    def name(self) -> str:
        return self.display_name or self.id

    @classmethod
    def from_dict(cls, d: dict) -> SoniumStream:
        recovery = StreamRecovery.from_dict(d["recovery"]) if d.get("recovery") else None
        return cls(
            id=d["id"],
            display_name=d.get("display_name") or None,
            codec=d.get("codec", ""),
            format=d.get("format", ""),
            source=d.get("source", ""),
            status=d.get("status", "idle"),
            recovery=recovery,
        )


@dataclass(frozen=True)
class ClockStatus:
    configured_mode: str
    effective_mode: str | None
    state: str
    recovery: str
    uncertainty_us: int | None = None
    holdover_ms: int | None = None
    last_sync_age_ms: int | None = None
    warning: str | None = None

    @classmethod
    def from_status(cls, status: dict[str, Any] | None) -> Self | None:
        clock = status.get("clock") if isinstance(status, dict) else None
        if not isinstance(clock, dict):
            return None
        configured_mode = clock.get("configured_mode")
        state = clock.get("state")
        recovery = clock.get("recovery")
        if not (
            isinstance(configured_mode, str)
            and isinstance(state, str)
            and isinstance(recovery, str)
        ):
            return None
        return cls(
            configured_mode=configured_mode,
            effective_mode=clock.get("effective_mode"),
            state=state,
            recovery=recovery,
            uncertainty_us=clock.get("uncertainty_us"),
            holdover_ms=clock.get("holdover_ms"),
            last_sync_age_ms=clock.get("last_sync_age_ms"),
            warning=clock.get("warning"),
        )


@dataclass
class SoniumData:
    clients: dict[str, SoniumClient] = field(default_factory=dict)
    groups: dict[str, SoniumGroup] = field(default_factory=dict)
    streams: dict[str, SoniumStream] = field(default_factory=dict)
    clock: ClockStatus | None = None
