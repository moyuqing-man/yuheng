# -*- coding: utf-8 -*-
"""PC-12 / PC-23 端到端产物验收：bike-hook（文字许愿）与 enclosure（第二品类）各 6 个 zip + chain_report。"""
from __future__ import annotations

import json
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


class E2EOutputsTest(unittest.TestCase):
    def _check(self, out_rel: str, asset: str, expect_category: str | None = None):
        out = ROOT / out_rel
        rep_p = out / "chain_report.json"
        if not rep_p.is_file():
            self.skipTest(f"先运行端到端脚本生成 {out_rel}")
        rep = json.loads(rep_p.read_text(encoding="utf-8"))
        self.assertTrue(rep.get("pass"), msg=f"{out_rel} chain_report not pass: {rep.get('steps')}")
        if expect_category:
            self.assertEqual(rep.get("category"), expect_category)
        pack = rep["steps"]["pack"]
        self.assertTrue(pack.get("pass"))
        zips = pack.get("zips") or []
        self.assertEqual(len(zips), 5)
        for z in zips:
            self.assertTrue((ROOT / "deliverables" / asset / z["zip"]).is_file(), z)
        self.assertTrue((ROOT / pack["zip"]).is_file(), pack["zip"])
        self.assertTrue(pack.get("total_zip_exists"))
        self.assertTrue(pack.get("bom_check_pass"))
        # graph / whole-first / gates / validation bench 文件齐全
        for f in ("model.graph.json", "input_quality.json", "graph_validation.json",
                  "whole_first.json", "graph_gates.json", "validation_bench.json", "brief.md"):
            self.assertTrue((out / f).is_file(), f"{out_rel} 缺 {f}")
        return rep

    def test_bike_hook_text_e2e(self):
        rep = self._check("output/e2e_bike-hook", "bike-hook")
        self.assertEqual(rep["steps"]["intake"]["g0_status"], "degraded")  # 缺尺寸 → assumed 非空
        self.assertGreater(rep["steps"]["intake"]["assumed_count"], 0)
        self.assertTrue(rep["steps"]["whole_first"]["pass"])
        self.assertTrue(rep["steps"]["assembly_static"]["pass"])
        self.assertGreaterEqual(rep["steps"]["assembly_static"]["checks"], 2)
        # 装配静力学确实从图中 joints/fastener 算出来
        graph = json.loads((ROOT / "output/e2e_bike-hook/model.graph.json").read_text(encoding="utf-8"))
        st = json.loads((ROOT / "output/e2e_bike-hook/assembly_static.json").read_text(encoding="utf-8"))
        joint_ids = {j["id"] for j in graph["joints"]}
        refs = {c.get("joint_id") for c in st["checks"] if c.get("joint_id")}
        self.assertTrue(refs.issubset(joint_ids), (refs, joint_ids))
        self.assertTrue(refs, "至少一条检查要挂在 joint 上")
        for c in st["checks"]:
            self.assertIn("formula", c)
            self.assertIn("assumptions", c)

    def test_second_category_enclosure_e2e(self):
        rep = self._check("output/e2e_enclosure", "enclosure-demo", expect_category="enclosure")
        self.assertEqual(rep["steps"]["intake"]["category"], "enclosure")
        self.assertTrue(rep["steps"]["whole_first"]["pass"])
        self.assertEqual(rep["steps"]["whole_first"]["required"],
                         ["structural", "thermal", "safety"])
        self.assertEqual(rep["steps"]["graph_validation"]["parts"], 3)


if __name__ == "__main__":
    unittest.main(verbosity=2)
