import json
import time
from datetime import timedelta

import pytest

from homeassistant import config_entries
from homeassistant.core import HomeAssistant
from homeassistant.data_entry_flow import FlowResultType
from pytest_homeassistant_custom_component.common import (
    MockConfigEntry,
    async_fire_mqtt_message,
    async_fire_time_changed,
)

from custom_components.tinyagent.const import DOMAIN
from custom_components.tinyagent.hub import magic_packet

DATA = {
    "name": "PC",
    "mac": "aa:bb:cc:dd:ee:ff",
    "host": "192.168.1.50",
    "topic_prefix": "tinyagent/pc",
    "broadcast_address": "255.255.255.255",
}


@pytest.fixture
async def entry(hass, mqtt_mock, ping, wol):
    e = MockConfigEntry(domain=DOMAIN, data=DATA, unique_id=DATA["mac"], title="PC")
    e.add_to_hass(hass)
    assert await hass.config_entries.async_setup(e.entry_id)
    await hass.async_block_till_done()
    yield e
    if e.state is config_entries.ConfigEntryState.LOADED:
        assert await hass.config_entries.async_unload(e.entry_id)
        await hass.async_block_till_done()


def states(hass):
    return (
        hass.states.get("binary_sensor.pc").state,
        hass.states.get("sensor.pc_system").state,
        hass.states.get("sensor.pc_uptime").state,
    )


def published(mqtt_mock):
    return [(c.args[0], c.args[1], c.args[3]) for c in mqtt_mock.async_publish.call_args_list]


async def press(hass, key):
    await hass.services.async_call("button", "press", {"entity_id": f"button.pc_{key}"}, blocking=True)
    await hass.async_block_till_done()


async def test_config_flow(hass: HomeAssistant, mqtt_mock, ping, wol):
    r = await hass.config_entries.flow.async_init(DOMAIN, context={"source": config_entries.SOURCE_USER})
    assert r["type"] is FlowResultType.FORM
    bad = {**DATA, "mac": "nope", "topic_prefix": "a/#"}
    r = await hass.config_entries.flow.async_configure(r["flow_id"], bad)
    assert r["errors"] == {"mac": "invalid_mac", "topic_prefix": "invalid_prefix"}
    r = await hass.config_entries.flow.async_configure(
        r["flow_id"], {**DATA, "mac": "AA-BB-CC-DD-EE-FF", "topic_prefix": "tinyagent/pc/"}
    )
    assert r["type"] is FlowResultType.CREATE_ENTRY
    assert r["data"]["mac"] == "aa:bb:cc:dd:ee:ff"
    assert r["data"]["topic_prefix"] == "tinyagent/pc"
    await hass.async_block_till_done()
    e = hass.config_entries.async_entries(DOMAIN)[0]
    assert await hass.config_entries.async_unload(e.entry_id)
    await hass.async_block_till_done()


async def test_states(hass: HomeAssistant, entry, mqtt_mock, ping, wol):
    assert states(hass) == ("off", "off", "unknown")

    hub = hass.config_entries.async_entries(DOMAIN)[0].runtime_data
    ping.return_value = True
    await hub._async_ping()
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "unknown")

    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "online")
    async_fire_mqtt_message(
        hass, "tinyagent/pc/linux/state", json.dumps({"os": "linux", "boot_time": 1764400000, "version": "0.1.0"})
    )
    await hass.async_block_till_done()
    assert states(hass) == ("on", "linux", "2025-11-29T07:06:40+00:00")
    assert hass.states.get("sensor.pc_agent_version").state == "0.1.0"

    # Switch outside HA: linux stops cleanly, windows comes up.
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "offline")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "stopping")
    async_fire_mqtt_message(hass, "tinyagent/pc/windows/availability", "online")
    await hass.async_block_till_done()
    assert states(hass)[1] == "windows"

    async_fire_mqtt_message(hass, "tinyagent/pc/windows/availability", "offline")
    ping.return_value = False
    await hub._async_ping()
    await hass.async_block_till_done()
    assert states(hass) == ("off", "off", "unknown")


