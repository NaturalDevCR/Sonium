"""The Sonium provider: one player for every speaker of a Sonium server."""

from __future__ import annotations

import asyncio
from collections import deque
from typing import TYPE_CHECKING, Any, cast

from music_assistant_models.errors import LoginFailed, SetupFailedError

from music_assistant.models.player_provider import PlayerProvider

from .client import SoniumAuthError, SoniumClient, SoniumError
from .constants import CONF_HOST, CONF_PASSWORD, CONF_PORT, CONF_SSL, CONF_USERNAME
from .player import SoniumPlayer

RECONNECT_DELAY = 2
MAX_RECONNECT_DELAY = 60

if TYPE_CHECKING:
    from collections.abc import Iterator


class SoniumProvider(PlayerProvider):
    """Keeps the players in step with the speakers of a Sonium server."""

    client: SoniumClient
    connected = False

    async def handle_async_init(self) -> None:
        """Log in, so a wrong address or account shows while setting up."""
        # ended playbacks and announcements, as an event can overtake the answer with its id
        self.finished: deque[str] = deque(maxlen=64)
        self.announcements: dict[str, asyncio.Event] = {}
        self._events_task: asyncio.Task[None] | None = None
        host = str(self.get_setup_value(CONF_HOST)).strip()
        if ":" in host and not host.startswith("["):
            host = f"[{host}]"  # a bare IPv6 address
        scheme = "https" if self.get_setup_value(CONF_SSL) else "http"
        self.client = SoniumClient(
            self.mass.http_session,
            f"{scheme}://{host}:{self.get_setup_value(CONF_PORT)}",
            str(self.get_setup_value(CONF_USERNAME)),
            str(self.get_setup_value(CONF_PASSWORD) or ""),
        )
        try:
            user = await self.client.login()
        except SoniumAuthError as err:
            msg = "Sonium does not accept this username and password"
            raise LoginFailed(
                msg, translation_key="login_failed", translation_owner=self.translation_owner
            ) from err
        except SoniumError as err:
            msg = f"Could not connect to Sonium at {host}: {err}"
            raise SetupFailedError(
                msg,
                translation_key="connect_failed",
                translation_owner=self.translation_owner,
                translation_args=[host, str(err)],
            ) from err
        if user["role"] not in ("operator", "admin"):
            msg = "This Sonium account may only look: use one with the operator role"
            raise LoginFailed(
                msg, translation_key="operator_required", translation_owner=self.translation_owner
            )

    async def loaded_in_mass(self) -> None:
        """Start to follow the server."""
        self._events_task = self.mass.create_task(self._follow_server())

    async def unload(self, is_removed: bool = False) -> None:
        """Stop following the server; the players release their speakers as they detach."""
        if self._events_task:
            self._events_task.cancel()
            await asyncio.gather(self._events_task, return_exceptions=True)
        for player in list(self.speakers()):
            await self.mass.players.unregister(player.protocol_id)

    async def discover_players(self) -> None:
        """Offer the speakers that have no player (any more)."""
        if self.connected:
            await self._load_speakers()

    def speakers(self) -> Iterator[SoniumPlayer]:
        """Iterate over the players of this provider."""
        for protocol in self.mass.players.iter_protocols(self.instance_id):
            yield cast("SoniumPlayer", protocol)

    def speaker(self, client_id: str) -> SoniumPlayer | None:
        """Return the player of a Sonium client."""
        return cast("SoniumPlayer | None", self.get_protocol(self.protocol_id(client_id)))

    def protocol_id(self, client_id: str) -> str:
        """Return the player id of a Sonium client."""
        return f"sonium_{client_id}"

    async def _follow_server(self) -> None:
        """Keep the players up to date, connecting again whenever the connection is lost."""
        delay = RECONNECT_DELAY
        while True:
            try:
                async for event in self.client.events():
                    if event is None:
                        # events that arrive while this loads wait, so no change is missed
                        self.connected = True
                        await self._load_speakers()
                        delay = RECONNECT_DELAY
                    else:
                        await self._handle_event(event)
                self.logger.info("Connection to Sonium closed")
            except SoniumError as err:
                self.logger.warning("Connection to Sonium failed: %s", err)
            except Exception:
                self.logger.exception("Could not handle an update of Sonium")
            self.connected = False
            for announcement in self.announcements.values():
                announcement.set()
            for player in self.speakers():
                player.update_state()
            await asyncio.sleep(delay)
            delay = min(delay * 2, MAX_RECONNECT_DELAY)

    async def _load_speakers(self) -> None:
        """Register a player for every speaker and bring the known ones up to date."""
        clients = await self.client.get("/clients")
        playbacks = {playback["id"]: playback for playback in await self.client.get("/playbacks")}
        for client in clients:
            await self._update_speaker(client)
        known = {self.protocol_id(client["id"]) for client in clients}
        for player in list(self.speakers()):
            if player.protocol_id not in known:
                await self.mass.players.remove_protocol(player.protocol_id)
            elif player.playback_id and player.playback_id not in playbacks:
                player.playback_finished()

    async def _update_speaker(self, client: dict[str, Any]) -> None:
        """Take over what the server reports about a speaker."""
        if player := self.speaker(client["id"]):
            player.update_client(client)
            return
        protocol_id = self.protocol_id(client["id"])
        if self.mass.players.wants_protocol(protocol_id):
            await self.mass.players.register(SoniumPlayer(self, protocol_id, client))

    async def _handle_event(self, event: dict[str, Any]) -> None:
        """Handle an event of the server."""
        match event["type"]:
            case "client_connected":
                await self._update_speaker(event["client"])
            case "client_disconnected":
                self._change_speaker(event, status="disconnected")
            case "client_renamed":
                self._change_speaker(event, display_name=event["display_name"])
            case "volume_changed":
                self._change_speaker(event, volume=event["volume"], muted=event["muted"])
            case "client_playback_changed":
                self._change_speaker(event, playback_id=event["playback_id"])
            case "client_deleted":
                await self.mass.players.remove_protocol(self.protocol_id(event["client_id"]))
            case "playback_started":
                for player in self.speakers():
                    if player.playback_id == event["playback"]["id"]:
                        player.playback_started(event["playback"]["elapsed_ms"])
            case "playback_finished":
                self.finished.append(event["playback_id"])
                for player in self.speakers():
                    if player.playback_id == event["playback_id"]:
                        player.playback_finished(event.get("error"))
            case "media_finished":
                self.finished.append(event["media_id"])
                if announcement := self.announcements.get(event["media_id"]):
                    announcement.set()

    def _change_speaker(self, event: dict[str, Any], **changes: Any) -> None:
        """Apply changes to the speaker an event is about."""
        if player := self.speaker(event["client_id"]):
            player.update_client({**player.client, **changes})
