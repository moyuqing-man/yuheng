# -*- coding: utf-8 -*-
"""PC-08 整体先行门禁用例：合规 spec pass / 无整机评估直接给零件 fail / PLAN 顺序输出。"""
from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "chain"))
sys.path.insert(0, str(ROOT / "engine" / "skills" / "spec-infer" / "scripts"))
import whole_first_check  # noqa: E402
import lib_spec  # noqa: E402
import render_plan  # noqa: E402

FIX = ROOT / "fixtures" / "whole_first"


def load(name: str) -> dict:
    return json.loads((FIX / name).read_text(encoding="utf-8"))


class WholeFirstTest(unittest.TestCase):
    def test_compliant_spec_passes(self):
        res = whole_first_check.check_whole_first(load("spec_ok.json"), domain="bracket")
        self.assertTrue(res["pass"], res["violations"])
        self.assertFalse(res["migrated"])
        self.assertEqual(res["missing_disciplines"], [])
        self.assertEqual(res["stats"]["covered"], 3)

    def test_spec_schema_accepts_phase_and_discipline(self):
        prof = json.loads((ROOT / "engine/skills/spec-infer/profiles/product-hardware.json")
                          .read_text(encoding="utf-8"))
        res = lib_spec.validate_spec(load("spec_ok.json"), profile=prof)
        self.assertTrue(res["pass"], res["errors"])
        self.assertEqual(res["stats"]["phases"]["whole"], 4)
        self.assertEqual(res["stats"]["disciplines"], 3)

    def test_part_without_whole_fails_with_missing_disciplines_and_order(self):
        res = whole_first_check.check_whole_first(load("spec_bad.json"), domain="bracket")
        self.assertFalse(res["pass"])
        codes = {v["code"] for v in res["violations"]}
        self.assertIn("WHOLE_MISSING", codes)
        self.assertIn("WHOLE_LAYOUT_MISSING", codes)
        self.assertIn("WHOLE_ORDER_VIOLATION", codes)
        self.assertIn("WHOLE_DISCIPLINE_MISSING", codes)
        self.assertEqual(set(res["missing_disciplines"]), {"structural", "stability", "safety"})
        order = [v for v in res["violations"] if v["code"] == "WHOLE_ORDER_VIOLATION"]
        self.assertTrue(any(v.get("node_id") == "PRT-01" for v in order), order)
        disc_ids = {v.get("node_id") for v in res["violations"]
                    if v["code"] == "WHOLE_DISCIPLINE_MISSING"}
        self.assertEqual(disc_ids, {"discipline:structural", "discipline:stability",
                                    "discipline:safety"})

    def test_missing_one_required_discipline(self):
        spec = load("spec_ok.json")
        spec["nodes"] = [n for n in spec["nodes"] if n["id"] != "STA-01"]
        spec["acceptance"] = [a for a in spec["acceptance"] if a["id"] != "AC-02"]
        res = whole_first_check.check_whole_first(spec, domain="bracket")
        self.assertFalse(res["pass"])
        self.assertEqual(res["missing_disciplines"], ["stability"])
        v = [x for x in res["violations"] if x["code"] == "WHOLE_DISCIPLINE_MISSING"]
        self.assertEqual(v[0]["node_id"], "discipline:stability")

    def test_discipline_missing_threshold_fails(self):
        spec = load("spec_ok.json")
        for n in spec["nodes"]:
            if n["id"] == "STR-01":
                n["discipline"].pop("threshold")
        res = whole_first_check.check_whole_first(spec, domain="bracket")
        self.assertFalse(res["pass"])
        v = [x for x in res["violations"] if x["code"] == "WHOLE_DISCIPLINE_INCOMPLETE"]
        self.assertEqual(v[0]["node_id"], "STR-01")
        self.assertEqual(res["missing_disciplines"], ["structural"])

    def test_plan_doc_orders_whole_to_part(self):
        md = render_plan.render_plan(load("spec_ok.json"))
        i_whole = md.index("L1 整体形态 / 整体评估（whole）")
        i_layout = md.index("L3 总布局（layout）")
        i_part = md.index("L5 零件（part）")
        self.assertLess(i_whole, i_layout)
        self.assertLess(i_layout, i_part)
        self.assertIn("整体先行顺序", md)
        self.assertIn("safety_factor", md)

    def test_legacy_spec_migrates(self):
        for path, domain in ((ROOT / "spec/gauss/spec.v1.json", "coilgun"),
                             (ROOT / "spec/atlas4/spec.v1.json", "rotorcraft"),
                             (ROOT / "spec/luma/spec.v1.json", "handheld")):
            if not path.exists():
                continue
            spec = json.loads(path.read_text(encoding="utf-8-sig"))
            res = whole_first_check.check_whole_first(spec, domain=domain)
            self.assertTrue(res["pass"], f"{path.name}/{domain}: {res['violations'][:4]}")
            self.assertTrue(res["migrated"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
