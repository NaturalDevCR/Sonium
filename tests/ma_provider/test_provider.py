"""The Sonium provider in a real Music Assistant, against a real Sonium server."""

from __future__ import annotations

import itertools
import time
from typing import TYPE_CHECKING, Any

from music_assistant_models.enums import FlowStepType, PlaybackState, PlayerFeature, ProviderTier

from .conftest import Sonium, login_values, until

if TYPE_CHECKING:
    from music_assistant.mass import MusicAssistant
    from music_assistant.models.player import Player

KITCHEN, OFFICE = "sonium_kitchen", "sonium_office"


def player(mass: MusicAssistant, protocol_id: str) -> Player:
    """Return the player of a speaker."""
    protocol = mass.players.get_protocol(protocol_id)
    assert protocol is not None
    assert protocol.player is not None
    return protocol.player


async def play(mass: MusicAssistant, sonium: Sonium, url: str, *names: str) -> Player:
    """Play a URL on the kitchen and wait until these speakers hear it."""
    kitchen = player(mass, KITCHEN)
    await mass.player_queues.play_media(kitchen.player_id, url)
    for speaker in sonium.speakers:
        if speaker.client_id in (names or ("kitchen",)):
            await until(f"audio in {speaker.client_id}", speaker.level)
    return kitchen


async def test_wrong_password_returns_to_the_form(mass: MusicAssistant, sonium: Sonium) -> None:
    """A failed login tells why and lets the user try again."""
    assert mass.get_provider_manifest("sonium").tier == ProviderTier.COMMUNITY
    step = await mass.config.setup_provider("sonium")
    assert {entry.key for entry in step.entries} == {"host", "port", "username", "password", "ssl"}
    wrong = login_values(sonium, password="wrong")
    step = await mass.config.submit_setup_flow(step.flow_id, wrong)
    assert step.type == FlowStepType.FORM
    assert step.errors
    step = await mass.config.submit_setup_flow(step.flow_id, login_values(sonium))
    assert step.type != FlowStepType.FORM


async def test_an_account_that_may_only_look_is_refused(
    mass: MusicAssistant, sonium: Sonium
) -> None:
    """The provider needs an operator."""
    account = {"username": "guest", "password": "only-looking-around", "role": "viewer"}
    await sonium.api("POST", "/users", account)
    step = await mass.config.setup_provider("sonium")
    values = login_values(sonium, username="guest", password=account["password"])
    step = await mass.config.submit_setup_flow(step.flow_id, values)
    assert step.type == FlowStepType.FORM
    assert "operator" in str(step.errors)


async def test_speakers_follow_the_server(
    mass: MusicAssistant, sonium: Sonium, provider: Any
) -> None:
    """Names, volume, mute and availability are those of Sonium, in both directions."""
    kitchen = player(mass, KITCHEN)
    assert kitchen.available
    assert kitchen.name == "kitchen"
    assert PlayerFeature.SET_MEMBERS in mass.players.get_protocol(KITCHEN).supported_features

    await mass.players.cmd_volume_set(kitchen.player_id, 35)
    assert (await sonium.client("kitchen"))["volume"] == 35
    await mass.players.cmd_volume_mute(kitchen.player_id, True)
    client = await sonium.client("kitchen")
    assert (client["volume"], client["muted"]) == (35, True)
    await sonium.api("PATCH", "/clients/kitchen/volume", {"volume": 60, "muted": False})
    await until("volume", lambda: (kitchen.volume_level, kitchen.volume_muted) == (60, False))

    await sonium.api("PATCH", "/clients/office/name", {"display_name": "Study"})
    await until("name", lambda: player(mass, OFFICE).name == "Study")
    await sonium.speakers[0].disconnect()
    await until("unavailable", lambda: not kitchen.available)
    await sonium.speakers[0].connect(sonium.stream_port)
    await until("available", lambda: kitchen.available)
    await sonium.speaker("garden")
    await until("new speaker", lambda: mass.players.get_protocol("sonium_garden"))


async def test_plays_shows_and_stops(
    mass: MusicAssistant, sonium: Sonium, music: str, provider: Any
) -> None:
    """Music reaches the speaker, its position and title are right, and stop returns it."""
    kitchen = await play(mass, sonium, f"{music}/tone.wav")
    assert kitchen.playback_state == PlaybackState.PLAYING
    # the audio just received is heard once the buffer has played
    first = next(at for _, at, peak in sonium.speakers[0].chunks if peak)
    heard = time.time() - first / 1e6 - 0.3
    assert abs((kitchen.corrected_elapsed_time or 0) - max(heard, 0)) < 0.35
    assert sonium.speakers[1].level() == 0

    playback = (await sonium.api("GET", "/playbacks"))[0]
    assert playback["client_ids"] == ["kitchen"]
    streams = {stream["id"]: stream for stream in await sonium.api("GET", "/streams")}
    assert "tone" in streams[playback["id"]]["metadata"]["title"]

    await mass.players.cmd_stop(kitchen.player_id)
    assert kitchen.playback_state == PlaybackState.IDLE
    await until("silence", lambda: sonium.speakers[0].level() == 0)
    assert (await sonium.client("kitchen")).get("playback_id") is None
    assert await sonium.api("GET", "/playbacks") == []


