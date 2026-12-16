# -*- coding: utf-8 -*-
"""PC-05 内容一致性用例：干净 Gauss docs 通过；注入 Atlas-4 / 改关键数字必须判 fail。

运行：
  python -m unittest discover -s chain/tests -p "test_*.py" -v
"""
from __future__ import annotations

import shutil
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "chain"))
import content_check  # noqa: E402

GAUSS_DOCS = ROOT / "output" / "gauss-full" / "docs"
GAUSS_SPEC = ROOT / "spec" / "gauss" / "spec.v1.json"
GAUSS_SIM = ROOT / "work" / "gauss" / "sim" / "sim_gauss_report.json"
GAUSS_BOM = GAUSS_DOCS / "BOM.csv"


@unittest.skipUnless(GAUSS_DOCS.is_dir(), "需要先产出 output/gauss-full/docs")
class ContentCheckTest(unittest.TestCase):
    def _run(self, docs: Path) -> dict:
        return content_check.check_content(
            sku="gauss",
            docs=docs,
            rules_path=ROOT / "config" / "content_rules.json",
            spec_path=GAUSS_SPEC if GAUSS_SPEC.exists() else None,
            bom_path=(docs / "BOM.csv") if (docs / "BOM.csv").exists() else None,
            sim_path=GAUSS_SIM if GAUSS_SIM.exists() else None,
        )

    def test_clean_gauss_docs_pass(self):
        res = self._run(GAUSS_DOCS)
        self.assertTrue(res["pass"], msg=f"violations={res['violations'][:5]}")
        self.assertEqual(res["summary"]["banned_hits"], 0)
        self.assertEqual(res["summary"]["numbers_pass"], res["summary"]["numbers_checked"])
        chk = {c["id"]: c for c in res["checks"]}
        self.assertTrue(chk["banned"]["pass"])
        self.assertTrue(chk["numbers"]["pass"])
        self.assertTrue(chk["whitelist"]["pass"])

    def test_inject_atlas4_into_tutorial_fails(self):
        """故意把 Atlas-4 塞进 Gauss 教程副本 → 必须判 fail（保留用例）。"""
        with tempfile.TemporaryDirectory() as td:
            tmp_docs = Path(td) / "docs"
            shutil.copytree(GAUSS_DOCS, tmp_docs)
            tut = tmp_docs / "TUTORIAL.md"
            tut.write_text("# Atlas-4 装配与调试教学（v1）\n\n" + tut.read_text(encoding="utf-8"),
                           encoding="utf-8")
            res = self._run(tmp_docs)
            self.assertFalse(res["pass"])
            banned = [v for v in res["violations"] if v.get("code") == "CONTENT_BANNED_WORD"]
            self.assertTrue(any(v.get("word") == "Atlas-4" for v in banned), banned)
            self.assertTrue(any(v.get("file") == "TUTORIAL.md" for v in banned), banned)

    def test_inject_flying_control_word_fails(self):
        with tempfile.TemporaryDirectory() as td:
            tmp_docs = Path(td) / "docs"
            shutil.copytree(GAUSS_DOCS, tmp_docs)
            p = tmp_docs / "FEEDBACK_PLAN.md"
            p.write_text(p.read_text(encoding="utf-8") + "\n- 客观监测（飞控日志）\n", encoding="utf-8")
            res = self._run(tmp_docs)
            self.assertFalse(res["pass"])
            words = {v.get("word") for v in res["violations"] if v.get("code") == "CONTENT_BANNED_WORD"}
            self.assertIn("飞控", words)

    def test_number_mismatch_detected(self):
        """把教程里的总储能改错 → NUMBER_MISMATCH，而不是只看词表。"""
        with tempfile.TemporaryDirectory() as td:
            tmp_docs = Path(td) / "docs"
            shutil.copytree(GAUSS_DOCS, tmp_docs)
            tut = tmp_docs / "TUTORIAL.md"
            txt = tut.read_text(encoding="utf-8")
            self.assertIn("总储能 285.5 J", txt)
            tut.write_text(txt.replace("总储能 285.5 J", "总储能 999.9 J", 1), encoding="utf-8")
            res = self._run(tmp_docs)
            self.assertFalse(res["pass"])
            mism = [v for v in res["violations"] if v.get("code") == "CONTENT_NUMBER_MISMATCH"]
            self.assertTrue(mism, res["violations"][:8])
            self.assertEqual(mism[0]["expected"], 285.5)
            self.assertEqual(mism[0]["actual"], 999.9)

    def test_generic_sku_fallback(self):
        """未登记 sku 走 default 规则：只要求有教程与产品名，不误报禁词。"""
        with tempfile.TemporaryDirectory() as td:
            d = Path(td) / "docs"
            d.mkdir()
            (d / "TUTORIAL.md").write_text("# Demo 教学\n\n## 1 装配\n\n判据：能装。\n", encoding="utf-8")
            res = content_check.check_content(sku="unknown-sku", docs=d,
                                              rules_path=ROOT / "config" / "content_rules.json")
            self.assertTrue(res["pass"], res["violations"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
