"""Constants of the Sonium provider."""

from __future__ import annotations

from typing import Final

CONF_HOST: Final = "host"
CONF_PORT: Final = "port"
CONF_USERNAME: Final = "username"
CONF_PASSWORD: Final = "password"  # noqa: S105 - the name of a setting
CONF_SSL: Final = "ssl"

DEFAULT_PORT: Final = 1711
MDNS_TYPE: Final = "_sonium-http._tcp.local."
