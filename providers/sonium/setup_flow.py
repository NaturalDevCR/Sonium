"""Ask for the address of the Sonium server and an account on it."""

from __future__ import annotations

from dataclasses import replace
from typing import TYPE_CHECKING

from music_assistant_models.config_entries import ConfigEntry
from music_assistant_models.enums import ConfigEntryType

from music_assistant.helpers.util import get_primary_ip_address_from_zeroconf
from music_assistant.models.setup_flow import SetupFlowError

from .constants import (
    CONF_HOST,
    CONF_PASSWORD,
    CONF_PORT,
    CONF_SSL,
    CONF_USERNAME,
    DEFAULT_PORT,
    MDNS_TYPE,
)

if TYPE_CHECKING:
    from music_assistant.models.setup_flow import SetupSession

_ENTRIES = (
    ConfigEntry(key=CONF_HOST, type=ConfigEntryType.STRING, required=True),
    ConfigEntry(
        key=CONF_PORT, type=ConfigEntryType.INTEGER, required=True, default_value=DEFAULT_PORT
    ),
    ConfigEntry(key=CONF_USERNAME, type=ConfigEntryType.STRING, required=True),
    # not required when reconfiguring: a saved password is never shown in the form
    ConfigEntry(key=CONF_PASSWORD, type=ConfigEntryType.SECURE_STRING, required=False),
    ConfigEntry(key=CONF_SSL, type=ConfigEntryType.BOOLEAN, required=True, default_value=False),
)


async def run_setup(session: SetupSession) -> None:
    """Run the setup flow, offering a server found on the network."""
    errors: dict[str, str | SetupFlowError] | None = None
    setup_data = dict(session.context.setup_data)
    if CONF_HOST not in setup_data and (
        found := await session.mass.discovery.async_find_mdns_service(MDNS_TYPE, timeout=2)
    ):
        setup_data[CONF_HOST] = get_primary_ip_address_from_zeroconf(found)
        setup_data[CONF_PORT] = found.port
    while True:
        entries = [
            replace(entry, value=setup_data.get(entry.key, entry.value)) for entry in _ENTRIES
        ]
        submitted = await session.form(entries, step_id="user", errors=errors, last_step=True)
        # a password left blank keeps the saved one
        setup_data.update(
            (key, value)
            for key, value in submitted.items()
            if key != CONF_PASSWORD or value not in (None, "")
        )
        try:
            await session.finish(setup_data)
        except SetupFlowError as err:
            errors = {"base": err}
        else:
            return
