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
from homeassistant.helpers.device_registry import format_mac
from homeassistant.helpers.dispatcher import async_dispatcher_send
from homeassistant.helpers.event import async_call_later, async_track_time_interval
from homeassistant.util import dt as dt_util

from .const import (
    BOOT_GRACE,
    CONF_BROADCAST,
    CONF_SYSTEMS,
    CONF_TOPIC_PREFIX,
    DEFAULT_BROADCAST,
    PENDING_TTL,
    PING_INTERVAL,
    SYSTEM_OFF,
    SYSTEM_PENDING,
    SYSTEM_STOPPING,
    SYSTEM_UNKNOWN,
    SYSTEMS,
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
        self.systems: list[str] = [s for s in SYSTEMS if s in conf.get(CONF_SYSTEMS, SYSTEMS)]
        self.signal = f"tinyagent_update_{entry.entry_id}"
        self.agents: dict[str, AgentState] = {os: AgentState() for os in SYSTEMS}
        self.ping_alive = False
        self._privileged: bool | None = False
        self._unsubs: list = []
        # Time-limited windows that shape the reported state:
        #   transition  after WoL / a switch request until the target OS reports in
        #   stopping    after a clean agent stop / HA shutdown until ping stops
        #   rebooting   after ping stopped following a clean stop: if the PC answers
        #               again within the window, it is rebooting -> "pending"
        self._windows: dict[str, tuple[datetime, object]] = {}
        self._transition_target: str | None = None  # None: any OS
        self._pending_clear = None


    @property
    def dual_boot(self) -> bool:
        return len(self.systems) > 1

    # ---------- derived state ----------

    @property
    def active_os(self) -> str | None:
        online = [(s.changed, os) for os, s in self.agents.items() if s.online]
        return max(online)[1] if online else None

    def _active(self, name: str) -> bool:
        w = self._windows.get(name)
        return w is not None and dt_util.utcnow() < w[0]

    def _open(self, name: str) -> None:
        self._close(name, notify=False)

        @callback
        def _expired(_now) -> None:
            self._windows.pop(name, None)
            self._notify()

        until = dt_util.utcnow() + timedelta(seconds=BOOT_GRACE)
        self._windows[name] = (until, async_call_later(self.hass, BOOT_GRACE, _expired))

    @callback
    def _close(self, name: str, notify: bool = True) -> None:
        w = self._windows.pop(name, None)
        if w:
            w[1]()  # cancel timer
            if notify:
                self._notify()

    @property
    def in_transition(self) -> bool:
        return self._active("transition")

    @property
    def is_on(self) -> bool:
        return self.ping_alive or self.active_os is not None or self.in_transition

    @property
    def system(self) -> str:
        if not self.is_on:
            return SYSTEM_OFF
        active = self.active_os
        if self._active("stopping"):
            return SYSTEM_STOPPING
        if self.in_transition and (active is None or self._transition_target not in (None, active)):
            return SYSTEM_PENDING  # booting, or passing through the other OS on the way
        return active or SYSTEM_UNKNOWN

    def _start_transition(self, target: str | None) -> None:
        self._close("stopping", notify=False)
        self._close("rebooting", notify=False)
        self._open("transition")
        self._transition_target = target
        self._notify()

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
            await mqtt.async_subscribe(self.hass, f"{self.prefix}/pending_boot", self._on_pending)
        )
        self._unsubs.append(
            async_track_time_interval(
                self.hass, self._async_ping, timedelta(seconds=PING_INTERVAL)
            )
        )
        self.entry.async_create_background_task(
            self.hass, self._async_ping(), "tinyagent initial ping"
        )


    async def async_stop(self) -> None:
        for name in list(self._windows):
            self._close(name, notify=False)
        if self._pending_clear:
            self._pending_clear()
            self._pending_clear = None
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
                self._close("stopping", notify=False)
                self._close("rebooting", notify=False)
                if self._transition_target in (None, os):
                    self._close("transition", notify=False)
            elif msg.payload == "offline" and not self.in_transition and self.ping_alive:
                # Clean stop (shutdown/reboot from the OS); "lost" (LWT) is a crash.
                self._open("stopping")
            self._notify()

    @callback
    def _on_pending(self, msg: mqtt.ReceiveMessage) -> None:
        """Clear the retained boot flag when it expires (by HA's clock)."""
        if self._pending_clear:
            self._pending_clear()
            self._pending_clear = None
        if not msg.payload:
            return
        try:
            expires = float(json.loads(msg.payload).get("expires", 0))
        except (ValueError, AttributeError):
            expires = 0
        delay = max(0.0, expires - time.time())

        @callback
        def _clear(_now=None) -> None:
            self._pending_clear = None
            self.hass.async_create_task(self._publish("pending_boot", "", True))

        if delay == 0:
            _clear()
        else:
            self._pending_clear = async_call_later(self.hass, delay, _clear)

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

    # ---------- ping ----------

    async def _async_ping(self, _now=None) -> None:
        alive = await self._ping()
        if alive == self.ping_alive:
            return
        self.ping_alive = alive
        if not alive and self._active("stopping"):
            self._close("stopping", notify=False)
            self._open("rebooting")
        elif alive and self._active("rebooting") and self.active_os is None:
            # Came back right after a clean stop: it was a reboot.
            self._start_transition(None)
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
            self._start_transition(None)
            await self.async_wake()

    async def async_boot_to(self, target: str) -> None:
        """Get the PC running `target`, from any state."""
        if self.active_os == target:
            await self._publish("pending_boot", "", True)
            return
        # `expires` is HA's clock; HA itself clears the flag (see _on_pending),
        # agents don't look at it, so a wrong PC clock can't break switching.
        payload = json.dumps({"target": target, "expires": int(time.time()) + PENDING_TTL})
        await self._publish("pending_boot", payload, True)
        self._start_transition(target)
        if self.active_os is None:
            # Off, or on but no agent yet: WoL is harmless if it is already
            # booting; the agent picks the flag up when it connects.
            await self.async_wake()

    async def async_shutdown(self) -> None:
        self._close("transition", notify=False)
        self._close("rebooting", notify=False)
        if self.is_on:
            self._open("stopping")
        self._notify()
        await self._publish("pending_boot", "", True)
        await self._publish("command", "shutdown", False)
