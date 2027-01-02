"""Client of the Sonium control API."""

from __future__ import annotations

import asyncio
import contextlib
import json
from typing import TYPE_CHECKING, Any

import aiohttp

if TYPE_CHECKING:
    from collections.abc import AsyncGenerator

TIMEOUT = aiohttp.ClientTimeout(total=15)


class SoniumError(Exception):
    """A request to the Sonium server failed."""


class SoniumAuthError(SoniumError):
    """The server does not accept the credentials."""


class SoniumNotFoundError(SoniumError):
    """The server does not know what the request is about (any more)."""


class SoniumClient:
    """Talks to one Sonium server, logging in again when its token expires."""

    def __init__(
        self, session: aiohttp.ClientSession, url: str, username: str, password: str
    ) -> None:
        """
        Initialize the client.

        :param session: The HTTP session to use.
        :param url: The address of the server, without a trailing slash.
        :param username: The name of the account.
        :param password: The password of the account.
        """
        self._session = session
        self._url = url
        self._credentials = {"username": username, "password": password}
        self._token: str | None = None
        self._login_lock = asyncio.Lock()

    async def login(self) -> dict[str, Any]:
        """Log in and return the account."""
        answer = await self._send("POST", "/auth/login", self._credentials, None)
        self._token = answer["token"]
        user: dict[str, Any] = answer["user"]
        return user

    async def get(self, path: str) -> Any:
        """Return what the API has at a path."""
        return await self._request("GET", path)

    async def set_volume(self, client_id: str, volume: int, muted: bool) -> None:
        """Set the volume and mute of a speaker."""
        body = {"volume": volume, "muted": muted}
        await self._request("PATCH", f"/clients/{client_id}/volume", body)

    async def start_playback(self, url: str, name: str, client_ids: list[str]) -> dict[str, Any]:
        """Play the audio at a URL on speakers, until it ends or is stopped."""
        body = {"url": url, "name": name, "client_ids": client_ids}
        playback: dict[str, Any] = await self._request("POST", "/playbacks", body)
        return playback

    async def update_playback(self, playback_id: str, add: list[str], remove: list[str]) -> None:
        """Add speakers to a playback and remove others, without interrupting the rest."""
        body = {"add": add, "remove": remove}
        await self._request("PATCH", f"/playbacks/{playback_id}/clients", body)

    async def stop_playback(self, playback_id: str) -> None:
        """Stop a playback; its speakers return to the source of their zone."""
        with contextlib.suppress(SoniumNotFoundError):  # it ended by itself
            await self._request("DELETE", f"/playbacks/{playback_id}")

    async def set_metadata(self, playback_id: str, metadata: dict[str, Any]) -> None:
        """Publish what a playback plays."""
        await self._request("PUT", f"/streams/{playback_id}/metadata", metadata)

    async def announce(self, url: str, client_ids: list[str], volume: int | None) -> str:
        """Play an announcement over what speakers play and return its id."""
        body: dict[str, Any] = {"url": url, "client_ids": client_ids}
        if volume is not None:
            body["volume"] = volume
        session: dict[str, Any] = await self._request("POST", "/media/play", body)
        return str(session["id"])

    async def events(self) -> AsyncGenerator[dict[str, Any] | None]:
        """Yield None once connected and then every event, until the connection is lost."""
        ticket = (await self._request("POST", "/events/ticket", {}))["ticket"]
        try:
            async with self._session.ws_connect(
                f"{self._url}/api/events", protocols=[ticket], heartbeat=30
            ) as socket:
                yield None
                async for message in socket:
                    if message.type == aiohttp.WSMsgType.TEXT:
                        yield json.loads(message.data)
        except (aiohttp.ClientError, TimeoutError) as err:
            raise SoniumError(str(err) or "connection lost") from err

    async def _request(self, method: str, path: str, body: Any = None) -> Any:
        """Send a request, logging in again once if the token is no longer valid."""
        token = self._token
        try:
            return await self._send(method, path, body, token)
        except SoniumAuthError:
            async with self._login_lock:
                if self._token == token:
                    await self.login()
            return await self._send(method, path, body, self._token)

    async def _send(self, method: str, path: str, body: Any, token: str | None) -> Any:
        """Send a request and return the JSON it answers with, if any."""
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        try:
            async with self._session.request(
                method, f"{self._url}/api{path}", json=body, headers=headers, timeout=TIMEOUT
            ) as response:
                if response.status >= 400:
                    text = (await response.text()).strip()[:300] or response.reason
                    error = {401: SoniumAuthError, 404: SoniumNotFoundError}.get(
                        response.status, SoniumError
                    )
                    raise error(f"HTTP {response.status}: {text}")
                if response.content_type == "application/json":
                    return await response.json()
                return None
        except (aiohttp.ClientError, TimeoutError) as err:
            raise SoniumError(str(err) or type(err).__name__) from err
