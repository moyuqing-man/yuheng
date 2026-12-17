# -*- coding: utf-8 -*-
"""P5：STM32 启动/链接静态契约、pinmap 门禁、Renode/OpenOCD fake 测试。

所有烧录/进程行为均通过注入或 mock；不会连接 ST-Link、串口或真实目标板。
"""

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

from chain.fwlab import cli, common, images, profiles, source_hash, tasks  # noqa: E402
from chain.fwlab.runners import base, openocd_real, renode_stm32  # noqa: E402

FW_REL = Path("work/atlas4/firmware")


def completed(code=0, out="", err=""):
    return common.subprocess.CompletedProcess([], code, out, err)


class Stm32StaticAndSourceTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.fw = ROOT / FW_REL
        cls.target = profiles.get_target("atl-fc405", project_root=ROOT)

    def test_vector_reset_data_bss_and_flash_sram_constants(self):
        startup = (self.fw / "target/stm32f405/startup_stm32f405.c").read_text(encoding="utf-8")
        linker = (self.fw / "linker/stm32f405rg.ld").read_text(encoding="utf-8")
        for token in (
            "0x20020000u", "Reset_Handler", "g_pfnVectors", ".isr_vector",
            "_sidata", "_sdata", "_edata", "_sbss", "_ebss", "main()",
            "weak", "Default_Handler",
        ):
            self.assertIn(token, startup)
        for token in (
            "ORIGIN = 0x08000000", "LENGTH = 1024K",
            "ORIGIN = 0x20000000", "LENGTH = 128K",
            "ORIGIN = 0x10000000", "LENGTH = 64K",
            "ENTRY(Reset_Handler)", "_sidata = LOADADDR(.data)",
            ".data :", "AT > FLASH", ".bss :", "> RAM",
        ):
            self.assertIn(token, linker)
        self.assertNotIn("> CCM", linker)

    def test_bringup_has_no_hal_and_reuses_real_flight_core(self):
        board = (self.fw / "target/stm32f405/board.c").read_text(encoding="utf-8")
        main = (self.fw / "target/stm32f405/bringup_main.c").read_text(encoding="utf-8")
        selftest = (self.fw / "tests/target_selftest.c").read_text(encoding="utf-8")
        self.assertIn("PACKAGE_PIN_UNVERIFIED", (self.fw / "target/stm32f405/board.h").read_text(encoding="utf-8"))
        self.assertIn("BOARD_USART1_PINMUX_STATUS", main)
        self.assertIn("pinmux_unverified", (self.fw / "target/stm32f405/board.h").read_text(encoding="utf-8"))
        self.assertIn("HSI16", main)
        self.assertNotIn("RCC_CR_PLLON", board)
        self.assertNotIn("RCC_PLLCFGR", board)
        self.assertNotIn("HAL_", board + main + selftest)
        self.assertIn("target_run_selftest", main)
        self.assertIn("fc_eval_failsafe", selftest)
        self.assertIn("fc_arm", selftest)
        self.assertIn("fc_attitude_loop", selftest)
        self.assertIn("fc_mix", selftest)
        self.assertIn("fc_telemetry_encode", selftest)
        self.assertIn("fc_telemetry_decode", selftest)
        self.assertIn("FW_SELFTEST_PASS 6/6", main)
        self.assertIn("BOOT_LOG_OK", main)
        self.assertIn("FW_SELFTEST_FAIL", main)

    def test_source_hash_includes_new_target_and_excludes_old_empty_shell(self):
        result = source_hash.compute_source_set(self.target, self.fw)
        files = set(result["source_files"])
        required = {
            "src/flight_core.c", "src/telemetry.c",
            "tests/target_selftest.c", "target/stm32f405/startup_stm32f405.c",
            "target/stm32f405/bringup_main.c", "target/stm32f405/uart.c",
            "target/stm32f405/board.c", "target/stm32f405/stm32f405_regs.h",
            "linker/stm32f405rg.ld", "build_stm32.ps1", "datasheet_pinmap.json",
        }
        self.assertTrue(required.issubset(files), required - files)
        self.assertNotIn("target/main_stm32f405.c", files)
        self.assertNotIn("target/build/atl_fc405_bringup.elf", files)
        self.assertNotIn("fwlab/build-info/atl-fc405.json", files)

    def test_real_draft_pinmap_is_not_verified(self):
        doc = common.read_json(self.fw / "datasheet_pinmap.json")
        self.assertFalse(doc["verified"])
        for name in openocd_real.PACKAGE_SIGNALS:
            row = doc["signals"][name]
            self.assertIsNone(row["package_pin"])
            self.assertFalse(row["verified"])
        with self.assertRaises(common.FwlabError) as ctx:
            openocd_real.validate_datasheet_pinmap(self.target, self.fw)
        self.assertEqual(ctx.exception.code, "FW_PACKAGE_PIN_UNVERIFIED")


