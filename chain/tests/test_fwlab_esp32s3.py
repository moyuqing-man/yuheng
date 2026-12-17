# -*- coding: utf-8 -*-
"""P4：ESP32-S3 固定构建、QEMU 与 esptool 的无硬件 fake 后端测试。"""

from __future__ import annotations

import io
import json
import os
import sys
import tempfile
import threading
import time
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import cli, common, images, profiles, source_hash, tasks  # noqa: E402
from chain.fwlab.runners import base, esptool_real, esp32_tools, qemu_esp32s3  # noqa: E402


def esp_target(target_id="esp32s3-bringup"):
    return {
        "schema": "yuheng/fw-target@1",
        "id": target_id,
        "label": "ESP32-S3 fake",
        "role": "bringup",
        "mcu": {
            "vendor": "espressif", "part": "ESP32-S3", "arch": "xtensa-lx7",
            "flash_base": "0x0", "flash_bytes": 8 * 1024 * 1024, "sram_bytes": 512 * 1024,
        },
        "pcb": {
            "netlist": None, "required_nets": [], "board_scope": "esp32s3_bringup_only",
            "required_refs": [], "connectors": {},
        },
        "build": {
            "script": "work/atlas4/firmware/build_esp32s3.ps1",
            "source_roots": ["src"],
            "source_files": ["platformio.ini", "build_esp32s3.ps1"],
            "excluded_source_files": [],
            "outputs": [
                {"role": role, "format": "bin",
                 "path": f"fwlab/images/esp32s3-bringup/{esp32_tools.IMAGE_NAMES[role]}",
                 "load_base": f"0x{offset:x}", "flash_offset": f"0x{offset:x}",
                 "required": True}
                for role, offset in esp32_tools.IMAGE_OFFSETS.items()
            ],
        },
        "images": {
            "manifest": "work/atlas4/firmware/fwlab/images/esp32s3-bringup.json",
            "required_role": "app",
        },
        "simulation": {
            "backend": "qemu", "platform": None, "machine": "esp32s3", "timeout_s": 3,
            "success_markers": ["SELFTEST 6/6 PASS", "BOOT_LOG_OK"],
            "required_scope": ["cpu", "flash", "sram", "uart0"],
            "not_covered": ["usb", "wifi"],
        },
        "flash": {
            "backend": "esptool", "interface": "uart_or_usb",
            "requires_package_pin_check": False,
            "boot_success_markers": ["SELFTEST 6/6 PASS", "BOOT_LOG_OK"],
        },
        "serial": {"baud": 115200, "data_bits": 8, "parity": "N", "stop_bits": 1},
    }


