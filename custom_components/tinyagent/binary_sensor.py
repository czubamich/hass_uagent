"""PC power state."""

from __future__ import annotations

from homeassistant.components.binary_sensor import BinarySensorDeviceClass, BinarySensorEntity
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from . import TinyAgentConfigEntry
from .entity import TinyAgentEntity


async def async_setup_entry(
    hass: HomeAssistant,
    entry: TinyAgentConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    async_add_entities([PowerSensor(entry.runtime_data)])


class PowerSensor(TinyAgentEntity, BinarySensorEntity):
    _attr_device_class = BinarySensorDeviceClass.POWER
    _attr_name = None  # main entity: named like the device, e.g. "PC"

    def __init__(self, hub) -> None:
        super().__init__(hub, "power")
        self._attr_translation_key = None

    @property
    def is_on(self) -> bool:
        return self.hub.is_on
