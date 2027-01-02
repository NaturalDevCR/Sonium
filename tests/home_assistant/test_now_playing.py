"""Song information on the Home Assistant media players.

Needs Home Assistant itself; skipped where it is not installed.
"""

from __future__ import annotations

from datetime import datetime, timezone
import importlib.util
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest

HAS_HOME_ASSISTANT = importlib.util.find_spec("homeassistant") is not None
if HAS_HOME_ASSISTANT:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
    from custom_components.sonium.coordinator import SoniumCoordinator
    from custom_components.sonium.media_player import (
        SoniumClientMediaPlayer,
        SoniumGroupMediaPlayer,
    )
    from custom_components.sonium.models import (
        SoniumClient,
        SoniumData,
        SoniumGroup,
        SoniumStream,
    )

SONG = {
    "title": "So What",
    "artist": "Miles Davis",
    "album": "Kind of Blue",
    "artwork_url": "http://art.example.test/kob.jpg",
    "duration_ms": 562_000,
    "position_ms": 1_500,
    "position_updated_at": "2026-12-27T00:58:38.669Z",
}


@unittest.skipUnless(HAS_HOME_ASSISTANT, "Home Assistant is not installed")
class NowPlayingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.coordinator = SimpleNamespace(
            entry_id="entry",
            server_id="server",
            last_update_success=True,
            async_set_updated_data=lambda data: None,
            data=SoniumData(
                clients={"pi": SoniumClient.from_dict({"id": "pi", "hostname": "pi", "status": "connected"})},
                groups={"default": SoniumGroup("default", "Kitchen", "radio", ["pi"])},
                streams={"radio": SoniumStream.from_dict({"id": "radio", "status": "playing", "metadata": SONG})},
            ),
        )
        self.zone = SoniumGroupMediaPlayer.__new__(SoniumGroupMediaPlayer)
        self.zone.coordinator, self.zone._group_id = self.coordinator, "default"
        self.speaker = SoniumClientMediaPlayer.__new__(SoniumClientMediaPlayer)
        self.speaker.coordinator, self.speaker._client_id = self.coordinator, "pi"

    def event(self, metadata: dict | None) -> None:
        SoniumCoordinator._apply_event(
            self.coordinator,
            {"type": "stream_metadata", "stream_id": "radio", "metadata": metadata},
        )

    def test_zone_and_speaker_show_the_song_of_their_stream(self) -> None:
        for player in (self.zone, self.speaker):
            with self.subTest(type(player).__name__):
                self.assertEqual(player.media_title, "So What")
                self.assertEqual(player.media_artist, "Miles Davis")
                self.assertEqual(player.media_album_name, "Kind of Blue")
                self.assertEqual(player.media_image_url, SONG["artwork_url"])
                self.assertEqual(player.media_duration, 562)
                self.assertEqual(player.media_position, 1)
                self.assertEqual(
                    player.media_position_updated_at,
                    datetime(2026, 12, 27, 0, 58, 38, 669000, tzinfo=timezone.utc),
                )
                self.assertEqual(player.media_content_type, "music")

    def test_events_change_and_clear_the_song(self) -> None:
        self.event({"title": "Freddie Freeloader"})
        self.assertEqual(self.zone.media_title, "Freddie Freeloader")
        self.assertIsNone(self.zone.media_artist)
        self.assertIsNone(self.zone.media_position)

        self.event(None)
        self.assertIsNone(self.zone.media_title)
        self.assertIsNone(self.zone.media_content_type)

    def test_an_announcement_is_not_shown_as_the_song(self) -> None:
        client = self.coordinator.data.clients["pi"]
        client.media_id, client.media_url = "media-1", "http://tts.example.test/a.mp3"
        for player in (self.zone, self.speaker):
            self.assertIsNone(player.media_title)
            self.assertIsNone(player.media_image_url)
            self.assertEqual(player.media_content_id, client.media_url)

    def test_shows_what_another_application_plays(self) -> None:
        data = self.coordinator.data
        data.clients["tv"] = SoniumClient.from_dict({"id": "tv", "hostname": "tv", "status": "connected"})
        data.groups["default"].client_ids.append("tv")
        data.streams["radio"].status = "idle"

        def event(type: str, **fields) -> None:
            SoniumCoordinator._apply_event(self.coordinator, {"type": type, **fields})

        stream = {"id": "play-1", "display_name": "Music Assistant", "temporary": True}
        event("stream_added", stream=stream)
        event("client_playback_changed", client_id="pi", playback_id="play-1")
        event("stream_status", stream_id="play-1", status="playing")
        event("stream_metadata", stream_id="play-1", metadata={"title": "Blue in Green"})
        self.assertEqual(self.speaker.media_title, "Blue in Green")
        self.assertEqual(self.speaker.state, "playing")
        # the other speaker of the zone still plays the source of the zone
        self.assertEqual(self.zone.media_title, "So What")
        self.assertEqual(self.zone.state, "idle")

        event("client_playback_changed", client_id="tv", playback_id="play-1")
        self.assertEqual(self.zone.media_title, "Blue in Green")
        self.assertEqual(self.zone.state, "playing")
        self.assertEqual(self.zone.source, "Music Assistant")
        self.assertEqual(self.zone.source_list, ["radio"])

        event("client_playback_changed", client_id="pi", playback_id=None)
        event("client_playback_changed", client_id="tv", playback_id=None)
        event("stream_removed", stream_id="play-1")
        self.assertEqual(self.zone.media_title, "So What")
        self.assertEqual(self.speaker.state, "idle")
        self.assertEqual(data.playback_streams, {})


if __name__ == "__main__":
    unittest.main()