async def test_buttons_when_off(hass: HomeAssistant, entry, mqtt_mock, ping, wol):
    await press(hass, "boot")
    assert wol.call_count == 1
    assert published(mqtt_mock) == []

    await press(hass, "boot_to_windows")
    assert wol.call_count == 2
    (topic, payload, retain), = published(mqtt_mock)
    assert topic == "tinyagent/pc/pending_boot" and retain
    p = json.loads(payload)
    assert p["target"] == "windows" and p["expires"] > time.time() + 500


async def test_buttons_when_running(hass: HomeAssistant, entry, mqtt_mock, ping, wol):
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "online")
    await hass.async_block_till_done()

    await press(hass, "boot")
    await press(hass, "boot_to_linux")  # already there: just clears the flag
    assert published(mqtt_mock) == [("tinyagent/pc/pending_boot", "", True)]
    mqtt_mock.async_publish.reset_mock()

    await press(hass, "boot_to_windows")  # running: flag only, no WoL
    assert wol.call_count == 0
    assert json.loads(published(mqtt_mock)[0][1])["target"] == "windows"
    mqtt_mock.async_publish.reset_mock()

    await press(hass, "shutdown")
    assert published(mqtt_mock) == [
        ("tinyagent/pc/pending_boot", "", True),
        ("tinyagent/pc/command", "shutdown", False),
    ]


async def test_unload(hass: HomeAssistant, entry):
    assert await hass.config_entries.async_unload(entry.entry_id)
    await hass.async_block_till_done()


async def test_magic_packet():
    p = magic_packet("aa:bb:cc:dd:ee:ff")
    assert len(p) == 102 and p[:6] == b"\xff" * 6 and p[6:12] == bytes.fromhex("aabbccddeeff")


async def test_booting_state_from_off(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    assert states(hass)[:2] == ("off", "off")
    await press(hass, "boot")
    assert states(hass)[:2] == ("on", "pending")  # firmware/boot loader, no ping yet

    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "online")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "linux")


async def test_booting_state_bounce(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    await press(hass, "boot_to_windows")
    assert states(hass)[:2] == ("on", "pending")
    # Remembered OS comes up first on the way to Windows: still "unknown".
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "online")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "pending")
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "offline")
    async_fire_mqtt_message(hass, "tinyagent/pc/windows/availability", "online")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "windows")


async def test_booting_state_times_out(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    await press(hass, "boot")
    assert states(hass)[0] == "on"
    freezer.tick(timedelta(seconds=181))
    async_fire_time_changed(hass)
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("off", "off")


async def test_pending_when_switching_running_os(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "online")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "linux")
    await press(hass, "boot_to_windows")
    assert states(hass)[:2] == ("on", "pending")  # immediately, before the reboot
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "offline")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "pending")  # firmware + Limine
    async_fire_mqtt_message(hass, "tinyagent/pc/windows/availability", "online")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "windows")


async def set_ping(hass, ping, alive):
    hub = hass.config_entries.async_entries(DOMAIN)[0].runtime_data
    ping.return_value = alive
    await hub._async_ping()
    await hass.async_block_till_done()


async def linux_running(hass, ping):
    await set_ping(hass, ping, True)
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "online")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "linux")


async def test_clean_shutdown_from_os(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    await linux_running(hass, ping)
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "offline")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "stopping")
    await set_ping(hass, ping, False)
    assert states(hass)[:2] == ("off", "off")


async def test_reboot_from_os(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    await linux_running(hass, ping)
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "offline")
    await hass.async_block_till_done()
    await set_ping(hass, ping, False)
    assert states(hass)[:2] == ("off", "off")
    await set_ping(hass, ping, True)  # back within the window: a reboot
    assert states(hass)[:2] == ("on", "pending")
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "online")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "linux")


async def test_lost_agent_is_unknown(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    await linux_running(hass, ping)
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "lost")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "unknown")


async def test_shutdown_button_shows_stopping(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    await linux_running(hass, ping)
    await press(hass, "shutdown")
    assert states(hass)[:2] == ("on", "stopping")
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "offline")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "stopping")
    await set_ping(hass, ping, False)
    assert states(hass)[:2] == ("off", "off")