class Esp32Fixture(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets = self.root / "targets"
        self.targets.mkdir()
        self.target = esp_target()
        (self.targets / "esp32s3-bringup.json").write_text(
            json.dumps(self.target), encoding="utf-8"
        )
        self.old_targets = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)
        self.fw = self.root / "work/atlas4/firmware"
        (self.fw / "src").mkdir(parents=True)
        (self.fw / "src/main.cpp").write_text("int main(){return 0;}\n", encoding="utf-8")
        (self.fw / "platformio.ini").write_text("[env:esp32s3]\n", encoding="utf-8")
        (self.fw / "build_esp32s3.ps1").write_text("# fixed fake build\n", encoding="utf-8")
        self.fwlab_root = self.fw / "fwlab"
        self.task_id = "fw-esp32-test"
        self.directory = self.fwlab_root / "tasks" / self.task_id
        fake_tool = self.root / "fake-esptool.py"
        fake_tool.write_text(FAKE_ESPTOOL_PY, encoding="utf-8")
        self.ref = esp32_tools.ToolRef(fake_tool, "configured", "4.5.1", True)
        self.qemu_ref = esp32_tools.ToolRef(self.root / "fake-qemu", "configured", "QEMU 9.0.0", False)

    def tearDown(self):
        if self.old_targets is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_targets
        try:
            self.td.cleanup()
        except (PermissionError, NotADirectoryError, OSError):
            # Windows 上杀进程后句柄可能延迟关闭；测试断言已完成，残留
            # 临时目录由系统清理，不能让回收竞争伪装成功能失败。
            pass

    def make_images(self, *, write_build_info=True, flash_size="8MB"):
        image_dir = self.fw / "fwlab/images/esp32s3-bringup"
        image_dir.mkdir(parents=True, exist_ok=True)
        for role, name in esp32_tools.IMAGE_NAMES.items():
            (image_dir / name).write_bytes(f"{role}-binary".encode() * 8)
        build_dir = self.fw / ".pio/build/esp32s3"
        build_dir.mkdir(parents=True, exist_ok=True)
        flasher = {
            "flash_settings": {"flash_mode": "dio", "flash_freq": "80m", "flash_size": flash_size},
            "flash_files": {
                "0x0": "bootloader.bin", "0x8000": "partitions.bin", "0x10000": "firmware.bin",
            },
        }
        (build_dir / "flasher_args.json").write_text(json.dumps(flasher), encoding="utf-8")
        manifest = images.build_manifest(self.target, self.fw, {"tool": "fake", "version": "1"})
        if write_build_info:
            common.write_json_atomic(
                esp32_tools.build_info_path(self.fw, self.target["id"]),
                {
                    "schema": "yuheng/fwlab-build-info@1",
                    "target_id": self.target["id"],
                    "source_set_sha256": manifest["source_set_sha256"],
                    "build_finished_at": common.utc_now_iso(),
                    "flasher_args_path": ".pio/build/esp32s3/flasher_args.json",
                    "flash": flasher["flash_settings"],
                    "outputs": [
                        {"path": row["path"], "sha256": row["sha256"],
                         "size_bytes": row["size_bytes"]}
                        for row in manifest["images"]
                    ],
                },
            )
        return manifest

    def manifest_info(self, manifest):
        manifest_path = images.resolve_manifest_path(
            self.target, self.root, self.root / "work/atlas4", self.fw, for_write=True
        )
        return {
            "manifest_doc": manifest,
            "manifest_sha256": common.sha256_file(manifest_path),
            "image_set_sha256": images.image_set_sha256(manifest),
        }

    def watcher(self, timeout=10):
        watcher = base.RunWatcher(self.directory, timeout_s=timeout)
        watcher.start()
        self.addCleanup(watcher.stop)
        return watcher

    def allocate_task(self, mode="simulate"):
        if (self.directory / "task.json").is_file():
            return
        tasks.allocate_task(
            self.fwlab_root, self.target["id"], mode, task_id=self.task_id,
            params={}, timeout_s=20,
        )

    def run_qemu(self, manifest, starter, timeout=3):
        self.allocate_task("simulate")
        tasks.mark_running(self.directory, stage="prepare", note="fake test")
        return qemu_esp32s3.execute_qemu(
            task_dir=self.directory, target=self.target,
            manifest_info=self.manifest_info(manifest), firmware_root=self.fw,
            watcher=self.watcher(timeout), timeout_s=timeout,
            qemu_ref=self.qemu_ref, esptool_ref=self.ref, process_starter=starter,
        )


class FlasherLayoutTest(Esp32Fixture):
    def test_real_offsets_and_flash_settings_are_validated(self):
        manifest = self.make_images()
        settings, evidence = esp32_tools.load_flasher_layout(self.fw, self.target, manifest)
        self.assertEqual(settings, {"flash_mode": "dio", "flash_freq": "80m", "flash_size": "8MB"})
        self.assertEqual(set(evidence["flasher_offsets"]), {"bootloader", "partitions", "app"})
        rows = esp32_tools.manifest_image_files(self.fw, manifest)
        self.assertEqual([row["offset"] for row in rows], [0, 0x8000, 0x10000])

    def test_wrong_flasher_offset_or_size_is_rejected(self):
        manifest = self.make_images()
        flasher_path = self.fw / ".pio/build/esp32s3/flasher_args.json"
        raw = json.loads(flasher_path.read_text(encoding="utf-8"))
        raw["flash_files"].pop("0x8000")
        flasher_path.write_text(json.dumps(raw), encoding="utf-8")
        with self.assertRaises(common.FwlabError) as ctx:
            esp32_tools.load_flasher_layout(self.fw, self.target, manifest)
        self.assertEqual(ctx.exception.code, "FW_IMAGE_INVALID")

        raw["flash_files"]["0x8000"] = "partitions.bin"
        raw["flash_settings"]["flash_size"] = "4MB"
        flasher_path.write_text(json.dumps(raw), encoding="utf-8")
        with self.assertRaises(common.FwlabError) as ctx:
            esp32_tools.load_flasher_layout(self.fw, self.target, manifest)
        self.assertEqual(ctx.exception.code, "FW_FLASH_SIZE_MISMATCH")

    def test_missing_qemu_returns_blocked_tool_error(self):
        manifest = self.make_images()
        self.allocate_task("simulate")
        tasks.mark_running(self.directory, stage="prepare", note="fake test")
        with mock.patch.object(esp32_tools, "find_qemu", side_effect=common.FwlabError(
            "FW_TOOL_MISSING", "no qemu"
        )):
            doc = qemu_esp32s3.execute_qemu(
                task_dir=self.directory, target=self.target,
                manifest_info=self.manifest_info(manifest), firmware_root=self.fw,
                watcher=self.watcher(), timeout_s=3,
            )
        self.assertEqual(doc["verdict"], "blocked")
        self.assertFalse(doc["executed"])
        self.assertEqual(doc["error"]["code"], "FW_TOOL_MISSING")
        self.assertFalse(doc["scope"]["physical_flash"])

    def test_missing_build_info_does_not_use_old_manifest_as_new_build(self):
        manifest = self.make_images(write_build_info=False)
        with self.assertRaises(common.FwlabError) as ctx:
            esp32_tools.load_flasher_layout(self.fw, self.target, manifest)
        self.assertEqual(ctx.exception.code, "FW_BUILD_INFO_INVALID")


