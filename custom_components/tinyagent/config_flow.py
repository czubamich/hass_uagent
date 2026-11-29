"""Config flow for TinyAgent."""

from __future__ import annotations

import ipaddress
import re
from typing import Any

import voluptuous as vol

from homeassistant.config_entries import ConfigEntry, ConfigFlow, ConfigFlowResult, OptionsFlow
from homeassistant.const import CONF_HOST, CONF_MAC, CONF_NAME
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.device_registry import format_mac
from homeassistant.helpers.selector import (
    SelectSelector,
    SelectSelectorConfig,
    SelectSelectorMode,
)

from .const import (
    CONF_BROADCAST,
    CONF_SYSTEMS,
    CONF_TOPIC_PREFIX,
    DEFAULT_BROADCAST,
    DEFAULT_NAME,
    DEFAULT_TOPIC_PREFIX,
    DOMAIN,
    SYSTEMS,
)

MAC_RE = re.compile(r"^([0-9a-f]{2}[:-]?){5}[0-9a-f]{2}$", re.IGNORECASE)


def _validate(
    hass: HomeAssistant, data: dict[str, Any], entry_id: str | None = None
) -> dict[str, str]:
    errors: dict[str, str] = {}
    if CONF_MAC in data and not MAC_RE.match(data[CONF_MAC].strip()):
        errors[CONF_MAC] = "invalid_mac"
    prefix = data.get(CONF_TOPIC_PREFIX, "").strip().strip("/")
    if not prefix or any(c in prefix for c in "#+"):
        errors[CONF_TOPIC_PREFIX] = "invalid_prefix"
    elif any(
        e.entry_id != entry_id
        and {**e.data, **e.options}.get(CONF_TOPIC_PREFIX, "").strip("/") == prefix
        for e in hass.config_entries.async_entries(DOMAIN)
    ):
        errors[CONF_TOPIC_PREFIX] = "prefix_in_use"
    if CONF_SYSTEMS in data and not data[CONF_SYSTEMS]:
        errors[CONF_SYSTEMS] = "no_system"
    try:
        ipaddress.ip_address(data.get(CONF_BROADCAST, DEFAULT_BROADCAST).strip())
    except ValueError:
        errors[CONF_BROADCAST] = "invalid_broadcast"
    return errors


def _clean(data: dict[str, Any]) -> dict[str, Any]:
    out = {k: v.strip() if isinstance(v, str) else v for k, v in data.items()}
    if CONF_MAC in out:
        out[CONF_MAC] = format_mac(out[CONF_MAC])
    if CONF_TOPIC_PREFIX in out:
        out[CONF_TOPIC_PREFIX] = out[CONF_TOPIC_PREFIX].strip("/")
    return out


def _connection_schema(d: dict[str, Any]) -> dict:
    return {
        vol.Required(CONF_HOST, default=d.get(CONF_HOST, "")): str,
        vol.Required(CONF_TOPIC_PREFIX, default=d.get(CONF_TOPIC_PREFIX, DEFAULT_TOPIC_PREFIX)): str,
        vol.Required(CONF_BROADCAST, default=d.get(CONF_BROADCAST, DEFAULT_BROADCAST)): str,
        vol.Required(CONF_SYSTEMS, default=d.get(CONF_SYSTEMS, list(SYSTEMS))): SelectSelector(
            SelectSelectorConfig(
                options=list(SYSTEMS),
                multiple=True,
                mode=SelectSelectorMode.LIST,
                translation_key=CONF_SYSTEMS,
            )
        ),
    }


class TinyAgentConfigFlow(ConfigFlow, domain=DOMAIN):
    VERSION = 1

    async def async_step_user(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        if not self.hass.config_entries.async_entries("mqtt"):
            return self.async_abort(reason="mqtt_required")
        errors: dict[str, str] = {}
        if user_input is not None:
            errors = _validate(self.hass, user_input)
            if not errors:
                data = _clean(user_input)
                await self.async_set_unique_id(data[CONF_MAC])
                self._abort_if_unique_id_configured()
                return self.async_create_entry(title=data[CONF_NAME], data=data)
        d = user_input or {}
        schema = vol.Schema(
            {
                vol.Required(CONF_NAME, default=d.get(CONF_NAME, DEFAULT_NAME)): str,
                vol.Required(CONF_MAC, default=d.get(CONF_MAC, "")): str,
                **_connection_schema(d),
            }
        )
        return self.async_show_form(step_id="user", data_schema=schema, errors=errors)

    @staticmethod
    @callback
    def async_get_options_flow(config_entry: ConfigEntry) -> OptionsFlow:
        return TinyAgentOptionsFlow()


class TinyAgentOptionsFlow(OptionsFlow):
    async def async_step_init(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        errors: dict[str, str] = {}
        if user_input is not None:
            errors = _validate(self.hass, user_input, self.config_entry.entry_id)
            if not errors:
                return self.async_create_entry(data=_clean(user_input))
        current = {**self.config_entry.data, **self.config_entry.options, **(user_input or {})}
        return self.async_show_form(
            step_id="init", data_schema=vol.Schema(_connection_schema(current)), errors=errors
        )
