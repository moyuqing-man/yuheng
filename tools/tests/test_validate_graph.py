# -*- coding: utf-8 -*-
"""PC-07 校验器单测：覆盖缺 joint / 缺 discipline / 未路由 part / 端点缺失 / phase 顺序等主要分支。

运行：
  python -m unittest discover -s tools/tests -p "test_*.py" -v
"""
from __future__ import annotations

import copy
import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import validate_graph  # noqa: E402

FIXTURES = ROOT / "fixtures" / "graph"


def load(name: str) -> dict:
    return json.loads((FIXTURES / name).read_text(encoding="utf-8"))


def codes(result: dict) -> set[str]:
    return {e["code"] for e in result["errors"]}


class ValidateGraphTest(unittest.TestCase):
    def test_fixtures_pass(self):
        for name in ("two_plate_stud_pin.model.graph.json",
                     "bike-hook.model.graph.json",
                     "drone3d.model.graph.json"):
            res = validate_graph.validate_graph(load(name))
            self.assertTrue(res["pass"], msg=f"{name}: {res['errors'][:5]}")

    def test_missing_joint_all_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["joints"] = []
        g["verifications"] = [v for v in g["verifications"]
                              if v["target"]["kind"] != "joint"]
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("JOINT_MISSING", codes(res))
        self.assertEqual(res["errors"][0].get("node_id"), "joints")

    def test_remove_one_joint_reports_node_id(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["joints"] = [j for j in g["joints"] if j["id"] != "J-stud-1"]
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("TARGET_MISSING", codes(res))
        e = next(x for x in res["errors"] if x["code"] == "TARGET_MISSING")
        self.assertEqual(e["node_id"], "V-stud-preload")

    def test_missing_discipline_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["disciplines"] = []
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("DISCIPLINE_MISSING", codes(res))

    def test_missing_whole_discipline_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        for d in g["disciplines"]:
            d["phase"] = "layout"
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("WHOLE_DISCIPLINE_MISSING", codes(res))

    def test_unrouted_part_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["deliverable_items"] = [d for d in g["deliverable_items"] if d["ref"] != "P-up"]
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        e = next(x for x in res["errors"] if x["code"] == "UNROUTED_PART")
        self.assertEqual(e["node_id"], "P-up")

    def test_joint_endpoint_missing_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["joints"][0]["a"]["part"] = "P-ghost"
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        e = next(x for x in res["errors"] if x["code"] == "JOINT_ENDPOINT_MISSING")
        self.assertEqual(e["node_id"], g["joints"][0]["id"])

    def test_fastener_ref_missing_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["joints"][0]["fastener_ref"] = "NO-SUCH-FASTENER"
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("FASTENER_MISSING", codes(res))

    def test_phase_order_violation_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        for m in g["modules"]:
            if m["id"] == "MOD-layout":
                m["depends_on"] = []
                m["parent"] = None
            if m["id"] == "MOD-parts":
                m["parent"] = None
                m["depends_on"] = []
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("PHASE_ORDER", codes(res))
        self.assertTrue(any(e.get("node_id") == "MOD-layout"
                            for e in res["errors"] if e["code"] == "PHASE_ORDER"))

    def test_phase_order_reversed_dependency_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        for m in g["modules"]:
            if m["id"] == "MOD-layout":
                m["depends_on"] = ["MOD-parts"]
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertTrue(any(e["code"] == "PHASE_ORDER" for e in res["errors"]))

    def test_duplicate_id_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["parts"][1]["id"] = g["parts"][0]["id"]
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("DUPLICATE_ID", codes(res))

    def test_c_package_requires_reason_and_alternative(self):
        g = load("bike-hook.model.graph.json")
        item = next(d for d in g["deliverable_items"] if d["package"] == "C_其他件")
        self.assertIn("reason", item)
        item.pop("reason", None)
        item.pop("alternative", None)
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("C_REASON_MISSING", codes(res))
        self.assertIn("C_ALTERNATIVE_MISSING", codes(res))

    def test_schema_version_and_enum_errors(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["schema_version"] = "model.graph@0"
        g["parts"][0]["role"] = "乱写"
        g["disciplines"][0]["truth_level"] = "guess"
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("SCHEMA_VERSION_INVALID", codes(res))
        self.assertIn("PART_ROLE_INVALID", codes(res))
        self.assertIn("TRUTH_LEVEL_INVALID", codes(res))

    def test_bad_bbox_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["parts"][0]["bbox"] = [1, 2]
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("BBOX_INVALID", codes(res))

    def test_target_missing_part_and_joint(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["loadcases"][0]["target"] = {"kind": "part", "id": "ghost"}
        g["verifications"][1]["target"] = {"kind": "joint", "id": "ghost-joint"}
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("TARGET_MISSING", codes(res))

    def test_bom_line_validation(self):
        g = load("two_plate_stud_pin.model.graph.json")
        g["bom_lines"] = [
            {"ref": "P-stud-1", "qty": 1, "quote_status": "estimated",
             "price_source": "参考价（未询价）", "price_updated_at": "2026-12-16", "unit_price": 0.3},
            {"ref": "P-pin-1", "qty": 1, "quote_status": "quoted",
             "price_source": "供应商报价", "price_updated_at": "2026-12-16", "unit_price": None},
        ]
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("BOM_LINE_QUOTED_PRICE_MISSING", codes(res))

    def test_module_cycle_fails(self):
        g = load("two_plate_stud_pin.model.graph.json")
        for m in g["modules"]:
            if m["id"] == "MOD-whole":
                m["depends_on"] = ["MOD-layout"]
        res = validate_graph.validate_graph(g)
        self.assertFalse(res["pass"])
        self.assertIn("MODULE_CYCLE", codes(res))


if __name__ == "__main__":
    unittest.main(verbosity=2)