class FakeQemuProcess:
    def __init__(self, argv, *, uart_text="", exit_code=0, delay=0.0, **_kwargs):
        self.argv = argv
        self.pid = 424242
        self.returncode = None
        self.exit_code = exit_code
        self.started = time.monotonic()
        self.uart = Path(next(
            item[len("path="):] for item in argv if item.startswith("-chardev")
        ).split(",")[0].replace("file,id=fwlab_uart,path=", "")) if False else None
        # -chardev file,id=...,path=<path>
        chardev = argv[argv.index("-chardev") + 1]
        path_part = next(part for part in chardev.split(",") if part.startswith("path="))
        self.uart_path = Path(path_part[5:])
        if uart_text:
            self.uart_path.write_text(uart_text, encoding="utf-8")
        self.delay = delay
        self._killed = False

    def poll(self):
        if self._killed:
            return self.returncode
        if time.monotonic() - self.started >= self.delay:
            self.returncode = self.exit_code
            return self.returncode
        return None

    def wait(self, timeout=None):
        if self.returncode is None:
            self.returncode = self.exit_code
        return self.returncode

    def kill(self):
        self._killed = True
        self.returncode = -9


class QemuRunnerTest(Esp32Fixture):
    def test_fake_qemu_two_markers_pass_with_complete_checks_logs_and_version(self):
        manifest = self.make_images()
        starter = lambda argv, **kwargs: FakeQemuProcess(
            argv, uart_text="boot\nSELFTEST 6/6 PASS\nBOOT_LOG_OK\n", **kwargs
        )
        with mock.patch.object(base, "kill_process_tree", return_value={"ok": True}) as kill, \
             mock.patch.object(qemu_esp32s3, "POLL_INTERVAL", 0.001):
            doc = self.run_qemu(manifest, starter)
        self.assertEqual(doc["verdict"], "pass", doc.get("error"))
        self.assertTrue(doc["executed"])
        self.assertEqual(doc["evidence_level"], "instruction_simulation")
        self.assertEqual(doc["markers"]["missing"], [])
        self.assertTrue(any(c["id"] == "FW-SIM-01" and c["pass"] for c in doc["checks"]))
        uart = next(log for log in doc["logs"] if log["name"] == "uart")
        self.assertGreater(uart["size_bytes"], 0)
        self.assertEqual(doc["tool"]["version"], "QEMU 9.0.0")
        self.assertTrue(doc["tool"]["command_argv"])
        self.assertTrue(any("esp32s3" in item for item in doc["tool"]["command_argv"]))
        self.assertFalse(doc["scope"]["physical_flash"])
        self.assertFalse(doc["scope"]["physical_power_on"])
        self.assertFalse(doc["g7_eligible"])  # 正式 machine_verified=false
        self.assertFalse(doc["target_support_verified"])
        kill.assert_called_once()
        violations = __import__("chain.fwlab.report", fromlist=["validate_report_shape"]).validate_report_shape(
            doc, report_dir=self.directory, target_doc=self.target
        )
        self.assertEqual(violations, [])

    def test_missing_markers_fails_and_preserves_uart(self):
        manifest = self.make_images()
        starter = lambda argv, **kwargs: FakeQemuProcess(
            argv, uart_text="SELFTEST 6/6 PASS\n", **kwargs
        )
        with mock.patch.object(base, "kill_process_tree", return_value={"ok": True}), \
             mock.patch.object(qemu_esp32s3, "POLL_INTERVAL", 0.001):
            doc = self.run_qemu(manifest, starter)
        self.assertNotEqual(doc["verdict"], "pass")
        self.assertIn("BOOT_LOG_OK", doc["markers"]["missing"])
        self.assertFalse(any(c["id"] == "FW-SIM-01" and c["pass"] for c in doc["checks"]))
        self.assertTrue(any(log["name"] == "uart" and log["size_bytes"] > 0 for log in doc["logs"]))

    def test_empty_uart_fails_even_if_process_exits_zero(self):
        manifest = self.make_images()
        starter = lambda argv, **kwargs: FakeQemuProcess(argv, uart_text="", exit_code=0)
        doc = self.run_qemu(manifest, starter)
        self.assertEqual(doc["verdict"], "fail")
        self.assertEqual(doc["error"]["code"], "FW_SIM_EARLY_EXIT")
        self.assertFalse(any(log["name"] == "uart" and log["size_bytes"] > 0 for log in doc["logs"]))

    def test_early_exit_and_timeout_do_not_pass(self):
        manifest = self.make_images()
        early = lambda argv, **kwargs: FakeQemuProcess(
            argv, uart_text="partial\n", exit_code=3, delay=0.0
        )
        with mock.patch.object(qemu_esp32s3, "POLL_INTERVAL", 0.001):
            doc = self.run_qemu(manifest, early)
        self.assertEqual(doc["verdict"], "fail")
        self.assertEqual(doc["error"]["code"], "FW_SIM_EARLY_EXIT")

        hanging = lambda argv, **kwargs: FakeQemuProcess(argv, uart_text="waiting\n", delay=60)
        with mock.patch.object(base, "kill_process_tree", return_value={"ok": True}), \
             mock.patch.object(qemu_esp32s3, "POLL_INTERVAL", 0.001):
            doc = self.run_qemu(manifest, hanging, timeout=1)
        self.assertEqual(doc["verdict"], "fail")
        self.assertEqual(doc["error"]["code"], "FW_TIMEOUT")


