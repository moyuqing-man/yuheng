# -*- coding: utf-8 -*-
"""P1 fwlab：源码集、镜像清单、prepare 与 CLI 测试。"""
from __future__ import annotations

import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import cli, common, images, source_hash  # noqa: E402
from chain.fwlab.runners import esp32_tools  # noqa: E402
from chain.tests.test_fwlab_common import target_doc  # noqa: E402


class FirmwareTestCase(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets = self.root / "targets"
        self.targets.mkdir()
        self.target = target_doc()
        self.target["pcb"]["netlist"] = "pcb/netlist.json"
        (self.root / "pcb").mkdir()
        common.write_json_atomic(self.root / "pcb/netlist.json", {
            "schema": "productchain/netlist@2",
            "board_mm": [20.0, 20.0],
            "pads": [
                {"ref": "U1", "pin": pin, "name": pin, "net": pin}
                for pin in ("GND", "NRST", "SWDIO", "SWCLK")
            ],
            "nc": [],
        })
        (self.targets / "test-fc405.json").write_text(
            json.dumps(self.target), encoding="utf-8"
        )
        self.old_env = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)
        self.fw = self.root / "work/atlas4/firmware"
        (self.fw / "src").mkdir(parents=True)
        (self.fw / "include").mkdir()
        (self.fw / "build").mkdir()
        (self.fw / "src/main.c").write_bytes(b"int main(void) { return 0; }\n")
        (self.fw / "include/board.h").write_text("#pragma once\n", encoding="utf-8")
        (self.fw / "main.c").write_text("const char *entry = \"main\";\n", encoding="utf-8")
        (self.fw / "build.ps1").write_text("# build\n", encoding="utf-8")
        (self.fw / "build/app.elf").write_bytes(b"\x7fELF-synthetic")

    def tearDown(self):
        if self.old_env is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_env
        self.td.cleanup()

    def build(self):
        return images.build_manifest(self.target, self.fw, {"tool": "test-gcc"})

    def manifest_path(self):
        return self.root / self.target["images"]["manifest"]

    def cli(self, argv):
        stdout = io.StringIO()
        stderr = io.StringIO()
        with redirect_stdout(stdout), redirect_stderr(stderr):
            code = cli.main(argv)
        text = stdout.getvalue().strip()
        start = text.rfind('{"ok"')
        payload = json.loads(text[start:]) if start >= 0 else None
        return code, payload, stdout.getvalue(), stderr.getvalue()


