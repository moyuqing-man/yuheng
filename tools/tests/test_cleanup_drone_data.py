# -*- coding: utf-8 -*-
"""tools/cleanup_drone_data.py 的安全清理测试（仅使用临时 fixture，不触碰真实仓库）。"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import cleanup_drone_data as cleanup  # noqa: E402


def write(path: Path, data: bytes | str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(data, str):
        data = data.encode("utf-8")
    path.write_bytes(data)


def make_symlink(target: Path, link: Path, *, directory: bool = True) -> bool:
    """尽量创建符号链接或 Windows 目录联接；环境不支持时返回 False。"""
    try:
        os.symlink(target, link, target_is_directory=directory)
        return True
    except (OSError, NotImplementedError):
        pass
    if os.name == "nt" and directory:
        try:
            proc = subprocess.run(
                ["cmd", "/c", "mklink", "/J", str(link), str(target)],
                capture_output=True,
            )
        except OSError:
            return False
        if proc.returncode == 0 and os.path.lexists(link):
            return True
    return False


class CleanupDroneDataTest(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory()
        self.root = Path(self._td.name) / "repo"
        self.root.mkdir(parents=True)
        self.outside = Path(self._td.name) / "outside"
        self.outside.mkdir(parents=True)
        write(self.outside / "keep.txt", "outside-must-survive")

    def tearDown(self) -> None:
        self._td.cleanup()

    def seed_app(self) -> None:
        write(self.root / "fixtures/demo/deliverables/drone-product/chain_report.json", '{"pass": true}')
        write(self.root / "fixtures/demo/deliverables/drone3d/asset.json", '{"name": "d3"}')
        write(self.root / "fixtures/demo/output/drone-full/docs/sim/bench_report.json", '{"pass": true}')
        write(self.root / "fixtures/graph/drone3d.model.graph.json", '{"schema_version": "model.graph@1"}')
        write(self.root / "deliverables/drone-chain/project.json", '{"name": "dc"}')
        write(self.root / "deliverables/drone-product/chain_report.json", '{"pass": false}')
        write(self.root / "deliverables/drone3d/asset.json", '{"name": "drone"}')
        write(self.root / "output/drone/docs/readme.md", "drone output")
        write(self.root / "output/drone-full/docs/sim/bench_report.json", '{"pass": true}')
        write(self.root / "runs/drone/chain/chain_report.json", '{"pass": true}')
        # 非目标数据必须保留
        write(self.root / "deliverables/bike-hook/asset.json", '{"name": "bike-hook"}')
        write(self.root / "output/person/docs/sim/bench_report.json", '{"pass": true}')
        write(self.root / "fixtures/demo/deliverables/bike-hook/asset.json", '{"name": "bike-hook"}')

    def test_dry_run_writes_manifest_without_deleting(self) -> None:
        self.seed_app()
        rc = cleanup.main(["--root", str(self.root), "--scope", "app", "--dry-run"])
        self.assertEqual(rc, 0)
        self.assertTrue((self.root / "deliverables/drone3d/asset.json").is_file())
        self.assertTrue((self.root / "runs/drone/chain/chain_report.json").is_file())
        manifest_path = self.root / "runs/cleanup-backup/manifest-dryrun.json"
        self.assertTrue(manifest_path.is_file())
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertTrue(manifest["dry_run"])
        paths = {it["path"] for it in manifest["items"]}
        self.assertIn("deliverables/drone3d", paths)
        self.assertIn("runs/drone", paths)
        self.assertNotIn("deliverables/bike-hook", paths)
        self.assertNotIn("output/person", paths)
        self.assertTrue(all(it["result"] == "dry_run" for it in manifest["items"] if it["result"] != "missing"))
        self.assertFalse((self.root / "runs/cleanup-backup/files").exists())
        self.assertTrue(manifest_path.with_suffix(".csv").is_file())

    def test_apply_backs_up_sha_and_can_restore(self) -> None:
        self.seed_app()
        target = self.root / "deliverables/drone3d/asset.json"
        original = target.read_bytes()
        rc = cleanup.main([
            "--root", str(self.root), "--scope", "app", "--apply",
            "--backup", "runs/cleanup-backup",
        ])
        self.assertEqual(rc, 0)
        self.assertFalse((self.root / "deliverables/drone3d").exists())
        self.assertFalse((self.root / "runs/drone").exists())
        self.assertTrue((self.root / "deliverables/bike-hook/asset.json").is_file())

        manifest_path = self.root / "runs/cleanup-backup/manifest.json"
        self.assertTrue(manifest_path.is_file())
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertFalse(manifest["dry_run"])
        entry = next(it for it in manifest["items"] if it["path"] == "deliverables/drone3d")
        self.assertEqual(entry["result"], "deleted")
        self.assertTrue(entry["backup_path"].startswith("files/deliverables/drone3d"))
        f = next(x for x in entry["files"] if x["path"] == "deliverables/drone3d/asset.json")
        self.assertEqual(f["sha256"], hashlib.sha256(original).hexdigest())
        backed = self.root / "runs/cleanup-backup" / f["backup_path"]
        self.assertEqual(backed.read_bytes(), original)

        rc = cleanup.main([
            "--root", str(self.root), "--restore", "runs/cleanup-backup/manifest.json",
        ])
        self.assertEqual(rc, 0)
        self.assertEqual(target.read_bytes(), original)
        self.assertTrue((self.root / "runs/drone/chain/chain_report.json").is_file())

    def test_path_traversal_and_outside_root_rejected(self) -> None:
        for bad in ("../outside", "deliverables/../../outside", "/etc/passwd", "C:/Windows/win.ini"):
            with self.subTest(bad=bad):
                with self.assertRaises(cleanup.CleanupError):
                    cleanup.normalize_rel(bad)
        with self.assertRaises(cleanup.CleanupError):
            cleanup.resolve_candidate(self.root.resolve(), "../outside")
        # 备份目录逃出仓库根必须拒绝，且不能创建外部目录
        rc = cleanup.main([
            "--root", str(self.root), "--scope", "app", "--apply",
            "--backup", "../outside-backup",
        ])
        self.assertEqual(rc, 2)
        self.assertFalse((self.root.parent / "outside-backup").exists())

    def test_symlink_candidate_is_skipped(self) -> None:
        target = self.outside / "precious"
        write(target / "asset.json", '{"name": "outside"}')
        link = self.root / "deliverables/drone3d"
        link.parent.mkdir(parents=True, exist_ok=True)
        if not make_symlink(target, link, directory=True):
            self.skipTest("当前环境无法创建符号链接/目录联接")
        rc = cleanup.main([
            "--root", str(self.root), "--scope", "app", "--apply",
            "--backup", "runs/cleanup-backup",
        ])
        self.assertEqual(rc, 0)
        self.assertTrue((target / "asset.json").is_file())
        self.assertTrue(cleanup.is_link(link))
        manifest = json.loads((self.root / "runs/cleanup-backup/manifest.json").read_text(encoding="utf-8"))
        entry = next(it for it in manifest["items"] if it["path"] == "deliverables/drone3d")
        self.assertEqual(entry["result"], "skipped")
        self.assertIn("链接", entry["error"])

    def test_plugin_and_archive_names_are_not_deleted(self) -> None:
        protected = [
            "deliverables/yuheng_drone",
            "deliverables/yuheng-drone",
            "yuheng-drone.exe",
            "docs/archive/drone-product/chain_report.json",
            "labs/mvbuild/out/drone_yuheng_drone",
        ]
        for rel in protected:
            write(self.root / rel, "protected")
        write(self.root / "deliverables/drone3d/asset.json", "{}")
        with self.assertRaises(cleanup.CleanupError):
            cleanup.normalize_rel("deliverables/yuheng_drone")
        with self.assertRaises(cleanup.CleanupError):
            cleanup.normalize_rel("docs/archive/drone-product")

        rc = cleanup.main([
            "--root", str(self.root), "--scope", "all-generated",
            "--include-work", "--include-promotion", "--apply",
            "--backup", "runs/cleanup-backup",
        ])
        self.assertEqual(rc, 1)  # forbidden glob match reported as error
        for rel in protected:
            self.assertTrue((self.root / rel).exists(), rel)
        self.assertFalse((self.root / "deliverables/drone3d").exists())

    def test_promotion_not_deleted_by_default(self) -> None:
        self.seed_app()
        promo = self.root / "promo/assets/drone_photo.jpg"
        vibe = self.root / "vibemotion/assets/drone_iso.png"
        write(promo, "promo")
        write(vibe, "vibe")
        rc = cleanup.main([
            "--root", str(self.root), "--scope", "all-generated",
            "--include-work", "--apply", "--backup", "runs/cleanup-backup",
        ])
        self.assertEqual(rc, 0)
        self.assertTrue(promo.is_file())
        self.assertTrue(vibe.is_file())
        manifest = json.loads((self.root / "runs/cleanup-backup/manifest.json").read_text(encoding="utf-8"))
        paths = {it["path"] for it in manifest["items"]}
        self.assertNotIn("promo/assets/drone_photo.jpg", paths)
        self.assertNotIn("vibemotion/assets/drone_iso.png", paths)

        # 显式确认后才纳入；dry-run 仍不删除
        rc = cleanup.main([
            "--root", str(self.root), "--scope", "all-generated",
            "--include-promotion", "--dry-run",
            "--backup", "runs/cleanup-backup",
        ])
        self.assertEqual(rc, 0)
        manifest = json.loads((self.root / "runs/cleanup-backup/manifest-dryrun.json").read_text(encoding="utf-8"))
        paths = {it["path"] for it in manifest["items"] if it["result"] == "dry_run"}
        self.assertIn("promo/assets/drone_photo.jpg", paths)
        self.assertIn("vibemotion/assets/drone_iso.png", paths)
        self.assertTrue(promo.is_file())

    def test_include_work_behavior(self) -> None:
        self.seed_app()
        write(self.root / "work/_prev/drone3d_20261214/asset.json", "{}")
        write(self.root / "work/_prev/other/keep.txt", "keep")
        write(self.root / "labs/mvbuild/out/drone/out.txt", "drone")
        write(self.root / "labs/mvbuild/out/drone_loose/out.txt", "loose")
        write(self.root / "labs/mvbuild/out/other/keep.txt", "keep")

        # 默认 app 不碰 work/labs
        rc = cleanup.main(["--root", str(self.root), "--scope", "app", "--dry-run"])
        self.assertEqual(rc, 0)
        manifest = json.loads((self.root / "runs/cleanup-backup/manifest-dryrun.json").read_text(encoding="utf-8"))
        paths = {it["path"] for it in manifest["items"]}
        self.assertNotIn("work/_prev/drone3d_20261214", paths)
        self.assertNotIn("labs/mvbuild/out/drone", paths)
        self.assertTrue((self.root / "work/_prev/drone3d_20261214/asset.json").is_file())

        # --include-work 纳入并清理
        rc = cleanup.main([
            "--root", str(self.root), "--scope", "app", "--include-work",
            "--apply", "--backup", "runs/cleanup-backup",
        ])
        self.assertEqual(rc, 0)
        self.assertFalse((self.root / "work/_prev/drone3d_20261214").exists())
        self.assertFalse((self.root / "labs/mvbuild/out/drone").exists())
        self.assertFalse((self.root / "labs/mvbuild/out/drone_loose").exists())
        self.assertTrue((self.root / "work/_prev/other/keep.txt").is_file())
        self.assertTrue((self.root / "labs/mvbuild/out/other/keep.txt").is_file())

    def test_database_or_writing_files_are_skipped(self) -> None:
        write(self.root / "deliverables/drone-product/chain_report.json", "{}")
        write(self.root / "deliverables/drone-product/runs.db", "sqlite")
        write(self.root / "output/drone-full/state.lock", "busy")
        rc = cleanup.main([
            "--root", str(self.root), "--scope", "app", "--apply",
            "--backup", "runs/cleanup-backup",
        ])
        self.assertEqual(rc, 0)
        self.assertTrue((self.root / "deliverables/drone-product/runs.db").is_file())
        self.assertTrue((self.root / "output/drone-full/state.lock").is_file())
        manifest = json.loads((self.root / "runs/cleanup-backup/manifest.json").read_text(encoding="utf-8"))
        by_path = {it["path"]: it for it in manifest["items"]}
        self.assertEqual(by_path["deliverables/drone-product"]["result"], "skipped")
        self.assertIn("数据库", by_path["deliverables/drone-product"]["error"])
        self.assertEqual(by_path["output/drone-full"]["result"], "skipped")
        self.assertIn("写入", by_path["output/drone-full"]["error"])

    def test_artifact_lock_json_is_not_treated_as_active_writing(self) -> None:
        write(self.root / "output/drone-full/spec/spec.lock",
              json.dumps({"lock_version": "1.0", "versions": [{"tag": "v1"}]}))
        write(self.root / "output/drone-full/spec/spec.v1.json", "{}")
        rc = cleanup.main([
            "--root", str(self.root), "--scope", "app", "--apply",
            "--backup", "runs/cleanup-backup",
        ])
        self.assertEqual(rc, 0)
        self.assertFalse((self.root / "output/drone-full").exists())
        manifest = json.loads((self.root / "runs/cleanup-backup/manifest.json").read_text(encoding="utf-8"))
        entry = next(it for it in manifest["items"] if it["path"] == "output/drone-full")
        self.assertEqual(entry["result"], "deleted")

    def test_root_rejects_filesystem_root(self) -> None:
        drive_root = Path(Path.cwd().anchor)
        with self.assertRaises(cleanup.CleanupError):
            cleanup.check_root(drive_root)


if __name__ == "__main__":
    unittest.main()
