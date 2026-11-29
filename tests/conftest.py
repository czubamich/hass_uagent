from unittest.mock import AsyncMock, patch

import pytest

pytest_plugins = ["pytest_homeassistant_custom_component"]


@pytest.fixture(autouse=True)
def auto_enable_custom_integrations(enable_custom_integrations):
    yield


@pytest.fixture
def ping():
    with patch(
        "custom_components.tinyagent.hub.TinyAgentHub._ping", new_callable=AsyncMock
    ) as m:
        m.return_value = False
        yield m


@pytest.fixture
def wol():
    with patch("custom_components.tinyagent.hub.TinyAgentHub._send_wol") as m:
        yield m


@pytest.fixture
def expected_lingering_timers() -> bool:
    # The mocked MQTT client from `mqtt_mock` leaves its own periodic timer.
    return True

