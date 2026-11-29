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


RELEASE_URL = "https://api.github.com/repos/czubamich/hass_uagent/releases/latest"


@pytest.fixture(autouse=True)
def github(aioclient_mock):
    aioclient_mock.get(RELEASE_URL, status=404)
    return aioclient_mock
