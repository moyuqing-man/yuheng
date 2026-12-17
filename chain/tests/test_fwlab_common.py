# -*- coding: utf-8 -*-
"""P1 fwlab：通用路径/JSON/进程契约与 target profile 测试。"""
from __future__ import annotations

import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import cli, common, profiles  # noqa: E402


def target_doc(target_id: str = "test-fc405") -> dict:
    return {
        "schema": "yuheng/fw-target@1",
        "id": target_id,
        "label": "合成测试板",
        "role": "required",
        "mcu": {
            "vendor": "st",
            "part": "STM32F405RGT6",
            "arch": "arm-cortex-m4f",
            "flash_base": "0x08000000",
            "flash_bytes": 1048576,
            "sram_bytes": 131072,
        },
        "pcb": {
            "netlist": "pcb/netlist.json",
            "required_nets": ["GND", "NRST", "SWDIO", "SWCLK"],
        },
        "build": {
            "script": "build.ps1",
            "source_roots": ["src", "include"],
            "source_files": ["main.c", "build.ps1"],
            "excluded_source_files": ["old_main.c"],
            "outputs": [
                {
                    "role": "bringup",
                    "format": "elf",
                    "path": "build/app.elf",
                    "load_base": "0x08000000",
                    "flash_offset": "0x08000000",
                    "required": True,
                }
            ],
        },
        "images": {
            "manifest": "work/atlas4/firmware/fwlab/images/test-fc405.json",
            "required_role": "bringup",
        },
        "simulation": {
            "backend": "renode",
            "platform": "sim/test.resc",
            "platform_verified": True,
            "timeout_s": 30,
            "success_markers": ["FW_SELFTEST_PASS 6/6", "BOOT_LOG_OK"],
            "required_scope": ["cpu", "flash", "sram", "usart1"],
            "not_covered": ["imu", "esc_pwm"],
        },
        "flash": {"backend": "openocd", "interface": "stlink"},
        "serial": {"baud": 115200, "data_bits": 8, "parity": "N", "stop_bits": 1},
    }


class CommonTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)

    def tearDown(self):
        self.td.cleanup()

    def test_utc_and_local_iso_are_timezone_aware(self):
        utc = common.utc_now_iso()
        local = common.local_now_iso()
        self.assertTrue(utc.endswith("Z"))
        self.assertIn("T", utc)
        self.assertIsNotNone(common.parse_iso_datetime(utc).tzinfo)
        self.assertIsNotNone(common.parse_iso_datetime(local).tzinfo)

    def test_utf8_json_atomic_write_and_malformed_json(self):
        path = self.root / "报告.json"
        common.write_json_atomic(path, {"message": "固件通过", "n": 1})
        self.assertEqual(common.read_json(path)["message"], "固件通过")
        self.assertEqual(json.loads(path.read_text(encoding="utf-8"))["n"], 1)
        self.assertEqual(list(path.parent.glob("*.tmp")), [])
        bad = self.root / "bad.json"
        bad.write_text("{not json", encoding="utf-8")
        with self.assertRaises(common.FwlabError) as ctx:
            common.read_json(bad)
        self.assertEqual(ctx.exception.code, "FW_JSON_INVALID")
        self.assertEqual(ctx.exception.exit_code, 2)

    def test_sha256_bytes_and_file(self):
        path = self.root / "a.bin"
        path.write_bytes(b"abc\0def")
        self.assertEqual(common.sha256_bytes(b"abc\0def"), common.sha256_file(path))
        self.assertEqual(len(common.sha256_file(path)), 64)

    def test_resolve_inside_rejects_traversal_absolute_unc_and_nul(self):
        (self.root / "src").mkdir()
        bad_paths = [
            "../outside.bin",
            "a/../../outside.bin",
            "C:/outside.bin",
            r"C:\outside.bin",
            r"\\server\share\outside.bin",
            "//server/share/outside.bin",
            "src/bad\x00.c",
        ]
        for value in bad_paths:
            with self.subTest(value=value):
                with self.assertRaises(common.FwlabError) as ctx:
                    common.resolve_inside(self.root, value)
                self.assertEqual(ctx.exception.code, "FW_PATH_UNSAFE")
                self.assertEqual(ctx.exception.exit_code, 2)
        resolved = common.resolve_inside(self.root, "src/new/file.c")
        self.assertEqual(resolved, (self.root / "src/new/file.c").resolve())
        with self.assertRaises(common.FwlabError):
            common.resolve_inside(self.root)

    def test_existing_symlink_or_junction_cannot_escape(self):
        inside = self.root / "inside"
        inside.mkdir()
        with tempfile.TemporaryDirectory() as outside_dir:
            link = inside / "escape"
            try:
                os.symlink(outside_dir, str(link), target_is_directory=True)
            except (OSError, NotImplementedError):
                try:
                    import _winapi

                    _winapi.CreateJunction(outside_dir, str(link))
                except Exception:
                    self.skipTest("当前 Windows 环境不允许创建目录链接/junction")
            with self.assertRaises(common.FwlabError):
                common.resolve_inside(self.root, "inside/escape/secret.bin")

    def test_process_uses_argv_and_utf8_environment(self):
        completed = common.subprocess.CompletedProcess(["python", "--version"], 0, "ok", "")
        with mock.patch.object(common.subprocess, "run", return_value=completed) as run:
            common.run_argv(["python", "--version"], cwd=self.root, timeout=3)
        kwargs = run.call_args.kwargs
        self.assertEqual(run.call_args.args[0], ["python", "--version"])
        self.assertFalse(kwargs["shell"])
        self.assertEqual(kwargs["encoding"], "utf-8")
        self.assertEqual(kwargs["env"]["PYTHONUTF8"], "1")
        self.assertEqual(kwargs["env"]["PYTHONIOENCODING"], "utf-8")

    def test_error_exit_code_mapping(self):
        expectations = {
            "FW_PATH_UNSAFE": 2,
            "FW_TARGET_INVALID": 2,
            "FW_TOOL_MISSING": 3,
            "FW_IMAGE_MISSING": 3,
            "FW_IMAGE_HASH_MISMATCH": 4,
            "FW_CHIP_MISMATCH": 4,
            "FW_SOURCE_DIRTY": 4,
            "FW_EXEC_FAILED": 5,
            "FW_SIM_MARKER_MISSING": 5,
            "FW_TIMEOUT": 5,
            "FW_CANCELLED": 6,
            "FW_LOCKED": 6,
            "FW_REPORT_WRITE": 7,
            "FW_COPY_FAILED": 7,
        }
        for code, exit_code in expectations.items():
            self.assertEqual(common.FwlabError(code, "x").exit_code, exit_code, code)


class ProfileTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets = self.root / "targets"
        self.targets.mkdir()
        self.target_path = self.targets / "test-fc405.json"
        self.target_path.write_text(json.dumps(target_doc()), encoding="utf-8")
        self.old_env = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)

    def tearDown(self):
        if self.old_env is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_env
        self.td.cleanup()

    def test_get_and_list_target_from_test_directory(self):
        target = profiles.get_target("test-fc405", project_root=self.root)
        self.assertEqual(target["mcu"]["part"], "STM32F405RGT6")
        listed = profiles.list_targets(project_root=self.root)
        self.assertIn("test-fc405", [item["id"] for item in listed])
        with self.assertRaises(common.FwlabError) as ctx:
            profiles.get_target("../escape", project_root=self.root)
        self.assertEqual(ctx.exception.code, "FW_TARGET_INVALID")
        with self.assertRaises(common.FwlabError) as ctx:
            profiles.get_target("missing-board", project_root=self.root)
        self.assertEqual(ctx.exception.code, "FW_TARGET_NOT_FOUND")

    def test_invalid_target_fields_and_unsafe_path_include_field(self):
        bad = target_doc()
        bad["role"] = "production"
        bad["build"]["outputs"][0]["path"] = "../outside.elf"
        bad["mcu"]["flash_bytes"] = 0
        self.target_path.write_text(json.dumps(bad), encoding="utf-8")
        with self.assertRaises(common.FwlabError) as ctx:
            profiles.get_target("test-fc405", project_root=self.root)
        self.assertEqual(ctx.exception.code, "FW_TARGET_INVALID")
        fields = ctx.exception.details.get("fields") or {}
        self.assertIn("role", fields)
        self.assertIn("build.outputs[0].path", fields)
        self.assertIn("mcu.flash_bytes", fields)

    def test_optional_typed_fields_and_required_netlist_platform(self):
        doc = target_doc()
        doc["mcu"]["vendor"] = 7
        doc["flash"]["interface"] = False
        doc["flash"]["target_config"] = []
        doc["serial"]["baud"] = "115200"
        del doc["pcb"]["netlist"]
        del doc["simulation"]["platform"]
        self.target_path.write_text(json.dumps(doc), encoding="utf-8")
        with self.assertRaises(common.FwlabError) as ctx:
            profiles.get_target("test-fc405", project_root=self.root)
        fields = ctx.exception.details["fields"]
        for field in (
            "mcu.vendor", "flash.interface", "flash.target_config", "serial.baud",
            "pcb.netlist", "simulation.platform",
        ):
            self.assertIn(field, fields)

        doc = target_doc()
        doc["simulation"]["backend"] = "none"
        del doc["simulation"]["platform"]
        self.target_path.write_text(json.dumps(doc), encoding="utf-8")
        self.assertEqual(
            profiles.get_target("test-fc405", project_root=self.root)["simulation"]["backend"],
            "none",
        )

    def test_mcu_arch_is_optional(self):
        doc = target_doc()
        del doc["mcu"]["arch"]
        self.target_path.write_text(json.dumps(doc), encoding="utf-8")
        loaded = profiles.get_target("test-fc405", project_root=self.root)
        self.assertNotIn("arch", loaded["mcu"])

    def test_malformed_target_json_is_contract_error(self):
        self.target_path.write_text("[]", encoding="utf-8")
        with self.assertRaises(common.FwlabError) as ctx:
            profiles.get_target("test-fc405", project_root=self.root)
        self.assertEqual(ctx.exception.code, "FW_TARGET_INVALID")

    def test_work_and_firmware_paths_must_stay_inside_project(self):
        outside = self.root.parent / "outside-fwlab"
        with self.assertRaises(common.FwlabError):
            profiles.resolve_work_root(self.root, "../outside")
        with self.assertRaises(common.FwlabError):
            profiles.resolve_firmware_root(self.root, str(outside))
        with self.assertRaises(common.FwlabError):
            profiles.resolve_firmware_root(
                self.root, str(self.root / "missing/../../outside-fwlab")
            )
        with self.assertRaises(common.FwlabError) as ctx:
            profiles.resolve_work_root(self.root, None)
        self.assertEqual(ctx.exception.code, "FW_INPUT_MISSING")
        work = self.root / "work/atlas4"
        fw = work / "firmware"
        fw.mkdir(parents=True)
        self.assertEqual(profiles.resolve_work_root(self.root, "work/atlas4"), work.resolve())
        self.assertEqual(profiles.resolve_firmware_root(self.root, "work/atlas4/firmware"), fw.resolve())
        self.assertEqual(profiles.resolve_work_root(self.root, None), work.resolve())
        self.assertEqual(profiles.resolve_firmware_root(self.root, None, work), fw.resolve())

    def test_cli_doctor_and_targets_emit_last_json_envelope(self):
        # 本测试只验证临时 target 目录；屏蔽随仓库发布的 P2 正式档案。
        with mock.patch.object(profiles, "target_directories", return_value=[self.targets]):
            code, payload = self._run_cli(["targets", "--json", "--project-root", str(self.root)])
        self.assertEqual(code, 0)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["data"]["targets"][0]["id"], "test-fc405")
        code, payload = self._run_cli(["doctor", "--json", "--project-root", str(self.root)])
        self.assertEqual(code, 0)
        self.assertIn("qemu-system-xtensa", payload["data"]["tools"])
        self.assertFalse(payload["data"]["target_support_verified"])

    def _run_cli(self, argv):
        stdout = io.StringIO()
        with redirect_stdout(stdout):
            code = cli.main(argv)
        text = stdout.getvalue().strip()
        return code, json.loads(text[text.rfind('{"ok"'):])


if __name__ == "__main__":
    unittest.main(verbosity=2)
