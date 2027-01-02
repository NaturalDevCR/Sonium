"""A speaker of a Sonium server."""

from __future__ import annotations

import asyncio
import time
from typing import TYPE_CHECKING, Any, cast

from music_assistant_models.enums import ContentType, PlaybackState, PlayerFeature
from music_assistant_models.errors import PlayerCommandFailed

from music_assistant.constants import PlaybackMethod
from music_assistant.models.player_protocol import (
    NativeAnnouncementUnavailable,
    PlayableFormat,
    PlayerProtocol,
    playable_formats_for,
)

from .client import SoniumError, SoniumNotFoundError

if TYPE_CHECKING:
    from music_assistant_models.player import PlayerMedia

    from .provider import SoniumProvider

# Sonium streams 16-bit audio to its speakers; its server resamples where needed
FORMATS = [(44100, 16), (48000, 16)]
# a position that differs less than this from the published one is the same playback
SEEK_TOLERANCE = 2.0
# the longest an announcement can take before Music Assistant goes on
ANNOUNCEMENT_TIMEOUT = 300


class SoniumPlayer(PlayerProtocol):
    """
    One speaker, which can lead others.

    The leader of a group holds the playback (one audio stream of the Sonium server) that
    all its members play. Zones in Sonium stay as they are: while a playback runs its
    speakers leave the source of their zone, and return to it afterwards.
    """

    def __init__(self, provider: SoniumProvider, protocol_id: str, client: dict[str, Any]) -> None:
        """
        Initialize the player.

        :param provider: The provider.
        :param protocol_id: The id of this player.
        :param client: What the Sonium server reports about the speaker.
        """
        super().__init__(provider, protocol_id)
        self._sonium = provider
        self.client = client
        # the playback this speaker leads
        self.playback_id: str | None = None
        # the players that follow this one, by protocol id
        self.members: list[str] = []
        self._published: tuple[dict[str, Any], float] | None = None
        self._attr_supported_features = {
            PlayerFeature.PLAY_MEDIA,
            PlayerFeature.VOLUME_SET,
            PlayerFeature.VOLUME_MUTE,
            PlayerFeature.SET_MEMBERS,
            PlayerFeature.PLAY_ANNOUNCEMENT,
        }
        self._attr_can_group_with = {provider.instance_id}
        self._attr_device_info.manufacturer = "Sonium"
        self._attr_device_info.model = f"{client['os']} {client['arch']}"

    @property
    def name(self) -> str:
        """Return the name of the speaker."""
        return str(self.client.get("display_name") or self.client["hostname"])

    @property
    def available(self) -> bool:
        """Return if the speaker is connected."""
        return self._sonium.connected and self.client["status"] == "connected"

    @property
    def volume_level(self) -> int:
        """Return the volume."""
        return int(self.client["volume"])

    @property
    def volume_muted(self) -> bool:
        """Return if the speaker is muted."""
        return bool(self.client["muted"])

    @property
    def group_members(self) -> list[str]:
        """Return this speaker and those that follow it, nothing without any."""
        return [self.protocol_id, *self.members] if self.members else []

    @property
    def playback_methods(self) -> set[PlaybackMethod]:
        """Return how a queue is played: as one stream, so tracks follow without a gap."""
        return {PlaybackMethod.CONTINUOUS}

    @property
    def playable_formats(self) -> list[PlayableFormat]:
        """Return the formats the server is sent."""
        return playable_formats_for((ContentType.FLAC,), FORMATS)

    @property
    def client_id(self) -> str:
        """Return the id of the speaker on the Sonium server."""
        return str(self.client["id"])

    def update_client(self, client: dict[str, Any]) -> None:
        """Take over what the server reports about the speaker."""
        left = self.client.get("playback_id")
        self.client = client
        if left and left != client.get("playback_id"):
            self._left_playback(left)
        self.update_state()

    def playback_started(self, elapsed_ms: int) -> None:
        """Note when listeners hear the start, which is later than now."""
        self._attr_elapsed_time = 0
        self._attr_elapsed_time_last_updated = time.time() - elapsed_ms / 1000
        # forced, as a correction of less than a second is ignored otherwise
        self.update_state(force_update=True)
        self.on_player_media_updated()

    def playback_finished(self, error: str | None = None) -> None:
        """Handle the end of the playback this speaker leads."""
        if error:
            self.logger.warning("Playback on %s failed: %s", self.display_name, error)
        self.playback_id = None
        self._published = None
        self._attr_playback_state = PlaybackState.IDLE
        self._attr_current_media = None
        self._attr_active_source = None
        self._attr_elapsed_time = None
        self._attr_elapsed_time_last_updated = None
        self.update_state()

    async def play_media(self, media: PlayerMedia) -> None:
        """Play on this speaker and its members, in place of what they play."""
        url = await self.mass.streams.resolve_stream_url(self.protocol_id, media)
        try:
            playback = await self._sonium.client.start_playback(
                url, "Music Assistant", [self.client_id, *map(self._client_id_of, self.members)]
            )
        except SoniumError as err:
            msg = f"Sonium could not play on {self.display_name}: {err}"
            raise PlayerCommandFailed(msg) from err
        self.playback_id = playback["id"]
        self._published = None
        self._attr_playback_state = PlaybackState.PLAYING
        self._attr_current_media = media
        self._attr_active_source = media.source_id
        self._attr_elapsed_time = 0
        self._attr_elapsed_time_last_updated = time.time()
        if self.playback_id in self._sonium.finished:
            self.playback_finished()
            return
        self.update_state()

    async def stop(self) -> None:
        """Return the speakers to the source of their zone."""
        try:
            await self.release()
        except SoniumError as err:
            msg = f"Sonium could not stop {self.display_name}: {err}"
            raise PlayerCommandFailed(msg) from err

    async def release(self) -> None:
        """End the playback this speaker leads, if any."""
        if playback_id := self.playback_id:
            self.playback_finished()
            await self._sonium.client.stop_playback(playback_id)

    async def on_detach(self) -> None:
        """Return the speakers to their zone when this player goes away."""
        await super().on_detach()
        try:
            await self.release()
        except SoniumError as err:
            self.logger.debug("Could not stop %s: %s", self.display_name, err)

    async def volume_set(self, volume_level: int) -> None:
        """Set the volume."""
        await self._set_volume(volume_level, self.volume_muted)

    async def volume_mute(self, muted: bool) -> None:
        """Mute or unmute the speaker."""
        await self._set_volume(self.volume_level, muted)

    async def set_members(
        self,
        player_ids_to_add: list[str] | None = None,
        player_ids_to_remove: list[str] | None = None,
    ) -> None:
        """Let speakers follow this one or leave it, without interrupting the others."""
        remove = [member for member in player_ids_to_remove or [] if member in self.members]
        add = [
            member
            for member in player_ids_to_add or []
            if member not in self.members and member != self.protocol_id
        ]
        before = self.members
        self.members = [member for member in before if member not in remove] + add
        if self.playback_id and (add or remove):
            try:
                await self._sonium.client.update_playback(
                    self.playback_id,
                    [self._client_id_of(member) for member in add],
                    [self._client_id_of(member) for member in remove],
                )
            except SoniumNotFoundError:
                pass  # it just ended; the group applies to the next one
            except SoniumError as err:
                self.members = before
                msg = f"Sonium could not change the group of {self.display_name}: {err}"
                raise PlayerCommandFailed(msg) from err
        self.update_state()

    async def play_announcement(
        self, announcement: PlayerMedia, volume_level: int | None = None
    ) -> None:
        """Play an announcement over the music and return once it was heard."""
        try:
            media_id = await self._sonium.client.announce(
                announcement.uri, [self.client_id], volume_level
            )
        except SoniumError as err:
            raise NativeAnnouncementUnavailable(str(err)) from err
        if media_id in self._sonium.finished:
            return
        finished = self._sonium.announcements[media_id] = asyncio.Event()
        try:
            await asyncio.wait_for(finished.wait(), ANNOUNCEMENT_TIMEOUT)
        except TimeoutError:
            self.logger.warning("The announcement on %s does not end", self.display_name)
        finally:
            del self._sonium.announcements[media_id]

    def on_player_media_updated(self) -> None:
        """Show what plays in Sonium as well."""
        if self.playback_id:
            self.mass.create_task(
                self._publish_metadata, task_id=f"sonium_metadata_{self.protocol_id}"
            )

    async def _publish_metadata(self) -> None:
        """Publish the current track, unless the server has it already."""
        playback_id = self.playback_id
        if not playback_id or not self.player or not (media := self.player.current_media):
            return
        fields = {
            "title": media.title,
            "artist": media.artist,
            "album": media.album,
            "artwork_url": media.image_url,
            "duration_ms": int(media.duration * 1000) if media.duration else None,
        }
        metadata = {key: value for key, value in fields.items() if value}
        if not metadata:
            return
        position = max(0.0, media.corrected_elapsed_time or 0)
        started = time.time() - position
        if self._published:
            published, published_start = self._published
            if published == metadata and abs(started - published_start) < SEEK_TOLERANCE:
                return
        self._published = (metadata, started)
        try:
            await self._sonium.client.set_metadata(
                playback_id, {**metadata, "position_ms": int(position * 1000)}
            )
        except SoniumError as err:
            self.logger.debug("Could not publish the metadata: %s", err)

    async def _set_volume(self, volume: int, muted: bool) -> None:
        """Set the volume and mute, which Sonium changes together."""
        try:
            await self._sonium.client.set_volume(self.client_id, volume, muted)
        except SoniumError as err:
            msg = f"Sonium could not set the volume of {self.display_name}: {err}"
            raise PlayerCommandFailed(msg) from err
        self.update_client({**self.client, "volume": volume, "muted": muted})

    def _left_playback(self, playback_id: str) -> None:
        """Handle that the speaker was taken out of a playback that goes on, in Sonium."""
        if playback_id == self.playback_id:
            # the others play the queue of this player, so they stop with it
            self.playback_finished()
            self.mass.create_task(self._sonium.client.stop_playback(playback_id))
            return
        for leader in self._sonium.speakers():
            if leader.playback_id == playback_id and self.protocol_id in leader.members:
                leader.members = [m for m in leader.members if m != self.protocol_id]
                leader.update_state()

    def _client_id_of(self, protocol_id: str) -> str:
        """Return the Sonium id of a member."""
        player = cast("SoniumPlayer | None", self._sonium.get_protocol(protocol_id))
        return player.client_id if player else protocol_id.removeprefix("sonium_")
