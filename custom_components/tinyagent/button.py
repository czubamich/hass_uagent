"""Boot / switch OS / shutdown buttons."""

from __future__ import annotations

from collections.abc import Callable, Coroutine
from dataclasses import dataclass
from typing import Any

from homeassistant.components.button import ButtonEntity, ButtonEntityDescription
from homeassistant.core import HomeAssistant
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from . import TinyAgentConfigEntry
from .const import DOMAIN, OS_LINUX, OS_WINDOWS
from .entity import TinyAgentEntity
from .hub import TinyAgentHub


@dataclass(frozen=True, kw_only=True)
class TinyAgentButtonDescription(ButtonEntityDescription):
    press: Callable[[TinyAgentHub], Coroutine[Any, Any, None]]


BUTTONS = (
    TinyAgentButtonDescription(key="boot", icon="mdi:power", press=lambda h: h.async_boot()),
    TinyAgentButtonDescription(
        key="boot_to_linux", icon="mdi:linux", press=lambda h: h.async_boot_to(OS_LINUX)
    ),
    TinyAgentButtonDescription(
        key="boot_to_windows",
        icon="mdi:microsoft-windows",
        press=lambda h: h.async_boot_to(OS_WINDOWS),
    ),
    TinyAgentButtonDescription(
        key="shutdown", icon="mdi:power-off", press=lambda h: h.async_shutdown()
    ),
)


async def async_setup_entry(
    hass: HomeAssistant,
    entry: TinyAgentConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    hub = entry.runtime_data
    switch_keys = {"boot_to_linux", "boot_to_windows"}
    buttons = [d for d in BUTTONS if hub.dual_boot or d.key not in switch_keys]
    if not hub.dual_boot:
        # Single-OS PC: drop switch buttons left over from an earlier setup.
        reg = er.async_get(hass)
        for key in switch_keys:
            if eid := reg.async_get_entity_id("button", DOMAIN, f"{hub.mac}_{key}"):
                reg.async_remove(eid)
    async_add_entities(TinyAgentButton(hub, d) for d in buttons)


class TinyAgentButton(TinyAgentEntity, ButtonEntity):
    entity_description: TinyAgentButtonDescription

    def __init__(self, hub: TinyAgentHub, description: TinyAgentButtonDescription) -> None:
        super().__init__(hub, description.key)
        self.entity_description = description

    async def async_press(self) -> None:
        await self.entity_description.press(self.hub)