FAKE_ESPTOOL_PY = r'''
import json, sys
args = sys.argv[1:]
if "version" in args:
    print("esptool.py v4.5.1")
    raise SystemExit(0)
if "merge_bin" in args:
    out = args[args.index("-o") + 1]
    with open(out, "wb") as f:
        f.write(b"\xff" * 4096)
    raise SystemExit(0)
if "chip_id" in args:
    if "WRONG_CHIP" in args:
        print("Chip is ESP32-C3")
    else:
        print("Chip is ESP32-S3")
        print("MAC: aa:bb:cc:dd:ee:ff")
        print("Chip ID: 0x123456")
    raise SystemExit(0)
if "flash_id" in args:
    print("Manufacturer: ef")
    print("Device: 4016")
    print("Detected flash size: 8MB")
    raise SystemExit(0)
raise SystemExit(0)
'''


class IdentifyTest(Esp32Fixture):
    def test_identify_requires_explicit_port_and_parses_mac(self):
        with self.assertRaises(common.FwlabError) as ctx:
            esptool_real.identify(target=self.target, project_root=self.root, port=None)
        self.assertEqual(ctx.exception.code, "FW_PORT_NOT_FOUND")

        completed = common.subprocess.CompletedProcess(
            [], 0, "Chip is ESP32-S3\nMAC: aa:bb:cc:dd:ee:ff\nChip ID: 0x123456\n", ""
        )
        with mock.patch.object(common, "run_argv", return_value=completed) as run:
            result = esptool_real.identify(
                target=self.target, project_root=self.root, port="COM31",
                esptool_ref=self.ref,
            )
        self.assertEqual(result["mac"], "aa:bb:cc:dd:ee:ff")
        self.assertEqual(result["port"], "COM31")
        self.assertFalse(result["write_performed"])
        for call in run.call_args_list:
            self.assertIn("COM31", call.args[0])
            self.assertNotIn("write_flash", call.args[0])

    def test_busy_port_has_distinct_error_code(self):
        completed = common.subprocess.CompletedProcess(
            [], 1, "A fatal error occurred: Could not open COM31, the port is busy\n", ""
        )
        with mock.patch.object(common, "run_argv", return_value=completed):
            with self.assertRaises(common.FwlabError) as ctx:
                esptool_real.identify(
                    target=self.target, project_root=self.root, port="COM31",
                    esptool_ref=self.ref,
                )
        self.assertEqual(ctx.exception.code, "FW_SERIAL_BUSY")

    def test_chip_mismatch_is_rejected(self):
        outputs = [
            common.subprocess.CompletedProcess([], 0, "Chip is ESP32-C3\n", ""),
            common.subprocess.CompletedProcess([], 0, "Detected flash size: 8MB\n", ""),
        ]
        with mock.patch.object(common, "run_argv", side_effect=outputs):
            with self.assertRaises(common.FwlabError) as ctx:
                esptool_real.identify(
                    target=self.target, project_root=self.root, port="COM31",
                    esptool_ref=self.ref,
                )
        self.assertEqual(ctx.exception.code, "FW_CHIP_MISMATCH")


