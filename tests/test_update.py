import asyncio
import json

import pytest
from homeassistant.config_entries import ConfigEntryState
from homeassistant.exceptions import HomeAssistantError
from pytest_homeassistant_custom_component.common import MockConfigEntry, async_fire_mqtt_message

from custom_components.tinyagent.const import DOMAIN

from .conftest import RELEASE_URL
from .test_integration import DATA


@pytest.fixture
async def entry(hass, mqtt_mock, ping, wol, github):
    github.clear_requests()
    github.get(
        RELEASE_URL,
        json={"tag_name": "v0.2.0", "html_url": "https://example/rel", "body": "notes"},
    )
    e = MockConfigEntry(domain=DOMAIN, data=DATA, unique_id=DATA["mac"], title="PC")
    e.add_to_hass(hass)
    assert await hass.config_entries.async_setup(e.entry_id)
    await hass.async_block_till_done()
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "online")
    async_fire_mqtt_message(
        hass, "tinyagent/pc/linux/state", json.dumps({"os": "linux", "boot_time": 1, "version": "0.1.0"})
    )
    await hass.async_block_till_done()
    yield e
    if e.state is ConfigEntryState.LOADED:
        assert await hass.config_entries.async_unload(e.entry_id)
        await hass.async_block_till_done()


async def install(hass, os):
    return hass.async_create_task(
        hass.services.async_call("update", "install", {"entity_id": f"update.pc_{os}_agent"}, blocking=True)
    )


async def test_update_available(hass, entry):
    st = hass.states.get("update.pc_linux_agent")
    assert st.state == "on"
    assert st.attributes["installed_version"] == "0.1.0"
    assert st.attributes["latest_version"] == "0.2.0"
    assert hass.states.get("update.pc_windows_agent").state == "unknown"


async def test_install_not_running(hass, entry):
    with pytest.raises(HomeAssistantError, match="not running"):
        await hass.services.async_call(
            "update", "install", {"entity_id": "update.pc_windows_agent"}, blocking=True
        )


async def test_install_success(hass, entry, mqtt_mock):
    task = await install(hass, "linux")
    await asyncio.sleep(0.05)
    assert ("tinyagent/pc/command", "update") in [(c.args[0], c.args[1]) for c in mqtt_mock.async_publish.call_args_list]
    assert hass.states.get("update.pc_linux_agent").attributes["in_progress"] is True
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/update_status", json.dumps({"result": "updated", "version": "v0.2.0"}))
    await asyncio.sleep(0.05)
    async_fire_mqtt_message(
        hass, "tinyagent/pc/linux/state", json.dumps({"os": "linux", "boot_time": 2, "version": "0.2.0"})
    )
    await task
    st = hass.states.get("update.pc_linux_agent")
    assert st.state == "off" and st.attributes["in_progress"] is False


async def test_install_failure(hass, entry):
    task = await install(hass, "linux")
    await asyncio.sleep(0.05)
    async_fire_mqtt_message(
        hass, "tinyagent/pc/linux/update_status", json.dumps({"result": "failed", "error": "checksum mismatch"})
    )
    with pytest.raises(HomeAssistantError, match="checksum mismatch"):
        await task
    assert hass.states.get("update.pc_linux_agent").attributes["in_progress"] is False