class Stm32Fixture(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets_dir = self.root / "targets"
        self.targets_dir.mkdir()
        self.target = copy.deepcopy(profiles.get_target("atl-fc405", project_root=ROOT))
        self.target["pcb"] = {
            "netlist": None, "required_nets": [], "board_scope": "unit_test",
            "required_refs": [], "connectors": {},
        }
        self.target["simulation"]["platform_verified"] = False
        (self.targets_dir / "atl-fc405.json").write_text(json.dumps(self.target), encoding="utf-8")
        self.old_targets = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets_dir)

        self.fw = self.root / FW_REL
        for rel in ("include", "src", "tests", "target/stm32f405", "linker"):
            (self.fw / rel).mkdir(parents=True, exist_ok=True)
        for rel in (
            "include/flight_core.h", "include/flight_config.h", "include/telemetry.h",
            "src/flight_core.c", "src/telemetry.c", "tests/target_selftest.c",
            "target/stm32f405/startup_stm32f405.c", "target/stm32f405/bringup_main.c",
            "target/stm32f405/uart.c", "target/stm32f405/board.c",
            "linker/stm32f405rg.ld",
        ):
            (self.fw / rel).write_text("/* fixture source */\n", encoding="utf-8")
        (self.fw / "target/stm32f405/board.h").write_text(
            "#define BOARD_USART1_TX_GPIO_PORT 'A'\n"
            "#define BOARD_USART1_TX_PIN 9u\n"
            "#define BOARD_USART1_RX_GPIO_PORT 'A'\n"
            "#define BOARD_USART1_RX_PIN 10u\n"
            "#define BOARD_USART1_GPIO_AF 7u\n",
            encoding="utf-8",
        )
        self.pinmap = common.read_json(ROOT / FW_REL / "datasheet_pinmap.json")
        self.pinmap_path = self.fw / "datasheet_pinmap.json"
        common.write_json_atomic(self.pinmap_path, self.pinmap)
        self.script = self.fw / "build_stm32.ps1"
        self.script.write_text("# fixture build script\n", encoding="utf-8")

        platform_dir = self.root / "chain/fwlab/targets/renode"
        platform_dir.mkdir(parents=True)
        (platform_dir / "atl_fc405.resc").write_text("# unverified fixture\n", encoding="utf-8")
        (platform_dir / "atl_fc405.repl").write_text("// unverified fixture\n", encoding="utf-8")

        self.fwlab_root = self.fw / "fwlab"
        self.task_id = "fw-stm32-test"
        self.directory = self.fwlab_root / "tasks" / self.task_id
        self.elf = self.fw / self.target["build"]["outputs"][0]["path"]
        self.elf.parent.mkdir(parents=True, exist_ok=True)
        self.elf.write_bytes(b"not-a-real-elf; test hash only" * 8)
        self.manifest = images.build_manifest(
            self.target, self.fw, {"tool": "fake-test", "version": "1"}
        )
        manifest_path = images.resolve_manifest_path(
            self.target, self.root, self.root / "work/atlas4", self.fw, for_write=True
        )
        self.manifest_info = {
            "manifest_doc": self.manifest,
            "manifest_sha256": common.sha256_file(manifest_path),
            "image_set_sha256": images.image_set_sha256(self.manifest),
        }
        self.openocd_ref = openocd_real.OpenOcdRef(
            self.root / "fake-openocd", "configured", "Open On-Chip Debugger fake"
        )

    def tearDown(self):
        if self.old_targets is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_targets
        try:
            self.td.cleanup()
        except (OSError, PermissionError):
            pass

    def make_valid_pinmap(self):
        doc = copy.deepcopy(self.pinmap)
        doc["verified"] = True
        doc["reviewed_by"] = "unit-test-reviewer"
        doc["reviewed_at"] = "2026-12-16"
        doc["datasheet"] = {"document": "STM32F405xx datasheet", "revision": "test-rev", "page": "test-page"}
        for name in openocd_real.PACKAGE_SIGNALS:
            doc["signals"][name].update({
                "package_pin": "1",
                "gpio_port": "GPIOA" if name.startswith(("USART", "SWD", "SWC")) else None,
                "gpio_pin": (9 if name == "USART1_TX" else 10 if name == "USART1_RX"
                             else 13 if name == "SWDIO" else 14 if name == "SWCLK" else None),
                "gpio_af": "AF7" if name.startswith("USART") else "AF0",
                "datasheet_revision": "test-rev",
                "datasheet_page": "42",
                "reviewed_by": "unit-test-reviewer",
                "reviewed_at": "2026-12-16",
                "verified": True,
            })
        common.write_json_atomic(self.pinmap_path, doc)
        return doc

    def allocate(self, mode="flash"):
        if not (self.directory / "task.json").is_file():
            tasks.allocate_task(
                self.fwlab_root, self.target["id"], mode, task_id=self.task_id,
                params={}, timeout_s=30,
            )
        tasks.mark_running(self.directory, stage="prepare", note="unit test")

    def watcher(self):
        watcher = base.RunWatcher(self.directory, timeout_s=20)
        self.addCleanup(watcher.stop)
        return watcher

    def cli_args(self, mode="simulate", **kw):
        values = {
            "target": self.target["id"], "mode": mode, "wait": True,
            "scenario": None, "work": "work/atlas4", "firmware": None,
            "netlist": None, "port": "COM31", "probe": "stlink", "timeout": 20,
            "erase_all": False, "physical_confirm": mode == "flash",
            "approval_ticket": None, "project_root": str(self.root),
        }
        values.update(kw)
        return type("Args", (), values)()


