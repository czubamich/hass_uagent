"""Constants for TinyAgent."""

DOMAIN = "tinyagent"

CONF_TOPIC_PREFIX = "topic_prefix"
CONF_BROADCAST = "broadcast_address"

DEFAULT_NAME = "PC"
DEFAULT_TOPIC_PREFIX = "tinyagent/pc"
DEFAULT_BROADCAST = "255.255.255.255"

PING_INTERVAL = 10  # seconds
PENDING_TTL = 600  # seconds a boot-target flag stays valid

OS_LINUX = "linux"
OS_WINDOWS = "windows"
SYSTEMS = (OS_LINUX, OS_WINDOWS)

SYSTEM_UNKNOWN = "unknown"
SYSTEM_OFF = "off"