class FakeSerial:
    def __init__(self, text):
        self.text = text
        self.opened = True

    def open(self):
        return True


class FakeCapture:
    text = "SELFTEST 6/6 PASS\nBOOT_LOG_OK\n"
    fail_open = None

    def __init__(self, port, config, path):
        self.port = port
        self.path = path
        self.error_code = self.fail_open
        self.error_message = "fake open failure" if self.fail_open else None
        self.closed = False

    def open(self):
        if self.fail_open:
            return False
        self.path.write_text(self.text, encoding="utf-8")
        return True

    def drain(self, duration):
        if self.fail_open:
            return ""
        self.path.write_text(self.text, encoding="utf-8")
        return self.text

    def close(self):
        self.closed = True


class FlashRunnerTest(Esp32Fixture):
    def setUp(self):
        super().setUp()
        self.manifest = self.make_images()
        self.allocate_task("flash")
        self.identifier_calls = []

    def identifier(self, port):
        self.identifier_calls.append(port)
        return {"chip": "ESP32-S3", "chip_id": "0x123456", "mac": "aa:bb:cc:dd:ee:ff",
                "flash_id": "ef4016"}

    def run_flash(self, *, fail_verify=False, capture=None, erase_all=False):
        calls = []

        def managed(ref, arguments, task_dir, watcher, **kwargs):
            argv = ref.command_prefix() + list(arguments)
            calls.append(list(argv))
            stage = next((x for x in ("write_flash", "verify_flash", "run") if x in argv), "other")
            code = 1 if fail_verify and stage == "verify_flash" else 0
            stdout = self.directory / "logs/runner.stdout.log"
            with open(stdout, "a", encoding="utf-8") as handle:
                handle.write(f"fake {stage} exit={code}\n")
            stderr = self.directory / "logs/runner.stderr.log"
            stderr.touch()
            return base.ProcessResult(
                argv=list(argv), pid=1, exit_code=code,
                stdout_path=stdout, stderr_path=stderr,
            ), f"fake {stage}"

        with mock.patch.object(esptool_real, "_run_esptool", side_effect=managed):
            doc = esptool_real.execute_flash(
                task_dir=self.directory, target=self.target,
                manifest_info=self.manifest_info(self.manifest), firmware_root=self.fw,
                port="COM31", probe=None, erase_all=erase_all,
                watcher=self.watcher(), esptool_ref=self.ref,
                identifier=self.identifier, capture_factory=capture or FakeCapture,
                reset_wait_s=0.01,
            )
        return doc, calls

    def test_write_verify_reset_and_boot_are_separately_recorded(self):
        doc, calls = self.run_flash()
        self.assertEqual(doc["verdict"], "pass", doc.get("error"))
        self.assertTrue(doc["real_flash"]["write_pass"])
        self.assertTrue(doc["real_flash"]["verify_pass"])
        self.assertTrue(doc["real_flash"]["reset_pass"])
        self.assertTrue(doc["hardware_boot"]["pass"])
        self.assertTrue(doc["scope"]["physical_flash"])
        self.assertTrue(doc["scope"]["physical_power_on"])
        self.assertEqual(doc["evidence_level"], "hardware_boot")
        stages = [next(x for x in ("write_flash", "verify_flash", "run") if x in argv) for argv in calls]
        self.assertEqual(stages, ["write_flash", "verify_flash", "run"])
        write = calls[0]
        self.assertNotIn("erase_flash", write)
        self.assertNotIn("--erase-all", write)
        for offset in ("0x0", "0x8000", "0x10000"):
            self.assertIn(offset, write)
        self.assertEqual([argv for argv in calls[1] if argv in ("0x0", "0x8000", "0x10000")],
                         ["0x0", "0x8000", "0x10000"])

    def test_verify_failure_cannot_be_real_flash_pass(self):
        doc, _calls = self.run_flash(fail_verify=True)
        self.assertEqual(doc["verdict"], "fail")
        self.assertTrue(doc["real_flash"]["write_pass"])
        self.assertFalse(doc["real_flash"]["verify_pass"])
        self.assertFalse(doc["scope"]["physical_flash"])
        self.assertNotEqual(doc["evidence_level"], "real_flash")
        self.assertEqual(doc["error"]["code"], "FW_VERIFY_FAILED")

    def test_boot_marker_missing_does_not_pass_hardware_boot(self):
        class NoMarkers(FakeCapture):
            text = "only ordinary boot line\n"

        doc, _calls = self.run_flash(capture=NoMarkers)
        self.assertEqual(doc["verdict"], "fail")
        self.assertEqual(doc["error"]["code"], "FW_BOOT_MARKER_MISSING")
        self.assertTrue(doc["real_flash"]["write_pass"])
        self.assertTrue(doc["real_flash"]["verify_pass"])
        self.assertTrue(doc["real_flash"]["reset_pass"])
        self.assertFalse(doc["hardware_boot"]["pass"])
        self.assertTrue(doc["hardware_boot"]["missing"])
        self.assertFalse(doc["scope"]["physical_power_on"])
        self.assertEqual(doc["evidence_level"], "real_flash")

    def test_uart_open_busy_fails_after_successful_write_verify_reset(self):
        class BusyCapture(FakeCapture):
            fail_open = "FW_SERIAL_BUSY"

        doc, _calls = self.run_flash(capture=BusyCapture)
        self.assertEqual(doc["verdict"], "fail")
        self.assertEqual(doc["error"]["code"], "FW_SERIAL_BUSY")
        self.assertTrue(doc["real_flash"]["write_pass"])
        self.assertTrue(doc["real_flash"]["verify_pass"])
        self.assertTrue(doc["real_flash"]["reset_pass"])
        self.assertFalse(doc["hardware_boot"]["pass"])
        self.assertFalse(doc["scope"]["physical_power_on"])

    def test_pyserial_missing_is_open_failure_not_overall_pass(self):
        class NoSerialCapture(FakeCapture):
            fail_open = "FW_SERIAL_OPEN_FAILED"

        doc, _calls = self.run_flash(capture=NoSerialCapture)
        self.assertEqual(doc["verdict"], "fail")
        self.assertEqual(doc["error"]["code"], "FW_SERIAL_OPEN_FAILED")
        self.assertTrue(doc["real_flash"]["verify_pass"])
        self.assertTrue(doc["real_flash"]["reset_pass"])
        self.assertFalse(doc["hardware_boot"]["pass"])

    def test_missing_port_fails_before_identifier_or_write(self):
        with self.assertRaises(common.FwlabError) as ctx:
            esptool_real.execute_flash(
                task_dir=self.directory, target=self.target,
                manifest_info=self.manifest_info(self.manifest), firmware_root=self.fw,
                port=None, probe=None, erase_all=False, watcher=self.watcher(),
                esptool_ref=self.ref, identifier=self.identifier,
            )
        self.assertEqual(ctx.exception.code, "FW_PORT_NOT_FOUND")
        self.assertEqual(self.identifier_calls, [])

    def test_erase_all_true_is_explicitly_unsupported_not_silently_ignored(self):
        doc, calls = self.run_flash(erase_all=True)
        self.assertEqual(doc["verdict"], "blocked")
        self.assertEqual(doc["error"]["code"], "FW_TOOL_UNSUPPORTED")
        self.assertFalse(doc["real_flash"]["write_pass"])
        self.assertEqual(calls, [])


