"""Running system and uptime."""

from __future__ import annotations

from datetime import datetime

from homeassistant.components.sensor import SensorDeviceClass, SensorEntity
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from . import TinyAgentConfigEntry
from .const import DOMAIN, SYSTEM_OFF, SYSTEM_PENDING, SYSTEM_STOPPING, SYSTEM_UNKNOWN, SYSTEMS
from .entity import TinyAgentEntity


async def async_setup_entry(
    hass: HomeAssistant,
    entry: TinyAgentConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    hub = entry.runtime_data
    async_add_entities([SystemSensor(hub), UptimeSensor(hub), AgentVersionSensor(hub)])


ACTION_KEYS = ("boot", "boot_to_linux", "boot_to_windows", "shutdown")


class SystemSensor(TinyAgentEntity, SensorEntity):
    """Running system. Its attributes let clients (e.g. the Decky plugin)
    find this device's buttons without guessing localized entity ids."""

    _attr_device_class = SensorDeviceClass.ENUM
    _attr_options = [*SYSTEMS, SYSTEM_PENDING, SYSTEM_STOPPING, SYSTEM_UNKNOWN, SYSTEM_OFF]
    _unrecorded_attributes = frozenset({"tinyagent_device", "tinyagent_systems", "tinyagent_actions"})

    def __init__(self, hub) -> None:
        super().__init__(hub, "system")

    @property
    def native_value(self) -> str:
        return self.hub.system

    async def async_added_to_hass(self) -> None:
        await super().async_added_to_hass()

        @callback
        def _registry_updated(event) -> None:
            # Buttons are added after this sensor, and can be renamed later.
            if event.data.get("entity_id", "").startswith("button."):
                self.async_write_ha_state()

        self.async_on_remove(
            self.hass.bus.async_listen(er.EVENT_ENTITY_REGISTRY_UPDATED, _registry_updated)
        )

    @property
    def extra_state_attributes(self) -> dict:
        reg = er.async_get(self.hass)
        actions = {}
        for key in ACTION_KEYS:
            if eid := reg.async_get_entity_id("button", DOMAIN, f"{self.hub.mac}_{key}"):
                actions[key] = eid
        return {
            "tinyagent_device": self.hub.name,
            "tinyagent_systems": self.hub.systems,
            "tinyagent_actions": actions,
        }


class UptimeSensor(TinyAgentEntity, SensorEntity):
    _attr_device_class = SensorDeviceClass.TIMESTAMP

    def __init__(self, hub) -> None:
        super().__init__(hub, "uptime")

    @property
    def native_value(self) -> datetime | None:
        return self.hub.boot_time


class AgentVersionSensor(TinyAgentEntity, SensorEntity):
    """Version of the agent in the running OS."""

    _attr_entity_category = EntityCategory.DIAGNOSTIC
    _attr_icon = "mdi:tag-outline"

    def __init__(self, hub) -> None:
        super().__init__(hub, "agent_version")

    @property
    def native_value(self) -> str | None:
        return self.hub.agent_version