class PinmapGateTest(Stm32Fixture):
    def test_every_signal_and_review_field_is_required(self):
        self.make_valid_pinmap()
        result = openocd_real.validate_datasheet_pinmap(self.target, self.fw)
        self.assertTrue(result["verified"])
        for name in openocd_real.PACKAGE_SIGNALS:
            for field in openocd_real.REVIEW_FIELDS:
                doc = self.make_valid_pinmap()
                if field == "verified":
                    doc["signals"][name][field] = False
                elif field in ("package_pin", "gpio_port", "gpio_pin", "gpio_af",
                               "datasheet_revision", "datasheet_page",
                               "reviewed_by", "reviewed_at"):
                    if field in ("gpio_af", "gpio_port", "gpio_pin") and name in ("NRST", "BOOT0"):
                        # 非复用复位/启动脚允许 GPIO/AF=null，但字段本身必须存在。
                        doc["signals"][name].pop(field, None)
                    else:
                        doc["signals"][name][field] = None
                common.write_json_atomic(self.pinmap_path, doc)
                with self.subTest(signal=name, field=field):
                    with self.assertRaises(common.FwlabError) as ctx:
                        openocd_real.validate_datasheet_pinmap(self.target, self.fw)
                    self.assertEqual(ctx.exception.code, "FW_PACKAGE_PIN_UNVERIFIED")

    def test_identify_rejects_incomplete_map_before_probe_or_tool(self):
        with mock.patch.object(openocd_real, "find_openocd") as find_tool:
            with self.assertRaises(common.FwlabError) as ctx:
                openocd_real.identify(
                    target=self.target, project_root=self.root, firmware_root=self.fw,
                    probe="stlink", openocd_ref=self.openocd_ref,
                )
        self.assertEqual(ctx.exception.code, "FW_PACKAGE_PIN_UNVERIFIED")
        find_tool.assert_not_called()

        args = self.cli_args(mode="flash")
        args.firmware = str(self.fw.relative_to(self.root))
        args.work = None
        with mock.patch.object(openocd_real, "find_openocd") as cli_find_tool:
            with self.assertRaises(common.FwlabError) as ctx:
                cli.command_identify(args)
        self.assertEqual(ctx.exception.code, "FW_PACKAGE_PIN_UNVERIFIED")
        cli_find_tool.assert_not_called()

    def test_flash_rejects_incomplete_map_before_identifier(self):
        self.allocate("flash")
        with mock.patch.object(openocd_real, "find_openocd") as find_tool:
            with self.assertRaises(common.FwlabError) as ctx:
                openocd_real.execute_flash(
                    task_dir=self.directory, target=self.target,
                    manifest_info=self.manifest_info, firmware_root=self.fw,
                    port="COM31", probe="stlink", erase_all=False,
                    watcher=self.watcher(), identifier=lambda **_: self.fail("must not identify"),
                )
        self.assertEqual(ctx.exception.code, "FW_PACKAGE_PIN_UNVERIFIED")
        find_tool.assert_not_called()

    def test_usart_pinmap_must_match_compiled_board_configuration(self):
        doc = self.make_valid_pinmap()
        doc["signals"]["USART1_TX"].update({"gpio_port": "GPIOA", "gpio_pin": 6,
                                            "gpio_af": "AF7"})
        common.write_json_atomic(self.pinmap_path, doc)
        with self.assertRaises(common.FwlabError) as ctx:
            openocd_real.validate_datasheet_pinmap(self.target, self.fw)
        self.assertEqual(ctx.exception.code, "FW_PACKAGE_PIN_UNVERIFIED")
        self.assertTrue(any("board.h" in item for item in ctx.exception.details["problems"]))

    def test_identify_requires_explicit_probe_voltage_and_f405_dev_id(self):
        self.make_valid_pinmap()
        with self.assertRaises(common.FwlabError) as ctx:
            openocd_real.identify(
                target=self.target, project_root=self.root, firmware_root=self.fw,
                probe=None, openocd_ref=self.openocd_ref,
            )
        self.assertEqual(ctx.exception.code, "FW_PROBE_NOT_FOUND")

        output = "Info : target voltage: 3.29 V\n0xE0042000: 10006413\n"
        result = openocd_real.identify(
            target=self.target, project_root=self.root, firmware_root=self.fw,
            probe="stlink", openocd_ref=self.openocd_ref,
            runner=lambda argv: completed(0, output, ""),
        )
        self.assertEqual(result["chip_id"], "0x413")
        self.assertAlmostEqual(result["voltage_v"], 3.29)
        self.assertFalse(result["write_performed"])

        with self.assertRaises(common.FwlabError) as ctx:
            openocd_real.identify(
                target=self.target, project_root=self.root, firmware_root=self.fw,
                probe="stlink", openocd_ref=self.openocd_ref,
                runner=lambda argv: completed(0, "target voltage: 3.3 V\n0xE0042000: 10006419\n", ""),
            )
        self.assertEqual(ctx.exception.code, "FW_CHIP_MISMATCH")

        with self.assertRaises(common.FwlabError) as ctx:
            openocd_real.identify(
                target=self.target, project_root=self.root, firmware_root=self.fw,
                probe="stlink", openocd_ref=self.openocd_ref,
                runner=lambda argv: completed(0, "target voltage: 1.8 V\n0xE0042000: 10006413\n", ""),
            )
        self.assertEqual(ctx.exception.code, "FW_VOLTAGE_CHECK_FAILED")