class CliRunEsp32Test(Esp32Fixture):
    def test_simulate_without_qemu_is_blocked_and_exit_three(self):
        manifest = self.make_images()
        args = type("Args", (), {
            "target": self.target["id"], "mode": "simulate", "wait": True,
            "scenario": None, "work": "work/atlas4", "firmware": None,
            "netlist": None, "port": None, "probe": None, "timeout": 10,
            "erase_all": False, "physical_confirm": False, "approval_ticket": None,
            "project_root": str(self.root),
        })()
        with mock.patch.object(esp32_tools, "find_qemu", side_effect=common.FwlabError(
            "FW_TOOL_MISSING", "no qemu"
        )):
            result = cli.command_run(args)
        self.assertEqual(result["state"], "failed")
        self.assertEqual(result["verdict"], "blocked")
        self.assertEqual(result["exit_code"], 3)
        self.assertEqual(result["report"]["error"]["code"], "FW_TOOL_MISSING")
        self.assertFalse(result["report"]["scope"]["physical_flash"])

    def test_flash_with_approval_but_no_port_returns_port_not_found_before_tool(self):
        manifest = self.make_images()
        secret = b"k" * 48
        key = self.root / ".yuheng/fwlab-approval.key"
        key.parent.mkdir(parents=True, exist_ok=True)
        key.write_bytes(secret)
        ticket_id = "fwflash-esp-no-port"
        params = {
            "target": self.target["id"], "mode": "flash", "work": "work/atlas4",
            "firmware": None, "netlist": None, "port": None, "probe": None,
            "erase_all": False, "physical_confirm": True,
            "_fwlab_image_set": images.image_set_sha256(manifest),
        }
        ticket = {
            "schema": "yuheng/fwlab-flash-approval@1", "ticket_id": ticket_id,
            "approval_id": "ap", "digest": "d" * 64, "expires_at": time.time() + 300,
            "tool": "fwlab.run", "target_id": self.target["id"], "mode": "flash",
            "params": params, "consumed_at": None,
        }
        import hashlib
        import hmac
        ticket["signature"] = hmac.new(
            secret, cli._canonical_flash_ticket_bytes(ticket_id, ticket), hashlib.sha256
        ).hexdigest()
        ticket_path = self.fwlab_root / "approvals" / f"{ticket_id}.json"
        common.write_json_atomic(ticket_path, ticket)
        args = type("Args", (), {
            "target": self.target["id"], "mode": "flash", "wait": True,
            "scenario": None, "work": "work/atlas4", "firmware": None,
            "netlist": None, "port": None, "probe": None, "timeout": 10,
            "erase_all": False, "physical_confirm": True,
            "approval_ticket": ticket_id, "project_root": str(self.root),
        })()
        with mock.patch.object(esp32_tools, "find_esptool") as find_tool, \
             mock.patch.object(esptool_real, "identify") as identify:
            result = cli.command_run(args)
        self.assertEqual(result["report"]["error"]["code"], "FW_PORT_NOT_FOUND")
        self.assertEqual(result["exit_code"], 3)
        find_tool.assert_not_called()
        identify.assert_not_called()
        ticket = common.read_json(self.fwlab_root / "approvals/fwflash-esp-no-port.json")
        self.assertIsNone(ticket["consumed_at"])
        self.assertFalse((self.fwlab_root / "approvals/fwflash-esp-no-port.claim").exists())

    def test_flash_without_ticket_still_requires_approval_before_port_check(self):
        args = type("Args", (), {
            "target": self.target["id"], "mode": "flash", "wait": True,
            "scenario": None, "work": "work/atlas4", "firmware": None,
            "netlist": None, "port": None, "probe": None, "timeout": 10,
            "erase_all": False, "physical_confirm": True,
            "approval_ticket": None, "project_root": str(self.root),
        })()
        result = cli.command_run(args)
        self.assertEqual(result["report"]["error"]["code"], "FW_APPROVAL_REQUIRED")


