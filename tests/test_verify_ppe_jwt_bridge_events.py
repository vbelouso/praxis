"""Verify JWT bridge Keycloak event parsing."""

import importlib.util
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/verify-ppe-jwt-bridge-events.py"
SPEC = importlib.util.spec_from_file_location("verify_events", SCRIPT)
VERIFY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VERIFY)


class VerifyPpeJwtBridgeEventsTests(unittest.TestCase):
    def test_expected_events_are_detected(self):
        events = [
            {"type": "JWT_AUTHORIZATION_GRANT"},
            {"type": "TOKEN_EXCHANGE"},
        ]
        self.assertTrue(VERIFY.expected_events_present(events))


    def test_missing_event_is_rejected(self):
        events = [{"type": "JWT_AUTHORIZATION_GRANT"}]
        self.assertFalse(VERIFY.expected_events_present(events))


if __name__ == "__main__":
    unittest.main()