class SourceHashTest(FirmwareTestCase):
    def test_hash_order_and_exact_byte_stream(self):
        result = source_hash.compute_source_set(self.target, self.fw)
        rels = result["source_files"]
        self.assertEqual(rels, sorted(rels))
        self.assertIn("src/main.c", rels)
        self.assertIn("include/board.h", rels)
        self.assertIn("main.c", rels)
        self.assertIn("build.ps1", rels)
        self.assertNotIn("build/app.elf", rels)
        h = __import__("hashlib").sha256()
        for rel in rels:
            data = (self.fw / rel).read_bytes()
            h.update(rel.encode("utf-8") + b"\0" + str(len(data)).encode("ascii") + b"\0" + data + b"\0")
        self.assertEqual(result["source_set_sha256"], h.hexdigest())

    def test_change_add_delete_and_ignored_outputs(self):
        h0 = source_hash.compute_source_set(self.target, self.fw)["source_set_sha256"]
        (self.fw / "src/main.c").write_text("changed\n", encoding="utf-8")
        h1 = source_hash.compute_source_set(self.target, self.fw)["source_set_sha256"]
        self.assertNotEqual(h0, h1)
        (self.fw / "src/new.h").write_text("new\n", encoding="utf-8")
        h2 = source_hash.compute_source_set(self.target, self.fw)["source_set_sha256"]
        self.assertNotEqual(h1, h2)
        (self.fw / "src/new.h").unlink()
        h3 = source_hash.compute_source_set(self.target, self.fw)["source_set_sha256"]
        self.assertEqual(h1, h3)
        for rel in ["build/app.o", "build/app.log", "src/generated.bin", "src/cache.pyc"]:
            p = self.fw / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(b"not source")
        (self.fw / "fwlab").mkdir(exist_ok=True)
        (self.fw / "fwlab/prepare.json").write_text("{}", encoding="utf-8")
        h4 = source_hash.compute_source_set(self.target, self.fw)["source_set_sha256"]
        self.assertEqual(h1, h4)

    def test_excluded_wins_and_missing_explicit_file_fails(self):
        self.target["build"]["source_files"].append("missing.c")
        with self.assertRaises(common.FwlabError) as ctx:
            source_hash.compute_source_set(self.target, self.fw)
        self.assertEqual(ctx.exception.code, "FW_SOURCE_MISSING")
        self.target["build"]["excluded_source_files"].append("missing.c")
        result = source_hash.compute_source_set(self.target, self.fw)
        self.assertNotIn("missing.c", result["source_files"])
        self.target["build"]["excluded_source_files"].append("src/main.c")
        result = source_hash.compute_source_set(self.target, self.fw)
        self.assertNotIn("src/main.c", result["source_files"])

    def test_source_root_dot_does_not_recurse_build_or_fwlab(self):
        self.target["build"]["source_roots"] = [".", "src"]
        result = source_hash.compute_source_set(self.target, self.fw)
        self.assertIn("main.c", result["source_files"])
        self.assertNotIn("build/app.elf", result["source_files"])
        self.assertNotIn("fwlab/prepare.json", result["source_files"])

    def test_missing_source_root_is_error_and_uppercase_suffixes_included(self):
        (self.fw / "src/UPPER.C").write_bytes(b"upper-c")
        (self.fw / "include/UPPER.H").write_bytes(b"upper-h")
        result = source_hash.compute_source_set(self.target, self.fw)
        self.assertIn("src/UPPER.C", result["source_files"])
        self.assertIn("include/UPPER.H", result["source_files"])

        self.target["build"]["source_roots"].append("linker")
        with self.assertRaises(common.FwlabError) as ctx:
            source_hash.compute_source_set(self.target, self.fw)
        self.assertEqual(ctx.exception.code, "FW_SOURCE_MISSING")
        self.assertIn("linker", ctx.exception.message)

    def test_source_root_ignores_json_and_non_source_text(self):
        (self.fw / "src/notes.txt").write_text("ignore me", encoding="utf-8")
        (self.fw / "src/config.json").write_text('{"x":1}', encoding="utf-8")
        result = source_hash.compute_source_set(self.target, self.fw)
        self.assertNotIn("src/notes.txt", result["source_files"])
        self.assertNotIn("src/config.json", result["source_files"])