class BuildCommandTest(Esp32Fixture):
    def test_build_executes_only_fixed_script_and_returns_manifest_summary(self):
        # 用 Python 替身验证 CLI 的固定 argv/路径与 manifest 阶段；真实
        # PowerShell 脚本由单独的离线构建验收执行，不在单元测试调用 pio。
        script = self.fw / "build_esp32s3.ps1"
        with mock.patch.object(os, "name", "nt"), \
             mock.patch.object(cli.shutil, "which", return_value="powershell.exe"), \
             mock.patch.object(cli.subprocess, "Popen") as popen, \
             mock.patch.object(cli.source_hash, "compute_source_set",
                               wraps=__import__("chain.fwlab.source_hash", fromlist=["compute_source_set"]).compute_source_set):
            process = mock.Mock()
            process.wait.return_value = 0
            process.pid = 1
            process.returncode = 0
            popen.return_value = process

            def fake_popen(argv, **_kwargs):
                info_path = Path(argv[argv.index("-BuildInfoPath") + 1])
                common.write_json_atomic(info_path, {
                    "target_id": self.target["id"], "tool": "platformio",
                    "version": "6.2.0", "flasher_args_path": None,
                })
                image_dir = self.fw / "fwlab/images/esp32s3-bringup"
                image_dir.mkdir(parents=True, exist_ok=True)
                for role, name in esp32_tools.IMAGE_NAMES.items():
                    (image_dir / name).write_bytes(role.encode() * 10)
                return process

            popen.side_effect = fake_popen
            args = type("Args", (), {
                "target": self.target["id"], "work": "work/atlas4", "firmware": None,
                "project_root": str(self.root), "timeout": 20,
            })()
            result = cli.command_build(args)
        self.assertTrue(result["built"])
        self.assertEqual(len(result["images"]), 3)
        self.assertIsNone(result["simulation_evidence"])
        self.assertIsNone(result["flash_evidence"])
        argv = popen.call_args.args[0]
        self.assertIn("-ExecutionPolicy", argv)
        self.assertEqual(Path(argv[argv.index("-File") + 1]).resolve(), script.resolve())
        self.assertNotIn(" arbitrary ", " ".join(argv))

    def test_manifest_rejects_source_change_without_new_build(self):
        self.make_images()
        (self.fw / "src/main.cpp").write_text("changed after build\n", encoding="utf-8")
        args = type("Args", (), {
            "target": self.target["id"], "work": "work/atlas4", "firmware": None,
            "project_root": str(self.root), "build_info": None,
        })()
        with self.assertRaises(common.FwlabError) as ctx:
            cli.command_manifest(args)
        self.assertEqual(ctx.exception.code, "FW_SOURCE_DIRTY")

    def test_manifest_rejects_tampered_build_info_output_hash(self):
        manifest = self.make_images()
        info_path = esp32_tools.build_info_path(self.fw, self.target["id"])
        info = common.read_json(info_path)
        info["outputs"][0]["sha256"] = "0" * 64
        common.write_json_atomic(info_path, info)
        args = type("Args", (), {
            "target": self.target["id"], "work": "work/atlas4", "firmware": None,
            "project_root": str(self.root), "build_info": None,
        })()
        with self.assertRaises(common.FwlabError) as ctx:
            cli.command_manifest(args)
        self.assertEqual(ctx.exception.code, "FW_BUILD_INFO_INVALID")

    def test_failed_build_does_not_replace_existing_manifest(self):
        old_manifest = self.make_images()
        manifest_path = self.root / self.target["images"]["manifest"]
        old_bytes = manifest_path.read_bytes()
        with mock.patch.object(os, "name", "nt"), \
             mock.patch.object(cli.shutil, "which", return_value="powershell.exe"), \
             mock.patch.object(cli.subprocess, "Popen") as popen:
            process = mock.Mock()
            process.wait.return_value = 7
            process.returncode = 7
            process.pid = 1
            popen.return_value = process
            args = type("Args", (), {
                "target": self.target["id"], "work": "work/atlas4", "firmware": None,
                "project_root": str(self.root), "timeout": 20,
            })()
            with self.assertRaises(common.FwlabError) as ctx:
                cli.command_build(args)
        self.assertEqual(ctx.exception.code, "FW_BUILD_FAILED")
        self.assertEqual(manifest_path.read_bytes(), old_bytes)
        self.assertEqual(old_manifest["target_id"], self.target["id"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
