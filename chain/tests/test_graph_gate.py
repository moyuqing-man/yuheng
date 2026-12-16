# -*- coding: utf-8 -*-
"""PC-09 图门禁用例：全链读图 pass；删 joint / 删 discipline → 门禁报精确 node_id；文档从图生成。"""
from __future__ import annotations

import copy
import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
for p in (ROOT / "chain", ROOT / "tools", ROOT / "engine" / "skills" / "spec-infer" / "scripts"):
    if str(p) not in sys.path:
        sys.path.insert(0, str(p))
import graph_gate  # noqa: E402
import graph_docs_build  # noqa: E402
import chain_graph_build  # noqa: E402
import render_plan  # noqa: E402

FIX = ROOT / "fixtures" / "graph"
G = FIX / "two_plate_stud_pin.model.graph.json"


def load(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


class GraphGateTest(unittest.TestCase):
    def test_fixture_passes_all_graph_gates(self):
        g = load(G)
        for mode in ("g8", "g9", "g12", "g13"):
            res = graph_gate.gate_graph(mode, g)
            self.assertTrue(res["pass"], f"{mode}: {res['violations'][:4]}")

    def test_delete_joint_reports_node_id(self):
        g = load(G)
        g["joints"] = [j for j in g["joints"] if j["id"] != "J-stud-1"]
        res = graph_gate.gate_graph("g13", g)
        self.assertFalse(res["pass"])
        nodes = {(v["code"], v.get("node_id")) for v in res["violations"]}
        self.assertIn(("TARGET_MISSING", "V-stud-preload"), nodes)
        v = next(v for v in res["violations"] if v.get("node_id") == "V-stud-preload")
        self.assertIn("J-stud-1", v["detail"])

    def test_delete_discipline_reports_node_id(self):
        g = load(G)
        g["disciplines"] = [d for d in g["disciplines"] if d["id"] != "D-structural"]
        spec = load(ROOT / "fixtures" / "whole_first" / "spec_ok.json")
        res = graph_gate.gate_graph("g8", g, spec=spec, domain="bracket")
        self.assertFalse(res["pass"])
        missing = [v for v in res["violations"] if v["code"] == "WHOLE_DISCIPLINE_MISSING"]
        self.assertTrue(missing, res["violations"])
        self.assertEqual(missing[0]["node_id"], "discipline:structural")
        self.assertIn("structural", missing[0]["detail"])

    def test_delete_all_joints_fails_with_joint_missing(self):
        g = load(G)
        g["joints"] = []
        g["verifications"] = [v for v in g["verifications"] if v["target"]["kind"] != "joint"]
        g["deliverable_items"] = [d for d in g["deliverable_items"] if d["ref"] in {p["id"] for p in g["parts"]}]
        res = graph_gate.gate_graph("g13", g)
        self.assertFalse(res["pass"])
        codes = {v["code"] for v in res["violations"]}
        self.assertIn("JOINT_MISSING", codes)

    def test_orphan_part_when_joint_removed(self):
        """删掉所有与 P-up 相连的 joint → G9 报非标件缺连接（node_id=P-up）。"""
        g = load(G)
        g["joints"] = [j for j in g["joints"] if j["a"]["part"] != "P-up" and j["b"]["part"] != "P-up"]
        res = graph_gate.gate_graph("g9", g)
        self.assertFalse(res["pass"])
        orphan = [v for v in res["violations"] if v["code"] == "JOINT_ORPHAN_PART"]
        self.assertTrue(any(v.get("node_id") == "P-up" for v in orphan), orphan)

    def test_graph_doc_generated_from_graph(self):
        g = load(G)
        md = graph_docs_build.render(g)
        self.assertIn("整机与零件图", md)
        self.assertIn("学科评估（L2", md)
        self.assertIn("连接与接口（joints）", md)
        self.assertIn("J-stud-1", md)
        self.assertIn("交付路由（deliverable_items）", md)
        i_whole = md.index("学科评估")
        i_joint = md.index("连接与接口")
        self.assertLess(i_whole, i_joint)

    def test_chain_graph_build_from_gauss_spec_and_split(self):
        spec_p = ROOT / "spec" / "gauss" / "spec.v1.json"
        split_p = ROOT / "work" / "gauss" / "split" / "parts_split.json"
        if not (spec_p.exists() and split_p.exists()):
            self.skipTest("需要 gauss spec/split 产物")
        prof = json.loads((ROOT / "engine/skills/spec-infer/profiles/product-hardware.json")
                          .read_text(encoding="utf-8"))
        print_p = ROOT / "work" / "gauss" / "print" / "print_report.json"
        pr = json.loads(print_p.read_text(encoding="utf-8")) if print_p.exists() else {}
        g = chain_graph_build.build_graph(
            spec=json.loads(spec_p.read_text(encoding="utf-8-sig")),
            split=json.loads(split_p.read_text(encoding="utf-8-sig")),
            profile=prof, domain="coilgun", sku="gauss", name="Gauss-9", print_report=pr)
        self.assertTrue(g["meta"]["migrated"])
        self.assertGreaterEqual(len(g["parts"]), 10)
        self.assertTrue(g["joints"])
        self.assertTrue(g["disciplines"])
        for mode in ("g8", "g9", "g12", "g13"):
            res = graph_gate.gate_graph(mode, g, spec=json.loads(spec_p.read_text(encoding="utf-8-sig")),
                                        profile=prof, domain="coilgun")
            self.assertTrue(res["pass"], f"{mode}: {res['violations'][:5]}")

    def test_legacy_spec_plan_orders_whole_first(self):
        spec = json.loads((ROOT / "fixtures" / "whole_first" / "spec_ok.json").read_text(encoding="utf-8"))
        md = render_plan.render_plan(spec)
        self.assertLess(md.index("### 阶段 L1 整体形态"), md.index("### 阶段 L5 零件"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
