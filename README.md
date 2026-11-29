# TinyAgent

Control a dual-boot (Linux + Windows) PC from Home Assistant: see whether it is on and which OS is running, boot it straight into Linux or Windows from any state, or shut it down.

Two parts:

- **`agent/`**: a ~600 KB Rust binary that runs as a systemd service on Linux and as a Windows service on Windows. It talks MQTT and sets UEFI `BootNext` directly, so it does not depend on `efibootmgr`, `bcdedit` or the bootloader.
- **`custom_components/tinyagent/`**: a Home Assistant integration that installs through HACS. It handles ping, Wake-on-LAN and the boot logic, and shows everything as one device.

## Entities

| Entity | Values |
|---|---|
| `binary_sensor.pc` | on / off (ping or an agent online) |
| `sensor.pc_system` | `linux` / `windows` / `pending` (booting or switching after an HA request, up to 3 min) / `unknown` (on, no agent reporting) / `off` |
| `sensor.pc_uptime` | boot time (timestamp) |
| `button.pc_boot` | WoL into the default OS, no-op if on |
| `button.pc_boot_to_linux` / `button.pc_boot_to_windows` | gets the PC into that OS from any state |
| `button.pc_shutdown` | powers off whichever OS is running |
| `sensor.pc_agent_version` | version of the running agent (diagnostic) |

## How switching works

Home Assistant sets a retained, one-shot flag `pending_boot = {"target": "windows", "expires": ...}` and sends WoL if the PC is off. Whichever agent is running picks it up:

- **target is the running OS:** the agent clears the flag and does nothing else.
- **target is the other OS:** the agent clears the flag, sets UEFI `BootNext` to the other OS and reboots right away.

**With Limine (12.x, Boot Loader Interface):** each agent publishes the Limine menu entry it was booted from (`LoaderEntrySelected`). Switching then sets `BootNext` to Limine plus `LoaderEntryOneShot` to the target's entry. Every boot goes through Limine, so `remember_last_entry: yes` keeps working: a normal power-on (button or `boot`) starts the last-used OS, while HA's `boot_to_*` always reaches its target. Without the interface, the agent falls back to `BootNext` pointing straight at the target's UEFI entry.

A cold boot into the OS that is not the default goes WoL → the default/remembered OS → its agent reboots into the target. The flag is cleared before any reboot, so a failure cannot cause a reboot loop. It also expires after 10 minutes, so a WoL that never arrives cannot take over a later manual boot.

### MQTT topics (`prefix` = `tinyagent/pc` by default)

| Topic | Payload | Retained | Written by |
|---|---|---|---|
| `{prefix}/{linux,windows}/availability` | `online` / `offline` (LWT) | yes | agent |
| `{prefix}/{linux,windows}/state` | `{"os","boot_time","version"}` | yes | agent |
| `{prefix}/pending_boot` | `{"target","expires"}` or empty | yes | HA (agent clears) |
| `{prefix}/command` | `shutdown` | no | HA |
| `{prefix}/{linux,windows}/loader_entry` | Limine entry id, e.g. `CachyOS.linux-cachyos` | yes | agent |

## Setup

### 1. PC firmware and OS settings

- **BIOS (MSI):** disable *ErP*, enable *Resume by PCI-E/Networking device*.
- **Windows:**
  - Turn off *Fast Startup*.
  - In the network adapter's Advanced tab, enable *Wake on Magic Packet* and *Shutdown Wake-On-LAN*.
  - Optionally, set the RTC to UTC: `reg add "HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation" /v RealTimeIsUniversal /t REG_DWORD /d 1 /f`.
- **Linux (NetworkManager):** `nmcli connection modify <conn> 802-3-ethernet.wake-on-lan magic`.
- **Limine:** a short menu `timeout` (for example 1–2 s) makes the cold-boot-to-Windows bounce faster.
- **Home Assistant:** an MQTT user for the agents.

### 2. Agent on Linux

```sh
cargo build --release --manifest-path agent/Cargo.toml   # or download a release binary
sudo install -m755 agent/target/release/tinyagent /usr/local/bin/tinyagent
sudo tinyagent install        # first run writes /etc/tinyagent.toml, edit it
sudo tinyagent list-boot      # check that linux/windows resolve to the right entries
sudo tinyagent install        # installs + starts tinyagent.service
journalctl -u tinyagent -f
```

### 3. Agent on Windows (elevated terminal)

```powershell
mkdir "C:\Program Files\TinyAgent"; copy tinyagent.exe "C:\Program Files\TinyAgent\"
cd "C:\Program Files\TinyAgent"
.\tinyagent.exe install       # first run writes C:\ProgramData\tinyagent\tinyagent.toml, edit it
.\tinyagent.exe list-boot
.\tinyagent.exe install       # installs + starts the service, opens ICMP echo in the firewall
```

The Windows log is written to `C:\ProgramData\tinyagent\tinyagent.log`.

Use the same `tinyagent.toml` settings on both systems. `linux_entry` and `windows_entry` are either 4 hex digits (`"0003"`) or part of the UEFI entry description shown by `list-boot`.

### 4. Home Assistant

Add this repo in HACS as a custom repository (category *Integration*), install it, restart HA, then go to *Settings → Devices → Add integration → TinyAgent*. Enter:
- the PC's MAC and IP (both systems share them);
- the topic prefix, which must match `topic_prefix` in the agent config;
- the WoL broadcast address.

## Updates

- **Agent:** with `auto_update = true` (the default), the agent checks GitHub Releases 2 minutes after start and then every 6 hours. It downloads a newer release with the system `curl`, verifies it against its `.sha256`, swaps the binary and restarts its service. Only the agent restarts, not the PC. `tinyagent update` does the same on demand, and `tinyagent update --check` only reports.
- **Integration:** updated through HACS.

GitHub Actions builds a release when a `v*` tag is pushed.

## Agent CLI

```
tinyagent run [--dry-run]     foreground; --dry-run only logs BootNext/reboot/poweroff
tinyagent install | uninstall
tinyagent list-boot
tinyagent boot-next <linux|windows|XXXX>
tinyagent update [--check]
```

## Development

```sh
cd agent && cargo test
pip install -r requirements_test.txt && pytest   # Python 3.14
```