async def test_speakers_join_and_leave_while_it_plays(
    mass: MusicAssistant, sonium: Sonium, music: str, provider: Any
) -> None:
    """A group hears the same audio at the same time, and outlives a stop."""
    kitchen = await play(mass, sonium, f"{music}/tone.wav")
    first, second = sonium.speakers
    office = player(mass, OFFICE)
    started = len(first.chunks)
    await mass.players.cmd_group(office.player_id, kitchen.player_id)
    await until("audio in the office", second.level)
    assert set(kitchen.group_members) == {kitchen.player_id, office.player_id}
    played = {at for _, at, peak in second.chunks if peak}
    assert played <= {at for _, at, _ in first.chunks}
    await until("more audio", lambda: len(first.chunks) > started + 25)
    times = [at for _, at, _ in first.chunks[started:]]
    gaps = [after - before for before, after in itertools.pairwise(times)]
    assert max(gaps) < 25_000, "the kitchen was interrupted"

    await mass.players.cmd_stop(kitchen.player_id)
    await until("silence", lambda: first.level() + second.level() == 0)
    assert set(kitchen.group_members) == {kitchen.player_id, office.player_id}
    await play(mass, sonium, f"{music}/tone.wav", "kitchen", "office")

    await mass.players.cmd_ungroup(office.player_id)
    await until("the office leaves", lambda: second.level() == 0)
    assert first.level() > 0
    assert not kitchen.group_members


async def test_a_group_outlives_the_end_of_the_music(
    mass: MusicAssistant, sonium: Sonium, music: str, provider: Any
) -> None:
    """The last track ends by itself: everything stops and the group stays."""
    kitchen, office = player(mass, KITCHEN), player(mass, OFFICE)
    await mass.players.cmd_group(office.player_id, kitchen.player_id)
    await play(mass, sonium, f"{music}/ding.wav", "kitchen", "office")
    await until("the end", lambda: kitchen.playback_state == PlaybackState.IDLE)
    assert set(kitchen.group_members) == {kitchen.player_id, office.player_id}
    assert await sonium.api("GET", "/playbacks") == []


async def test_another_track_takes_over_without_the_zone_in_between(
    mass: MusicAssistant, sonium: Sonium, music: str, provider: Any
) -> None:
    """Playing something else keeps the speaker with Music Assistant."""
    kitchen = await play(mass, sonium, f"{music}/tone.wav")
    old = (await sonium.client("kitchen")).get("playback_id")
    await mass.player_queues.play_media(kitchen.player_id, f"{music}/tone.wav?again")
    new = ""
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline and new in ("", old):
        new = (await sonium.client("kitchen")).get("playback_id")
        assert new is not None, "returned to the zone"
    assert new != old
    await until("playing", lambda: kitchen.playback_state == PlaybackState.PLAYING)
    playbacks = await sonium.api("GET", "/playbacks")
    assert [p["id"] for p in playbacks if p["client_ids"]] == [new]


async def test_announcement_plays_over_the_music(
    mass: MusicAssistant, sonium: Sonium, music: str, provider: Any
) -> None:
    """The music goes on under an announcement and returns to its level after it."""
    kitchen = await play(mass, sonium, f"{music}/tone.wav")
    speaker = sonium.speakers[0]
    playback = (await sonium.client("kitchen")).get("playback_id")
    before = len(speaker.chunks)
    await mass.players.play_announcement(kitchen.player_id, f"{music}/ding.wav", volume_level=70)
    during = [peak for _, _, peak in speaker.chunks[before:]]
    assert max(during) > 15000
    client = await sonium.client("kitchen")
    assert client["playback_id"] == playback
    assert kitchen.playback_state == PlaybackState.PLAYING
    await until("music again", lambda: 1000 < speaker.level(0.1) < 9000)


async def test_speakers_released_in_sonium_leave_the_player(
    mass: MusicAssistant, sonium: Sonium, music: str, provider: Any
) -> None:
    """Sending a speaker back to its zone in the Sonium UI shows in Music Assistant."""
    kitchen, office = player(mass, KITCHEN), player(mass, OFFICE)
    await mass.players.cmd_group(office.player_id, kitchen.player_id)
    assert set(kitchen.group_members) == {kitchen.player_id, office.player_id}
    await play(mass, sonium, f"{music}/tone.wav", "kitchen", "office")
    playback = (await sonium.client("kitchen")).get("playback_id")

    await sonium.api("PATCH", f"/playbacks/{playback}/clients", {"remove": ["office"]})
    await until("the office leaves the group", lambda: not kitchen.group_members)
    assert kitchen.playback_state == PlaybackState.PLAYING
    await sonium.api("PATCH", f"/playbacks/{playback}/clients", {"remove": ["kitchen"]})
    await until("the kitchen stops", lambda: kitchen.playback_state == PlaybackState.IDLE)


async def test_survives_a_restart_of_the_server(
    mass: MusicAssistant, sonium: Sonium, music: str, provider: Any
) -> None:
    """Players go away with the server, come back with it and play again."""
    kitchen = await play(mass, sonium, f"{music}/tone.wav")
    await sonium.stop()
    await until("unavailable", lambda: not kitchen.available)
    await sonium.start()
    await sonium.speakers[0].connect(sonium.stream_port)
    await until("available", lambda: kitchen.available, 20)
    assert kitchen.playback_state == PlaybackState.IDLE
    sonium.speakers[0].chunks.clear()
    await play(mass, sonium, f"{music}/tone.wav")


async def test_removing_the_provider_releases_the_speakers(
    mass: MusicAssistant, sonium: Sonium, music: str, provider: Any
) -> None:
    """Nothing plays on once the provider is gone."""
    await play(mass, sonium, f"{music}/tone.wav")
    await mass.config.remove_provider_config(provider.instance_id)
    assert (await sonium.client("kitchen")).get("playback_id") is None
