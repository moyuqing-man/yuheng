# -*- coding: utf-8 -*-
"""P2：只读硬件枚举及可选后端失败降级测试。"""
from __future__ import annotations

import json
import sys
import unittest
from types import SimpleNamespace
from unittest import mock

ROOT = __import__("pathlib").Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import hardware  # noqa: E402


def _fake_serial_modules(ports):
    """注入假的 serial.tools.list_ports，使用例不依赖本机是否安装 pyserial。"""
    import types

    serial_mod = types.ModuleType("serial")
    tools_mod = types.ModuleType("serial.tools")
    list_ports_mod = types.ModuleType("serial.tools.list_ports")
    list_ports_mod.comports = lambda: list(ports)
    tools_mod.list_ports = list_ports_mod
    serial_mod.tools = tools_mod
    return {
        "serial": serial_mod,
        "serial.tools": tools_mod,
        "serial.tools.list_ports": list_ports_mod,
    }


class HardwareScanTest(unittest.TestCase):
    def test_no_pyserial_and_pnp_exception_returns_empty_warnings(self):
        with mock.patch.object(hardware.importlib.util, "find_spec", return_value=None), \
             mock.patch.object(hardware.sys, "platform", "win32"), \
             mock.patch.object(hardware, "_list_winreg_ports", side_effect=RuntimeError("registry denied")), \
             mock.patch.object(hardware, "_pnp_rows", side_effect=RuntimeError("pnp unavailable")):
            result = hardware.scan_hardware()
        self.assertEqual(result["candidates"], [])
        self.assertTrue(result["warnings"])
        self.assertFalse(result["port_opened"])
        self.assertFalse(result["identification_performed"])

    def test_non_windows_no_pyserial_does_not_touch_registry_or_pnp(self):
        with mock.patch.object(hardware.importlib.util, "find_spec", return_value=None), \
             mock.patch.object(hardware.sys, "platform", "linux"), \
             mock.patch.object(hardware, "_list_winreg_ports") as registry, \
             mock.patch.object(hardware, "_pnp_rows") as pnp:
            result = hardware.scan_hardware()
        registry.assert_not_called()
        pnp.assert_not_called()
        self.assertEqual(result["candidates"], [])

    def test_pyserial_vid_pid_is_only_a_candidate_not_identification(self):
        port = SimpleNamespace(
            device="COM9", description="USB Serial", vid=0x303A, pid=0x1001,
            serial_number="unique-secret",
        )
        with mock.patch.dict(sys.modules, _fake_serial_modules([port])), \
             mock.patch.object(hardware.importlib.util, "find_spec", return_value=object()), \
             mock.patch.object(hardware, "_pnp_rows", return_value=[]):
            result = hardware.scan_hardware()
        self.assertEqual(len(result["candidates"]), 1)
        candidate = result["candidates"][0]
        self.assertEqual(candidate["port"], "COM9")
        self.assertEqual(candidate["vid"], "303A")
        self.assertEqual(candidate["pid"], "1001")
        self.assertEqual(candidate["confidence"], "vid_pid")
        self.assertEqual(candidate["probe"], "esp_usb")
        self.assertNotIn("serial_number", candidate)
        self.assertFalse(result["identification_performed"])

    def test_plain_serial_confidence_is_guess_and_does_not_auto_select(self):
        port = SimpleNamespace(device="COM4", description="USB-SERIAL CH340", vid=None, pid=None)
        with mock.patch.dict(sys.modules, _fake_serial_modules([port])), \
             mock.patch.object(hardware.importlib.util, "find_spec", return_value=object()), \
             mock.patch.object(hardware, "_pnp_rows", return_value=[]):
            result = hardware.scan_hardware()
        candidate = result["candidates"][0]
        self.assertEqual(candidate["confidence"], "guess")
        self.assertIsNone(candidate["vid"])
        self.assertIsNone(candidate["pid"])
        self.assertIsNone(candidate["probe"])

    def test_pnp_uses_fixed_argv_timeout_and_parses_json(self):
        completed = hardware.common.subprocess.CompletedProcess(
            ["powershell"], 0,
            '{"FriendlyName":"ST-Link","InstanceId":"USB\\\\VID_0483&PID_374B\\\\x","Status":"OK"}',
            "",
        )
        with mock.patch.object(hardware.common, "run_argv", return_value=completed) as run:
            rows = hardware._pnp_rows()
        self.assertEqual(rows[0]["probe"], "stlink")
        self.assertEqual(rows[0]["vid"], "0483")
        args, kwargs = run.call_args.args, run.call_args.kwargs
        self.assertEqual(args[0][:4], ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command"])
        self.assertEqual(kwargs["timeout"], 10)
        self.assertNotIn("COM", " ".join(args[0]))
    def test_st_vcp_0483_5740_is_not_mislabeled_stlink(self):
        completed = hardware.common.subprocess.CompletedProcess(
            ["powershell"], 0,
            json.dumps({
                "FriendlyName": "USB Serial Device (COM7)",
                "InstanceId": "USB\\VID_0483&PID_5740\\VCP",
                "Status": "OK",
            }),
            "",
        )
        with mock.patch.object(hardware.common, "run_argv", return_value=completed):
            rows = hardware._pnp_rows()
        self.assertEqual(len(rows), 1)
        self.assertIsNone(rows[0]["probe"])
        self.assertEqual(rows[0]["kind"], "serial")
        self.assertEqual(rows[0]["port"], "COM7")
        self.assertEqual(rows[0]["vid"], "0483")
        self.assertEqual(rows[0]["pid"], "5740")


if __name__ == "__main__":
    unittest.main(verbosity=2)
