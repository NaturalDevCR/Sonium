# Sonium for Music Assistant

Plays [Music Assistant](https://music-assistant.io) on the speakers of a Sonium
server.

- Every speaker of the server is a player, with its volume, mute and availability.
- Players you group in Music Assistant play in sync. Speakers can join and leave
  while the music goes on.
- Your Sonium zones stay as they are. When the music stops, each speaker returns to
  the source of its zone.
- Announcements play over the music, which is lowered meanwhile.
- The song and its artwork also show in the Sonium UI and in Home Assistant.

## Requirements

- Music Assistant 2.11 or newer.
- A Sonium server with the playbacks API (newer than 0.1.94) and `ffmpeg`, that can
  reach the stream server of Music Assistant (port 8097 by default).
- A Sonium account with the `operator` role. Create one for Music Assistant in
  Admin → Users.

## Installation

The provider is not in the community catalog of Music Assistant yet. Until then it only
loads in the development mode of Music Assistant:

```bash
git clone https://github.com/NaturalDevCR/Sonium
PYTHONDEVMODE=1 python -m music_assistant --dev-providers-dir Sonium
```

Then add **Sonium** under Settings → Providers. The address is filled in if the server
is found on the network.

## Good to know

- Music Assistant plays a queue as one continuous stream. Pause stops that stream, and
  resume starts a new one where it was.
- Sending the speaker that leads a group back to its zone in the Sonium UI stops the whole
  group; sending another one back only takes that one out.
- While an announcement plays on one member of a group only, Music Assistant takes that
  speaker out of the group and adds it again afterwards.

## Tests

The tests start a real Music Assistant and a real Sonium server, with speakers that note
what they receive. They need the requirements of Music Assistant 2.11 (Python 3.14),
`pytest-aiohttp`, `pytest-timeout` and ffmpeg 8 or newer. They are not part of the CI of this
repository.

```bash
cargo build -p sonium-server
pytest --rootdir . -o asyncio_mode=auto tests/ma_provider
```
