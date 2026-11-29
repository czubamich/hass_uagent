"""Base entity: one device per PC, refreshed on hub updates."""

from __future__ import annotations

from homeassistant.helpers.device_registry import CONNECTION_NETWORK_MAC, DeviceInfo
from homeassistant.helpers.dispatcher import async_dispatcher_connect
from homeassistant.helpers.entity import Entity

from .const import DOMAIN
from .hub import TinyAgentHub


class TinyAgentEntity(Entity):
    _attr_has_entity_name = True
    _attr_should_poll = False

    def __init__(self, hub: TinyAgentHub, key: str) -> None:
        self.hub = hub
        self._attr_unique_id = f"{hub.mac}_{key}"
        self._attr_translation_key = key
        self._attr_device_info = DeviceInfo(
            identifiers={(DOMAIN, hub.mac)},
            connections={(CONNECTION_NETWORK_MAC, hub.mac)},
            name=hub.name,
            manufacturer="TinyAgent",
            model="Dual-boot PC",
        )

    async def async_added_to_hass(self) -> None:
        self.async_on_remove(
            async_dispatcher_connect(self.hass, self.hub.signal, self.async_write_ha_state)
        )