class ManifestTest(FirmwareTestCase):
    def test_build_writes_manifest_and_deterministic_image_set(self):
        manifest = self.build()
        self.assertTrue(self.manifest_path().is_file())
        self.assertEqual(manifest["schema"], "yuheng/fw-images@1")
        self.assertEqual(manifest["target_id"], "test-fc405")
        self.assertEqual(manifest["source_set_sha256"], source_hash.compute_source_set(self.target, self.fw)["source_set_sha256"])
        self.assertEqual(manifest["images"][0]["role"], "bringup")
        self.assertEqual(manifest["images"][0]["size_bytes"], 14)
        self.assertNotIn("image_set_sha256", manifest)
        value1 = images.image_set_sha256(manifest)
        value2 = images.image_set_sha256(dict(manifest, generated_at="different"))
        self.assertEqual(value1, value2)
        self.assertEqual(value1, images.compute_image_set_hash("test-fc405", manifest["images"]))
        raw_hash = common.sha256_file(self.manifest_path())
        self.assertEqual(raw_hash, images.manifest_sha256(self.manifest_path()))
        result = images.validate_manifest(self.target, manifest, self.fw)
        self.assertEqual(result["image_set_sha256"], value1)

    def test_wrong_target_duplicate_role_bad_offset_and_bad_sha(self):
        manifest = self.build()
        bad = dict(manifest, target_id="other-board")
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, bad, self.fw, check_files=False)
        self.assertEqual(ctx.exception.code, "FW_TARGET_MISMATCH")

        bad = json.loads(json.dumps(manifest))
        bad["images"].append(dict(bad["images"][0], path="build/other.elf"))
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, bad, self.fw, check_files=False)
        self.assertEqual(ctx.exception.code, "FW_IMAGE_INVALID")
        self.assertIn("duplicate", ctx.exception.message.lower())

        for offset in ["08000000", "0xZZ", "-0x1", "0x100000000"]:
            bad = json.loads(json.dumps(manifest))
            bad["images"][0]["flash_offset"] = offset
            with self.subTest(offset=offset):
                with self.assertRaises(common.FwlabError) as ctx:
                    images.validate_manifest(self.target, bad, self.fw, check_files=False)
                self.assertEqual(ctx.exception.code, "FW_IMAGE_INVALID")

        bad = json.loads(json.dumps(manifest))
        bad["images"][0]["sha256"] = "ABC"
        with self.assertRaises(common.FwlabError):
            images.validate_manifest(self.target, bad, self.fw, check_files=False)

    def test_manifest_path_is_fixed_to_target_output_even_with_matching_hash(self):
        manifest = self.build()
        alternate = self.fw / "build/alternate.elf"
        alternate.write_bytes(b"alternate-content")
        bad = json.loads(json.dumps(manifest))
        bad["images"][0].update({
            "path": "build/alternate.elf",
            "size_bytes": alternate.stat().st_size,
            "sha256": common.sha256_file(alternate),
        })
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, bad, self.fw, check_files=True)
        self.assertEqual(ctx.exception.code, "FW_IMAGE_INVALID")
        self.assertIn("path", ctx.exception.message)

        # Windows 分隔符只做规范化，不应误拒固定路径。
        good = json.loads(json.dumps(manifest))
        good["images"][0]["path"] = r"build\app.elf"
        validated = images.validate_manifest(self.target, good, self.fw, check_files=True)
        self.assertEqual(validated["manifest"]["images"][0]["path"], "build/app.elf")

    def test_expected_source_files_must_match_manifest_snapshot(self):
        manifest = self.build()
        expected = source_hash.compute_source_set(self.target, self.fw)["source_files"]
        images.validate_manifest(
            self.target, manifest, self.fw, check_files=False,
            expected_source_files=expected,
        )
        bad = json.loads(json.dumps(manifest))
        bad["source_files"] = sorted(bad["source_files"] + ["src/zzz_new.h"])
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(
                self.target, bad, self.fw, check_files=False,
                expected_source_files=expected,
            )
        self.assertEqual(ctx.exception.code, "FW_IMAGE_INVALID")
        self.assertTrue(any(key.startswith("source_files") for key in ctx.exception.details["fields"]))

        # check_files=True 时即使调用方不传 expected_source_files 也必须重算。
        with self.assertRaises(common.FwlabError):
            images.validate_manifest(self.target, bad, self.fw, check_files=True)

    def test_zero_required_oversize_and_wrong_actual_hash(self):
        manifest = self.build()
        (self.fw / "build/empty.elf").write_bytes(b"")
        bad = json.loads(json.dumps(manifest))
        bad["images"][0].update(path="build/empty.elf", size_bytes=0,
                                sha256=common.sha256_bytes(b""))
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, bad, self.fw)
        self.assertEqual(ctx.exception.code, "FW_IMAGE_INVALID")

        bad = json.loads(json.dumps(manifest))
        bad["images"][0]["size_bytes"] = 16 * 1024 * 1024 + 1
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, bad, self.fw, check_files=False)
        self.assertEqual(ctx.exception.code, "FW_IMAGE_TOO_LARGE")

        bad = json.loads(json.dumps(manifest))
        bad["images"][0]["sha256"] = "0" * 64
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, bad, self.fw)
        self.assertEqual(ctx.exception.code, "FW_IMAGE_HASH_MISMATCH")
        self.assertEqual(ctx.exception.exit_code, 4)

    def test_missing_required_and_path_escape(self):
        manifest = self.build()
        (self.fw / "build/app.elf").unlink()
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, manifest, self.fw)
        self.assertEqual(ctx.exception.code, "FW_IMAGE_MISSING")
        self.assertEqual(ctx.exception.exit_code, 3)

        outside = self.root / "outside.bin"
        outside.write_bytes(b"outside")
        bad = json.loads(json.dumps(manifest))
        bad["images"][0]["path"] = "../outside.bin"
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, bad, self.fw, check_files=False)
        self.assertEqual(ctx.exception.code, "FW_PATH_UNSAFE")

    def test_malformed_manifest_and_source_dirty(self):
        manifest = self.build()
        path = self.manifest_path()
        path.write_text("{bad", encoding="utf-8")
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(self.target, path, self.fw)
        self.assertEqual(ctx.exception.code, "FW_JSON_INVALID")
        with self.assertRaises(common.FwlabError) as ctx:
            images.validate_manifest(
                self.target, manifest, self.fw, check_files=False,
                current_source_hash="f" * 64,
            )
        self.assertEqual(ctx.exception.code, "FW_SOURCE_DIRTY")

    def test_underreported_oversize_actual_file_is_rejected(self):
        manifest = self.build()
        original_stat = Path.stat

        def fake_stat(path, *args, **kwargs):
            if path.name == "app.elf":
                result = mock.Mock()
                result.st_size = 16 * 1024 * 1024 + 1
                result.st_mode = 0o100644
                return result
            return original_stat(path, *args, **kwargs)

        with mock.patch.object(Path, "stat", autospec=True, side_effect=fake_stat):
            with self.assertRaises(common.FwlabError) as ctx:
                images.validate_manifest(self.target, manifest, self.fw)
        self.assertEqual(ctx.exception.code, "FW_IMAGE_TOO_LARGE")

    def test_build_rejects_oversize_without_writing_manifest(self):
        original_stat = Path.stat

        def fake_stat(path, *args, **kwargs):
            if path.name == "app.elf":
                result = mock.Mock()
                result.st_size = 16 * 1024 * 1024 + 1
                result.st_mode = 0o100644
                return result
            return original_stat(path, *args, **kwargs)

        with mock.patch.object(Path, "stat", autospec=True, side_effect=fake_stat):
            with self.assertRaises(common.FwlabError) as ctx:
                self.build()
        self.assertEqual(ctx.exception.code, "FW_IMAGE_TOO_LARGE")
        self.assertFalse(self.manifest_path().exists())

    def test_optional_missing_image_can_be_absent(self):
        self.target["build"]["outputs"].append({
            "role": "symbols", "format": "elf", "path": "build/missing.elf",
            "load_base": "0x08000000", "flash_offset": "0x08000000",
            "required": False,
        })
        self.target["images"]["required_role"] = "bringup"
        manifest = images.build_manifest(self.target, self.fw, {})
        self.assertEqual([x["role"] for x in manifest["images"]], ["bringup"])
        images.validate_manifest(self.target, manifest, self.fw)

    def test_prepare_cli_success_and_source_dirty(self):
        current_source = source_hash.compute_source_set(self.target, self.fw)
        esp32_tools.record_successful_build(
            target=self.target,
            firmware_root=self.fw,
            source_set_sha256=current_source["source_set_sha256"],
            script_info={
                "target_id": self.target["id"], "tool": "fake-build",
                "version": "1.0", "build_finished_at": common.utc_now_iso(),
            },
        )
        code, payload, _, stderr = self.cli([
            "manifest", "--target", "test-fc405", "--firmware", str(self.fw),
            "--json", "--project-root", str(self.root),
        ])
        self.assertEqual(code, 0, stderr)
        self.assertTrue(payload["ok"])
        self.assertTrue(self.manifest_path().is_file())

        code, payload, _, stderr = self.cli([
            "prepare", "--target", "test-fc405", "--firmware", str(self.fw),
            "--json", "--project-root", str(self.root),
        ])
        self.assertEqual(code, 0, stderr)
        prepare_path = self.fw / "fwlab/prepare.json"
        self.assertTrue(prepare_path.is_file())
        prepared = json.loads(prepare_path.read_text(encoding="utf-8"))
        self.assertTrue(prepared["ready"])
        self.assertEqual(prepared["target_id"], "test-fc405")

        (self.fw / "src/main.c").write_text("changed after build\n", encoding="utf-8")
        code, payload, _, _ = self.cli([
            "prepare", "--target", "test-fc405", "--firmware", str(self.fw),
            "--json", "--project-root", str(self.root),
        ])
        self.assertEqual(code, 4)
        self.assertFalse(payload["ok"])
        self.assertEqual(payload["error"]["code"], "FW_SOURCE_DIRTY")

    def test_prepare_refuses_to_regenerate_missing_manifest_and_unsafe_firmware(self):
        code, payload, _, _ = self.cli([
            "prepare", "--target", "test-fc405", "--firmware", str(self.fw),
            "--json", "--project-root", str(self.root),
        ])
        self.assertEqual(code, 3)
        self.assertEqual(payload["error"]["code"], "FW_IMAGE_MANIFEST_MISSING")
        code, payload, _, _ = self.cli([
            "manifest", "--target", "test-fc405", "--firmware", "../outside",
            "--json", "--project-root", str(self.root),
        ])
        self.assertEqual(code, 2)
        self.assertEqual(payload["error"]["code"], "FW_PATH_UNSAFE")


if __name__ == "__main__":
    unittest.main(verbosity=2)
