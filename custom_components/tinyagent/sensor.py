"""Running system and uptime."""

from __future__ import annotations

from datetime import datetime

from homeassistant.components.sensor import SensorDeviceClass, SensorEntity
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from . import TinyAgentConfigEntry
from .const import SYSTEM_OFF, SYSTEM_PENDING, SYSTEM_STOPPING, SYSTEM_UNKNOWN, SYSTEMS
from .entity import TinyAgentEntity


async def async_setup_entry(
    hass: HomeAssistant,
    entry: TinyAgentConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    hub = entry.runtime_data
    async_add_entities([SystemSensor(hub), UptimeSensor(hub), AgentVersionSensor(hub)])


class SystemSensor(TinyAgentEntity, SensorEntity):
    _attr_device_class = SensorDeviceClass.ENUM
    _attr_options = [*SYSTEMS, SYSTEM_PENDING, SYSTEM_STOPPING, SYSTEM_UNKNOWN, SYSTEM_OFF]

    def __init__(self, hub) -> None:
        super().__init__(hub, "system")

    @property
    def native_value(self) -> str:
        return self.hub.system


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