async def test_switch_does_not_show_stopping(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    await linux_running(hass, ping)
    await press(hass, "boot_to_windows")
    async_fire_mqtt_message(hass, "tinyagent/pc/linux/availability", "offline")
    await hass.async_block_till_done()
    assert states(hass)[:2] == ("on", "pending")


async def test_ha_clears_expired_flag(hass: HomeAssistant, entry, mqtt_mock, ping, wol, freezer):
    async_fire_mqtt_message(
        hass, "tinyagent/pc/pending_boot", json.dumps({"target": "windows", "expires": int(time.time()) + 600})
    )
    await hass.async_block_till_done()
    assert published(mqtt_mock) == []
    freezer.tick(timedelta(seconds=601))
    async_fire_time_changed(hass)
    await hass.async_block_till_done()
    assert published(mqtt_mock) == [("tinyagent/pc/pending_boot", "", True)]
    mqtt_mock.async_publish.reset_mock()
    # A stale flag found at startup is cleared at once.
    async_fire_mqtt_message(
        hass, "tinyagent/pc/pending_boot", json.dumps({"target": "linux", "expires": int(time.time()) - 5})
    )
    await hass.async_block_till_done()
    assert published(mqtt_mock) == [("tinyagent/pc/pending_boot", "", True)]


async def test_single_os_has_no_switch_buttons(hass: HomeAssistant, mqtt_mock, ping, wol):
    e = MockConfigEntry(
        domain=DOMAIN,
        data={**DATA, "mac": "11:22:33:44:55:66", "name": "Laptop", "topic_prefix": "tinyagent/laptop", "systems": ["windows"]},
        unique_id="11:22:33:44:55:66",
        title="Laptop",
    )
    e.add_to_hass(hass)
    assert await hass.config_entries.async_setup(e.entry_id)
    await hass.async_block_till_done()
    assert hass.states.get("button.laptop_boot") is not None
    assert hass.states.get("button.laptop_shutdown") is not None
    assert hass.states.get("button.laptop_boot_to_linux") is None
    assert hass.states.get("button.laptop_boot_to_windows") is None
    async_fire_mqtt_message(hass, "tinyagent/laptop/windows/availability", "online")
    await hass.async_block_till_done()
    assert hass.states.get("sensor.laptop_system").state == "windows"
    assert await hass.config_entries.async_unload(e.entry_id)
    await hass.async_block_till_done()


async def test_two_pcs_need_distinct_prefixes(hass: HomeAssistant, entry, mqtt_mock, ping, wol):
    r = await hass.config_entries.flow.async_init(DOMAIN, context={"source": config_entries.SOURCE_USER})
    r = await hass.config_entries.flow.async_configure(
        r["flow_id"], {**DATA, "mac": "11:22:33:44:55:66", "name": "Laptop", "systems": ["linux"]}
    )
    assert r["errors"] == {"topic_prefix": "prefix_in_use"}
    r = await hass.config_entries.flow.async_configure(
        r["flow_id"], {**DATA, "mac": "11:22:33:44:55:66", "name": "Laptop", "topic_prefix": "tinyagent/laptop", "systems": []}
    )
    assert r["errors"] == {"systems": "no_system"}


async def test_switching_to_single_os_removes_buttons(hass: HomeAssistant, entry, mqtt_mock, ping, wol):
    assert hass.states.get("button.pc_boot_to_windows") is not None
    r = await hass.config_entries.options.async_init(entry.entry_id)
    r = await hass.config_entries.options.async_configure(
        r["flow_id"],
        {"host": DATA["host"], "topic_prefix": DATA["topic_prefix"], "broadcast_address": DATA["broadcast_address"], "systems": ["linux"]},
    )
    assert r["type"] is FlowResultType.CREATE_ENTRY
    await hass.async_block_till_done()
    from homeassistant.helpers import entity_registry as er

    reg = er.async_get(hass)
    assert reg.async_get("button.pc_boot_to_windows") is None
    assert reg.async_get("button.pc_boot_to_linux") is None
    assert hass.states.get("button.pc_boot") is not None


async def test_system_sensor_lists_actions(hass: HomeAssistant, entry):
    attrs = hass.states.get("sensor.pc_system").attributes
    assert attrs["tinyagent_device"] == "PC"
    assert attrs["tinyagent_systems"] == ["linux", "windows"]
    assert attrs["tinyagent_actions"] == {
        "boot": "button.pc_boot",
        "boot_to_linux": "button.pc_boot_to_linux",
        "boot_to_windows": "button.pc_boot_to_windows",
        "shutdown": "button.pc_shutdown",
    }