class FakeOpenOcdFlashTest(Stm32Fixture):
    def setUp(self):
        super().setUp()
        self.make_valid_pinmap()
        self.allocate("flash")
        self.uart_text = "FW_SELFTEST_PASS 6/6\nBOOT_LOG_OK\n"

    def run_flash(self, *, verify_text="** Verified OK **", verify_exit=0, uart_text=None):
        calls = []

        def managed(ref, target, commands, task_dir, watcher, cwd):
            joined = " ; ".join(commands)
            calls.append(list(commands))
            if "program" in joined:
                stage, code, text = "write", 0, "** Programming Finished **\n"
            elif "verify_image" in joined:
                stage, code, text = "verify", verify_exit, verify_text + "\n"
            else:
                stage, code, text = "reset", 0, "reset run\n"
            stdout = self.directory / "logs/runner.stdout.log"
            stderr = self.directory / "logs/runner.stderr.log"
            stdout.parent.mkdir(exist_ok=True)
            with open(stdout, "a", encoding="utf-8") as handle:
                handle.write(text)
            stderr.touch()
            argv = ["openocd"] + commands
            return base.ProcessResult(argv, 1, code, stdout, stderr), text, ["openocd"] + commands

        default_uart_text = self.uart_text

        class Capture:
            error_code = None
            error_message = None

            def __init__(self, port, config, path):
                self.path = path
                self.closed = False

            def open(self):
                self.path.parent.mkdir(parents=True, exist_ok=True)
                self.path.write_text(uart_text if uart_text is not None else default_uart_text,
                                     encoding="utf-8")
                return True

            def drain(self, duration):
                return self.path.read_text(encoding="utf-8")

            def close(self):
                self.closed = True

        identified = {"chip_id": "0x413", "voltage_v": 3.29}
        with mock.patch.object(openocd_real, "_run_openocd", side_effect=managed):
            doc = openocd_real.execute_flash(
                task_dir=self.directory, target=self.target,
                manifest_info=self.manifest_info, firmware_root=self.fw,
                port="COM31", probe="stlink", erase_all=False,
                watcher=self.watcher(), openocd_ref=self.openocd_ref,
                identifier=lambda **_: identified, capture_factory=Capture,
                reset_wait_s=0.01,
            )
        return doc, calls

    def test_write_verify_reset_and_uart_are_independent(self):
        doc, calls = self.run_flash()
        self.assertEqual(doc["verdict"], "pass", doc.get("error"))
        self.assertTrue(doc["real_flash"]["write_pass"])
        self.assertTrue(doc["real_flash"]["verify_pass"])
        self.assertTrue(doc["real_flash"]["reset_pass"])
        self.assertTrue(doc["hardware_boot"]["pass"])
        self.assertEqual(doc["evidence_level"], "hardware_boot")
        self.assertTrue(doc["scope"]["physical_flash"])
        self.assertTrue(doc["scope"]["physical_power_on"])
        self.assertEqual(len(calls), 3)
        self.assertTrue(any("program" in command for command in calls[0]))
        self.assertTrue(any("verify_image" in command for command in calls[1]))
        self.assertTrue(any("reset run" in command for command in calls[2]))
        violations = report_violations(doc, self.directory, self.target)
        self.assertEqual(violations, [])

    def test_openocd_exit_zero_without_verified_text_cannot_pass(self):
        doc, _calls = self.run_flash(verify_text="", verify_exit=0)
        self.assertEqual(doc["verdict"], "fail")
        self.assertTrue(doc["real_flash"]["write_pass"])
        self.assertFalse(doc["real_flash"]["verify_pass"])
        self.assertFalse(doc["real_flash"]["reset_pass"])
        self.assertEqual(doc["error"]["code"], "FW_VERIFY_FAILED")
        self.assertNotEqual(doc["evidence_level"], "real_flash")

    def test_uart_without_markers_cannot_pass_hardware_boot(self):
        doc, _calls = self.run_flash(uart_text="ordinary boot only\n")
        self.assertEqual(doc["verdict"], "fail")
        self.assertTrue(doc["real_flash"]["verify_pass"])
        self.assertTrue(doc["real_flash"]["reset_pass"])
        self.assertFalse(doc["hardware_boot"]["pass"])
        self.assertEqual(doc["error"]["code"], "FW_BOOT_MARKER_MISSING")
        self.assertEqual(doc["evidence_level"], "real_flash")
        self.assertFalse(doc["scope"]["physical_power_on"])
        violations = report_violations(doc, self.directory, self.target)
        self.assertEqual(violations, [])


