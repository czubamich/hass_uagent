"""Update entities for the agents (one per OS)."""

from __future__ import annotations

from typing import Any

from homeassistant.components.update import UpdateEntity, UpdateEntityFeature
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from . import TinyAgentConfigEntry
from .const import SYSTEMS
from .entity import TinyAgentEntity
from .hub import TinyAgentHub


async def async_setup_entry(
    hass: HomeAssistant,
    entry: TinyAgentConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    hub = entry.runtime_data
    async_add_entities(AgentUpdate(hub, os) for os in SYSTEMS)


class AgentUpdate(TinyAgentEntity, UpdateEntity):
    _attr_supported_features = (
        UpdateEntityFeature.INSTALL
        | UpdateEntityFeature.PROGRESS
        | UpdateEntityFeature.RELEASE_NOTES
    )
    _attr_title = "TinyAgent"

    def __init__(self, hub: TinyAgentHub, os: str) -> None:
        super().__init__(hub, f"{os}_agent")
        self.os = os

    @property
    def installed_version(self) -> str | None:
        return self.hub.agents[self.os].version

    @property
    def latest_version(self) -> str | None:
        return self.hub.latest_version or self.installed_version

    @property
    def release_url(self) -> str | None:
        return self.hub.latest_url

    @property
    def in_progress(self) -> bool:
        return self.hub.updating == self.os

    async def async_release_notes(self) -> str | None:
        return self.hub.latest_notes

    async def async_install(self, version: str | None, backup: bool, **kwargs: Any) -> None:
        await self.hub.async_update_agent(self.os)
