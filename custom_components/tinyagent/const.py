"""Constants for TinyAgent."""

DOMAIN = "tinyagent"

CONF_TOPIC_PREFIX = "topic_prefix"
CONF_BROADCAST = "broadcast_address"
CONF_SYSTEMS = "systems"  # OSes installed on this PC; switching needs both

DEFAULT_NAME = "PC"
DEFAULT_TOPIC_PREFIX = "tinyagent/pc"
DEFAULT_BROADCAST = "255.255.255.255"

PING_INTERVAL = 10  # seconds
PENDING_TTL = 600  # seconds a boot-target flag stays valid
BOOT_GRACE = 180  # seconds to show "booting" (on/unknown) after WoL or a switch

OS_LINUX = "linux"
OS_WINDOWS = "windows"
SYSTEMS = (OS_LINUX, OS_WINDOWS)

SYSTEM_UNKNOWN = "unknown"
SYSTEM_PENDING = "pending"  # booting/switching after a request from HA
SYSTEM_STOPPING = "stopping"  # shutting down / rebooting (clean stop)
SYSTEM_OFF = "off"