def report_violations(doc, directory, target):
    from chain.fwlab import report
    return report.validate_report_shape(doc, report_dir=directory, target_doc=target)


class FakeRenodeProcess:
    def __init__(self, argv, uart_text="", exit_code=0, **_kwargs):
        self.argv = argv
        self.pid = 515151
        self.returncode = None
        self.exit_code = exit_code
        self.uart = Path(argv[argv.index("--uart-log") + 1]) if "--uart-log" in argv else None
        # 测试直接按任务目录定位 runner 创建的 uart.log，避免解析未验证脚本。
        for arg in argv:
            if arg.endswith("atl_fc405.resc"):
                self.uart = Path(arg).parents[4] / "tasks" / "fw-stm32-test/logs/uart.log"
        if uart_text and self.uart is not None:
            self.uart.parent.mkdir(parents=True, exist_ok=True)
            self.uart.write_text(uart_text, encoding="utf-8")

    def poll(self):
        if self.returncode is None:
            self.returncode = self.exit_code
        return self.returncode

    def wait(self, timeout=None):
        self.returncode = self.exit_code if self.returncode is None else self.returncode
        return self.returncode

    def kill(self):
        self.returncode = -9


class RenodeGateTest(Stm32Fixture):
    def test_unverified_platform_blocks_before_tool_or_process(self):
        self.allocate("simulate")
        with mock.patch.object(renode_stm32, "find_renode") as find_tool, \
             mock.patch.object(renode_stm32.subprocess, "Popen") as popen:
            doc = renode_stm32.execute_renode(
                task_dir=self.directory, target=self.target,
                manifest_info=self.manifest_info, firmware_root=self.fw,
                project_root=self.root, watcher=self.watcher(), timeout_s=3,
            )
        self.assertEqual(doc["verdict"], "blocked")
        self.assertFalse(doc["executed"])
        self.assertEqual(doc["error"]["code"], "FW_PLATFORM_UNVERIFIED")
        find_tool.assert_not_called()
        popen.assert_not_called()

    def test_cli_unverified_renode_is_blocked_not_visual_or_tool_success(self):
        args = self.cli_args(mode="simulate")
        with mock.patch.object(renode_stm32, "find_renode") as find_tool:
            data = cli.command_run(args)
        self.assertEqual(data["verdict"], "blocked")
        self.assertEqual(data["exit_code"], 3)
        self.assertEqual(data["report"]["error"]["code"], "FW_PLATFORM_UNVERIFIED")
        self.assertFalse(data["executed"])
        self.assertFalse(data["g7_eligible"])
        find_tool.assert_not_called()

    def test_missing_renode_is_tool_missing(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("YUHENG_RENODE_PATH", None)
            with mock.patch.object(renode_stm32.shutil, "which", return_value=None), \
                 mock.patch.object(Path, "is_dir", return_value=False):
                with self.assertRaises(common.FwlabError) as ctx:
                    renode_stm32.find_renode()
        self.assertEqual(ctx.exception.code, "FW_TOOL_MISSING")

    def test_explicitly_verified_target_derives_support_but_runner_does_not_flip_profile(self):
        self.target["simulation"]["platform_verified"] = True
        self.allocate("simulate")
        uart = self.directory / "logs/uart.log"

        def starter(argv, **kwargs):
            # execute_renode 在启动前固定清空该路径；fake 在启动后写入真实文件。
            uart.parent.mkdir(parents=True, exist_ok=True)
            uart.write_text("FW_SELFTEST_PASS 6/6\nBOOT_LOG_OK\n", encoding="utf-8")
            process = mock.Mock()
            process.pid = 515151
            process.poll.return_value = None
            process.wait.return_value = 0
            process.returncode = 0
            return process

        ref = images and __import__("chain.fwlab.runners.esp32_tools", fromlist=["ToolRef"]).ToolRef(
            self.root / "fake-renode", "configured", "Renode fake 1.0", False
        )
        with mock.patch.object(renode_stm32.subprocess, "Popen", side_effect=starter):
            doc = renode_stm32.execute_renode(
                task_dir=self.directory, target=self.target,
                manifest_info=self.manifest_info, firmware_root=self.fw,
                project_root=self.root, watcher=self.watcher(), timeout_s=3,
                renode_ref=ref,
            )
        self.assertEqual(doc["verdict"], "pass", doc.get("error"))
        self.assertTrue(doc["executed"])
        self.assertEqual(doc["scope"]["simulated"], ["cpu", "flash", "sram", "usart1"])
        self.assertNotIn("imu", doc["scope"]["simulated"])
        self.assertTrue(doc["g7_eligible"])
        self.assertTrue(doc["target_support_verified"])
        self.assertTrue(doc["tool"]["target_support_verified"])
        # runner 只读取认证，不修改正式 target 档案中的 false。
        official = json.loads(
            (ROOT / "chain/fwlab/targets/atl-fc405.json").read_text(encoding="utf-8")
        )
        self.assertIs(official["simulation"]["platform_verified"], False)
        self.assertEqual(report_violations(doc, self.directory, self.target), [])

    def test_fake_renode_empty_uart_cannot_pass(self):
        self.target["simulation"]["platform_verified"] = True
        self.allocate("simulate")

        def starter(argv, **kwargs):
            process = mock.Mock()
            process.pid = 515152
            process.poll.return_value = 0
            process.wait.return_value = 0
            process.returncode = 0
            return process

        ref = __import__("chain.fwlab.runners.esp32_tools", fromlist=["ToolRef"]).ToolRef(
            self.root / "fake-renode", "configured", "Renode fake 1.0", False
        )
        with mock.patch.object(renode_stm32.subprocess, "Popen", side_effect=starter):
            doc = renode_stm32.execute_renode(
                task_dir=self.directory, target=self.target,
                manifest_info=self.manifest_info, firmware_root=self.fw,
                project_root=self.root, watcher=self.watcher(), timeout_s=3,
                renode_ref=ref,
            )
        self.assertEqual(doc["verdict"], "fail")
        self.assertEqual(doc["error"]["code"], "FW_SIM_NO_UART")
        self.assertFalse(doc["g7_eligible"])


class NoArmToolchainBuildTest(Stm32Fixture):
    @unittest.skipUnless(os.name == "nt", "PowerShell build script is Windows-first")
    def test_real_script_without_gcc_returns_tool_missing_and_writes_no_elf_or_build_info(self):
        powershell = __import__("shutil").which("powershell.exe") or __import__("shutil").which("pwsh")
        if not powershell:
            self.skipTest("Windows PowerShell unavailable")
        real_script = ROOT / FW_REL / "build_stm32.ps1"
        self.script.write_bytes(real_script.read_bytes())
        info_path = self.fw / "fwlab/build-info/atl-fc405.json"
        # setUp 的占位 ELF 仅用于 manifest；本用例验证真实构建不得遗留新产物。
        self.elf.unlink()
        old_env = os.environ.copy()
        try:
            os.environ["PATH"] = str(Path(powershell).parent)
            os.environ.pop("ARM_GCC_ROOT", None)
            with mock.patch.object(cli.shutil, "which", return_value=powershell):
                with self.assertRaises(common.FwlabError) as ctx:
                    cli.command_build(self.cli_args(mode="visual", timeout=30))
        finally:
            os.environ.clear()
            os.environ.update(old_env)
        self.assertEqual(ctx.exception.code, "FW_TOOL_MISSING")
        self.assertIn("arm-none-eabi-gcc not found", ctx.exception.details.get("tail", ""))
        self.assertFalse(self.elf.exists())
        self.assertFalse(info_path.exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
