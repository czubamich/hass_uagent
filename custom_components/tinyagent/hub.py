"""State and actions for one dual-boot PC."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
import json
import logging
import socket
import time

from homeassistant.components import mqtt
from homeassistant.config_entries import ConfigEntry
from homeassistant.const import CONF_HOST, CONF_MAC, CONF_NAME
from homeassistant.core import HomeAssistant, callback
from homeassistant.exceptions import HomeAssistantError
from homeassistant.helpers.aiohttp_client import async_get_clientsession
from homeassistant.helpers.device_registry import format_mac
from homeassistant.helpers.dispatcher import async_dispatcher_send
from homeassistant.helpers.event import async_track_time_interval

from .const import (
    CONF_BROADCAST,
    CONF_TOPIC_PREFIX,
    DEFAULT_BROADCAST,
    GITHUB_REPO,
    PENDING_TTL,
    PING_INTERVAL,
    RELEASE_CHECK_INTERVAL,
    SYSTEM_OFF,
    SYSTEM_UNKNOWN,
    SYSTEMS,
    UPDATE_TIMEOUT,
)

_LOGGER = logging.getLogger(__name__)


@dataclass
class AgentState:
    online: bool = False
    boot_time: int | None = None
    version: str | None = None
    changed: float = 0.0


def magic_packet(mac: str) -> bytes:
    raw = bytes.fromhex(mac.replace(":", "").replace("-", ""))
    return b"\xff" * 6 + raw * 16


class TinyAgentHub:
    """Tracks which OS is running and drives boot/shutdown."""

    def __init__(self, hass: HomeAssistant, entry: ConfigEntry) -> None:
        self.hass = hass
        self.entry = entry
        conf = {**entry.data, **entry.options}
        self.name: str = conf[CONF_NAME]
        self.host: str = conf[CONF_HOST]
        self.mac: str = format_mac(conf[CONF_MAC])
        self.broadcast: str = conf.get(CONF_BROADCAST) or DEFAULT_BROADCAST
        self.prefix: str = conf[CONF_TOPIC_PREFIX].rstrip("/")
        self.signal = f"tinyagent_update_{entry.entry_id}"
        self.agents: dict[str, AgentState] = {os: AgentState() for os in SYSTEMS}
        self.ping_alive = False
        self._privileged: bool | None = False
        self._unsubs: list = []
        self.latest_tag: str | None = None
        self.latest_url: str | None = None
        self.latest_notes: str | None = None
        self.updating: str | None = None
        self._update_result: dict[str, asyncio.Future] = {}

    # ---------- derived state ----------

    @property
    def active_os(self) -> str | None:
        online = [(s.changed, os) for os, s in self.agents.items() if s.online]
        return max(online)[1] if online else None

    @property
    def is_on(self) -> bool:
        return self.ping_alive or self.active_os is not None

    @property
    def system(self) -> str:
        if not self.is_on:
            return SYSTEM_OFF
        return self.active_os or SYSTEM_UNKNOWN

    @property
    def boot_time(self) -> datetime | None:
        os = self.active_os
        ts = self.agents[os].boot_time if os else None
        return datetime.fromtimestamp(ts, timezone.utc) if ts else None

    @property
    def agent_version(self) -> str | None:
        os = self.active_os
        return self.agents[os].version if os else None

    # ---------- lifecycle ----------

    async def async_start(self) -> None:
        self._unsubs.append(
            await mqtt.async_subscribe(
                self.hass, f"{self.prefix}/+/availability", self._on_availability
            )
        )
        self._unsubs.append(
            await mqtt.async_subscribe(self.hass, f"{self.prefix}/+/state", self._on_state)
        )
        self._unsubs.append(
            await mqtt.async_subscribe(
                self.hass, f"{self.prefix}/+/update_status", self._on_update_status
            )
        )
        self._unsubs.append(
            async_track_time_interval(
                self.hass, self._async_ping, timedelta(seconds=PING_INTERVAL)
            )
        )
        self._unsubs.append(
            async_track_time_interval(
                self.hass, self.async_check_release, timedelta(seconds=RELEASE_CHECK_INTERVAL)
            )
        )
        self.entry.async_create_background_task(
            self.hass, self._async_ping(), "tinyagent initial ping"
        )
        self.entry.async_create_background_task(
            self.hass, self.async_check_release(), "tinyagent release check"
        )

    async def async_stop(self) -> None:
        for unsub in self._unsubs:
            unsub()
        self._unsubs.clear()

    def _notify(self) -> None:
        async_dispatcher_send(self.hass, self.signal)

    def _os_from_topic(self, topic: str) -> str | None:
        parts = topic[len(self.prefix) + 1 :].split("/")
        return parts[0] if parts and parts[0] in SYSTEMS else None

    @callback
    def _on_availability(self, msg: mqtt.ReceiveMessage) -> None:
        os = self._os_from_topic(msg.topic)
        if os is None:
            return
        online = msg.payload == "online"
        st = self.agents[os]
        if st.online != online:
            st.online = online
            st.changed = time.monotonic()
            if online:
                # An agent that is up means the PC answers pings too.
                self.ping_alive = True
            self._notify()

    @callback
    def _on_state(self, msg: mqtt.ReceiveMessage) -> None:
        os = self._os_from_topic(msg.topic)
        if os is None or not msg.payload:
            return
        try:
            data = json.loads(msg.payload)
        except ValueError:
            _LOGGER.warning("Invalid state payload on %s: %s", msg.topic, msg.payload)
            return
        st = self.agents[os]
        st.boot_time = data.get("boot_time") or None
        st.version = data.get("version")
        self._notify()

    @callback
    def _on_update_status(self, msg: mqtt.ReceiveMessage) -> None:
        os = self._os_from_topic(msg.topic)
        fut = self._update_result.get(os) if os else None
        if fut is None or fut.done():
            return
        try:
            fut.set_result(json.loads(msg.payload))
        except ValueError:
            fut.set_result({"result": "failed", "error": f"bad status: {msg.payload}"})

    # ---------- updates ----------

    @property
    def latest_version(self) -> str | None:
        return self.latest_tag.lstrip("v") if self.latest_tag else None

    async def async_check_release(self, _now=None) -> None:
        url = f"https://api.github.com/repos/{GITHUB_REPO}/releases/latest"
        try:
            async with async_get_clientsession(self.hass).get(
                url, headers={"Accept": "application/vnd.github+json"}, timeout=30
            ) as resp:
                if resp.status == 404:
                    return  # no release yet
                resp.raise_for_status()
                data = await resp.json()
        except Exception as err:  # noqa: BLE001
            _LOGGER.debug("Release check failed: %s", err)
            return
        self.latest_tag = data.get("tag_name")
        self.latest_url = data.get("html_url")
        self.latest_notes = data.get("body")
        self._notify()

    async def async_update_agent(self, os: str) -> None:
        """Ask the running agent `os` to update itself and wait for the result."""
        if not self.agents[os].online:
            raise HomeAssistantError(f"The {os} agent is not running; boot {os} first")
        if self.updating:
            raise HomeAssistantError("An update is already in progress")
        fut: asyncio.Future = self.hass.loop.create_future()
        self._update_result[os] = fut
        self.updating = os
        self._notify()
        deadline = time.monotonic() + UPDATE_TIMEOUT
        try:
            await self._publish("command", "update", False)
            async with asyncio.timeout(UPDATE_TIMEOUT):
                status = await fut
            result = status.get("result")
            if result == "failed":
                raise HomeAssistantError(f"Agent update failed: {status.get('error')}")
            if result == "updated":
                # Wait for the restarted agent to report the new version.
                want = str(status.get("version", "")).lstrip("v")
                while self.agents[os].version != want:
                    if time.monotonic() > deadline:
                        raise HomeAssistantError(
                            f"Agent updated to {want} but did not come back in time"
                        )
                    await asyncio.sleep(1)
        except TimeoutError as err:
            raise HomeAssistantError("No response from the agent") from err
        finally:
            self._update_result.pop(os, None)
            self.updating = None
            self._notify()

    # ---------- ping ----------

    async def _async_ping(self, _now=None) -> None:
        alive = await self._ping()
        if alive != self.ping_alive:
            self.ping_alive = alive
            self._notify()

    async def _ping(self) -> bool:
        if self._privileged is not None:
            from icmplib import SocketPermissionError, async_ping

            try:
                r = await async_ping(
                    self.host, count=2, interval=0.2, timeout=1, privileged=self._privileged
                )
                return r.is_alive
            except SocketPermissionError:
                if not self._privileged:
                    self._privileged = True
                    return await self._ping()
                _LOGGER.debug("icmplib has no permission, falling back to ping binary")
                self._privileged = None
            except Exception as err:  # noqa: BLE001 - resolution errors etc.
                _LOGGER.debug("Ping of %s failed: %s", self.host, err)
                return False
        proc = await asyncio.create_subprocess_exec(
            "ping", "-c", "1", "-W", "1", self.host,
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )
        return await proc.wait() == 0

    # ---------- actions ----------

    def _send_wol(self) -> None:
        packet = magic_packet(self.mac)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
            for _ in range(3):
                s.sendto(packet, (self.broadcast, 9))

    async def async_wake(self) -> None:
        _LOGGER.debug("Sending WoL to %s via %s", self.mac, self.broadcast)
        await self.hass.async_add_executor_job(self._send_wol)

    async def _publish(self, topic: str, payload: str, retain: bool) -> None:
        await mqtt.async_publish(self.hass, f"{self.prefix}/{topic}", payload, 0, retain)

    async def async_boot(self) -> None:
        """Power on into the default OS (no-op when already on)."""
        if not self.is_on:
            await self.async_wake()

    async def async_boot_to(self, target: str) -> None:
        """Get the PC running `target`, from any state."""
        if self.active_os == target:
            await self._publish("pending_boot", "", True)
            return
        payload = json.dumps({"target": target, "expires": int(time.time()) + PENDING_TTL})
        await self._publish("pending_boot", payload, True)
        if self.active_os is None:
            # Off, or on but no agent yet: WoL is harmless if it is already
            # booting; the agent picks the flag up when it connects.
            await self.async_wake()

    async def async_shutdown(self) -> None:
        await self._publish("pending_boot", "", True)
        await self._publish("command", "shutdown", False)
