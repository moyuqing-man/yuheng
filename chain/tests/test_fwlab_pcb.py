# -*- coding: utf-8 -*-
"""P2：网表/pinmap/board_pins 检查与 ESP 板级范围隔离测试。"""
from __future__ import annotations

import copy
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import common, pcb_check, profiles  # noqa: E402
from chain.tests.test_fwlab_common import target_doc  # noqa: E402

FIXTURES = ROOT / "chain/tests/fixtures/fwlab"


class PcbCheckTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.work = self.root / "work/atlas4"
        self.fw = self.work / "firmware"
        self.fw.mkdir(parents=True)
        (self.work / "pcb").mkdir()
        self.netlist_path = self.work / "pcb/netlist.json"
        self.pinmap_path = self.fw / "pinmap.json"
        self.header_path = self.fw / "include/board_pins.h"
        self.header_path.parent.mkdir()
        self.netlist = common.read_json(FIXTURES / "netlist_min.json")
        self.pinmap = common.read_json(FIXTURES / "pinmap_min.json")
        self.header = (FIXTURES / "board_pins_min.h").read_text(encoding="utf-8")
        self.write_all()

        self.target = target_doc()
        self.target.update({
            "id": "atl-fc405",
            "pcb": {
                "netlist": "work/atlas4/pcb/netlist.json",
                "pinmap": "pinmap.json",
                "board_pins_header": "include/board_pins.h",
                "board_scope": "atl_fc4_netlist_level",
                "mcu_ref": "U1",
                "required_refs": ["U1", "J7", "J8"],
                "required_nets": ["VDD33", "GND", "NRST", "BOOT0", "SWDIO", "SWCLK", "VTX_TX", "VTX_RX"],
                "connectors": {
                    "J8": {"2": "SWDIO", "3": "SWCLK", "4": "NRST", "5": "GND"},
                    "J7": {"3": "VTX_TX", "4": "VTX_RX"},
                },
            },
            "flash": {
                "backend": "openocd", "requires_package_pin_check": True,
                "package_pin_verified": False,
            },
        })
        self.targets = self.root / "targets"
        self.targets.mkdir()
        (self.targets / "atl-fc405.json").write_text(json.dumps(self.target), encoding="utf-8")
        self.old_env = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)

    def tearDown(self):
        if self.old_env is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_env
        self.td.cleanup()

    def write_all(self):
        common.write_json_atomic(self.netlist_path, self.netlist)
        common.write_json_atomic(self.pinmap_path, self.pinmap)
        self.header_path.write_text(self.header, encoding="utf-8")

    def check(self):
        target = profiles.get_target("atl-fc405", project_root=self.root)
        net_path = profiles.resolve_netlist_path(target, self.root)
        return pcb_check.check_pcb(target, self.root, self.fw, net_path)

    def test_minimal_board_pass_but_package_pin_remains_unverified(self):
        result = self.check()
        self.assertTrue(result["pass"], result["checks"])
        self.assertEqual(result["status"], "pass")
        self.assertFalse(result["package_pin_verified"])
        u1_swdio = result["swd"]["nets"]["SWDIO"]
        self.assertEqual((u1_swdio["x"], u1_swdio["y"]), (10.0, 14.0))
        self.assertEqual(len(result["board"]["pads"]), 17)
        self.assertIn("J8", result["connectors"])

    def test_missing_swdio_and_j8_ground_fail(self):
        self.netlist["pads"] = [
            pad for pad in self.netlist["pads"]
            if not (pad["ref"] == "U1" and pad["net"] == "SWDIO")
        ]
        common.write_json_atomic(self.netlist_path, self.netlist)
        result = self.check()
        self.assertFalse(result["pass"])
        self.assertIn("FW_SWD_MISSING", result["blocking_codes"])
        self.assertFalse(result["swd"]["pass"])

        self.netlist = common.read_json(FIXTURES / "netlist_min.json")
        for pad in self.netlist["pads"]:
            if pad["ref"] == "J8" and pad["pin"] == "5":
                pad["net"] = None
        common.write_json_atomic(self.netlist_path, self.netlist)
        result = self.check()
        self.assertFalse(result["pass"])
        self.assertIn("FW_SWD_MISSING", result["blocking_codes"])
        self.assertFalse(result["connectors"]["J8"]["pins"]["5"]["pass"])

    def test_pinmap_and_header_drift_are_detected(self):
        self.pinmap["signals"][4]["mcu_pin"] = "99"  # SWDIO
        common.write_json_atomic(self.pinmap_path, self.pinmap)
        result = self.check()
        self.assertFalse(result["pass"])
        self.assertIn("FW_PINMAP_NET_MISMATCH", result["blocking_codes"])

        self.pinmap = common.read_json(FIXTURES / "pinmap_min.json")
        common.write_json_atomic(self.pinmap_path, self.pinmap)
        self.header = self.header.replace(
            '#define FC_PIN_VTX_TX_NET "VTX_TX"',
            '#define FC_PIN_VTX_TX_NET "VTX_RX"',
        )
        self.header_path.write_text(self.header, encoding="utf-8")
        result = self.check()
        self.assertFalse(result["pass"])
        self.assertIn("FW_BOARD_PINS_MISMATCH", result["blocking_codes"])

        self.header = self.header.replace(
            '#define FC_MCU_NAME "STM32F405RGT6"',
            '#define FC_MCU_NAME "STM32F407VGT6"',
        )
        self.header_path.write_text(self.header, encoding="utf-8")
        result = self.check()
        self.assertIn("FW_BOARD_PINS_MISMATCH", result["blocking_codes"])

    def test_missing_netlist_is_blocking_not_an_inferred_pass(self):
        self.netlist_path.unlink()
        result = self.check()
        self.assertFalse(result["pass"])
        self.assertIn("FW_NETLIST_MISSING", result["blocking_codes"])
        self.assertFalse(result["package_pin_verified"])

    def test_esp32_no_netlist_is_na_but_stm32_netlist_is_rejected(self):
        esp = copy.deepcopy(target_doc("esp32s3-bringup"))
        esp.update({
            "role": "bringup",
            "mcu": {
                "part": "ESP32-S3", "vendor": "espressif",
                "flash_base": "0x0", "flash_bytes": 8388608, "sram_bytes": 524288,
            },
            "pcb": {
                "netlist": None, "required_nets": [],
                "board_scope": "esp32s3_bringup_only",
                "required_refs": [], "connectors": {},
            },
        })
        profiles.validate_target(esp)
        result = pcb_check.check_pcb(esp, self.root, self.fw, None)
        self.assertEqual(result["status"], "not_applicable")
        self.assertTrue(result["pass"])
        self.assertIsNone(result["board"])
        self.assertEqual(result["checks"], [])

        # 显式 ATL 网表必须被 ESP 范围拒绝，不能仅因网络齐全而通过。
        result = pcb_check.check_pcb(
            esp, self.root, self.fw, self.netlist_path.relative_to(self.root).as_posix()
        )
        self.assertFalse(result["pass"])
        self.assertIn("FW_TARGET_MISMATCH", result["blocking_codes"])

    def test_nc_reason_required_for_nc_entries_and_required_refs(self):
        # 新增一个 J8.6 NC 焊盘，但不提供理由，也不列入 nc[]。
        self.netlist["pads"].append({
            "ref": "J8", "name": "NC", "pin": "6", "num": "6", "net": None,
            "x": 21.0, "y": 15.0,
        })
        common.write_json_atomic(self.netlist_path, self.netlist)
        result = self.check()
        self.assertFalse(result["pass"])
        self.assertIn("FW_NC_REASON_MISSING", result["blocking_codes"])

        # 只有 pad.note 时允许作为理由。
        self.netlist["pads"][-1]["note"] = "reserved for future use"
        common.write_json_atomic(self.netlist_path, self.netlist)
        result = self.check()
        self.assertTrue(result["pass"], result["checks"])

        # nc[] 与 pad.note 同时存在时，不一致也必须报告。
        self.netlist.setdefault("nc", []).append({
            "ref": "J8", "pin": "6", "reason": "different reason",
        })
        common.write_json_atomic(self.netlist_path, self.netlist)
        result = self.check()
        self.assertFalse(result["pass"])
        self.assertIn("FW_NC_REASON_MISSING", result["blocking_codes"])

    def test_nc_without_reason_and_nc_on_connected_pad_fail(self):
        self.netlist["pads"][-1]["note"] = ""
        self.netlist.setdefault("nc", []).append({
            "ref": "J7", "pin": "1", "reason": "",
        })
        common.write_json_atomic(self.netlist_path, self.netlist)
        result = self.check()
        self.assertIn("FW_NC_REASON_MISSING", result["blocking_codes"])

        self.netlist = common.read_json(FIXTURES / "netlist_min.json")
        self.netlist.setdefault("nc", []).append({
            "ref": "J7", "pin": "3", "reason": "not actually NC",
        })
        common.write_json_atomic(self.netlist_path, self.netlist)
        result = self.check()
        self.assertFalse(result["pass"])
        self.assertIn("FW_NC_REASON_MISSING", result["blocking_codes"])

    def test_prepare_trigger_includes_required_nets_even_without_board_scope(self):
        from chain.fwlab import cli
        args = type("Args", (), {
            "target": "atl-fc405", "work": "work/atlas4", "firmware": None,
            "netlist": None, "project_root": str(self.root),
        })()
        target = copy.deepcopy(self.target)
        del target["pcb"]["board_scope"]
        with mock.patch.object(cli, "_resolve_context", return_value=(
            self.root, target, self.work, self.fw
        )), mock.patch.object(pcb_check, "check_pcb", wraps=pcb_check.check_pcb) as check:
            with self.assertRaises(common.FwlabError) as ctx:
                cli.command_prepare(args)
        check.assert_called_once()
        # 清单尚不存在，但 PCB 必须先执行；本例真实网表通过后才轮到清单缺失。
        self.assertEqual(ctx.exception.code, "FW_IMAGE_MANIFEST_MISSING")

        target["pcb"]["netlist"] = "work/atlas4/pcb/missing.json"
        with mock.patch.object(cli, "_resolve_context", return_value=(
            self.root, target, self.work, self.fw
        )):
            with self.assertRaises(common.FwlabError) as ctx:
                cli.command_prepare(args)
        self.assertEqual(ctx.exception.code, "FW_NETLIST_MISSING")

    def test_real_atl_netlist_optional_smoke_read_only(self):
        real_root = ROOT
        real_work = real_root / "work/atlas4"
        real_fw = real_work / "firmware"
        real_net = real_work / "pcb/netlist.json"
        if not (real_net.is_file() and real_fw.is_dir()):
            self.skipTest("真实 work/atlas4 样件不在当前发布树中")
        target = profiles.get_target("atl-fc405", project_root=real_root)
        result = pcb_check.check_pcb(target, real_root, real_fw, real_net)
        self.assertTrue(result["pass"], result["blocking_codes"])
        self.assertEqual(len(result["board"]["pads"]), 141)
        self.assertFalse(result["package_pin_verified"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
