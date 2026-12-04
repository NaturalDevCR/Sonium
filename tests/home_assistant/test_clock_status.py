"""Contract tests for clock diagnostics from Sonium's REST and event payloads."""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

_MODULE_PATH = Path(__file__).resolve().parents[2] / "custom_components/sonium/models.py"
_SPEC = importlib.util.spec_from_file_location("sonium_models", _MODULE_PATH)
assert _SPEC and _SPEC.loader
_MODULE = importlib.util.module_from_spec(_SPEC)
sys.modules[_SPEC.name] = _MODULE
_SPEC.loader.exec_module(_MODULE)


class ClockStatusTests(unittest.TestCase):
    def test_preserves_the_reported_clock_state(self) -> None:
        clock = _MODULE.ClockStatus.from_status(
            {
                "clock": {
                    "configured_mode": "ptp_hardware",
                    "effective_mode": "ptp_software",
                    "state": "holdover",
                    "recovery": "fallback",
                    "uncertainty_us": 1250,
                    "holdover_ms": 400,
                    "last_sync_age_ms": 1800,
                    "warning": "Waiting for an external clock",
                }
            }
        )

        self.assertEqual(clock.configured_mode, "ptp_hardware")
        self.assertEqual(clock.effective_mode, "ptp_software")
        self.assertEqual(clock.state, "holdover")
        self.assertEqual(clock.recovery, "fallback")
        self.assertEqual(clock.uncertainty_us, 1250)
        self.assertEqual(clock.holdover_ms, 400)
        self.assertEqual(clock.last_sync_age_ms, 1800)
        self.assertEqual(clock.warning, "Waiting for an external clock")

    def test_distinguishes_waiting_from_an_old_server(self) -> None:
        clock = _MODULE.ClockStatus.from_status(
            {
                "clock": {
                    "configured_mode": "system",
                    "effective_mode": None,
                    "state": "unavailable",
                    "recovery": "waiting",
                }
            }
        )

        self.assertEqual(clock.state, "unavailable")
        self.assertEqual(clock.recovery, "waiting")
        self.assertIsNone(clock.effective_mode)
        self.assertIsNone(clock.uncertainty_us)
        for old_status in ({"version": "0.1.92"}, {"clock": None}):
            with self.subTest(old_status=old_status):
                self.assertIsNone(_MODULE.ClockStatus.from_status(old_status))

    def test_keeps_unreported_client_uncertainty_unknown(self) -> None:
        old_report = _MODULE.HealthReport.from_dict({"jitter_ms": 5})
        measured_report = _MODULE.HealthReport.from_dict(
            {"jitter_ms": 5, "clock_uncertainty_us": 0}
        )

        self.assertIsNone(old_report.clock_uncertainty_us)
        self.assertEqual(measured_report.clock_uncertainty_us, 0)
