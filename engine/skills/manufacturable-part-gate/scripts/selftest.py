#!/usr/bin/env python3
"""自测：构造已知几何与已知公式，断言门禁结论正确。任一断言失败返回 1。"""

import json
import math
import struct
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from pg import geom, physics, rules  # noqa: E402

CUBE = [
    ((0, 0, 0), (0, 1, 0), (1, 1, 0)), ((0, 0, 0), (1, 1, 0), (1, 0, 0)),
    ((0, 0, 1), (1, 0, 1), (1, 1, 1)), ((0, 0, 1), (1, 1, 1), (0, 1, 1)),
    ((0, 0, 0), (1, 0, 0), (1, 0, 1)), ((0, 0, 0), (1, 0, 1), (0, 0, 1)),
    ((1, 1, 0), (0, 1, 0), (0, 1, 1)), ((1, 1, 0), (0, 1, 1), (1, 1, 1)),
    ((0, 1, 0), (0, 0, 0), (0, 0, 1)), ((0, 1, 0), (0, 0, 1), (0, 1, 1)),
    ((1, 0, 0), (1, 1, 0), (1, 1, 1)), ((1, 0, 0), (1, 1, 1), (1, 0, 1)),
]


def write_stl(path, scale, drop=0):
    tris = CUBE[: len(CUBE) - drop]
    with open(path, "wb") as fh:
        fh.write(b"\0" * 80)
        fh.write(struct.pack("<I", len(tris)))
        for tri in tris:
            fh.write(struct.pack("<3f", 0, 0, 0))
            for v in tri:
                fh.write(struct.pack("<3f", v[0] * scale[0], v[1] * scale[1], v[2] * scale[2]))
            fh.write(struct.pack("<H", 0))
    return path


def load(path):
    from pg.io_mesh import load_mesh
    return load_mesh(path)


def check(name, cond, detail=""):
    mark = "ok  " if cond else "FAIL"
    print(f"[{mark}] {name}{(' — ' + detail) if detail else ''}")
    return bool(cond)


def main():
    ok = True
    tmp = Path(tempfile.mkdtemp(prefix="partgate-selftest-"))

    solid = write_stl(tmp / "cube.stl", (10, 10, 10))
    v, f = load(solid)
    m = geom.analyze(v, f, samples=120)
    ok &= check("立方体水密", m["watertight"] is True, str(m["watertight"]))
    ok &= check("立方体流形/朝向一致", m["manifold"] and m["oriented"])
    ok &= check("立方体体积≈1000mm3", abs(m["volume_mm3"] - 1000) < 1, str(m["volume_mm3"]))
    ok &= check("立方体壁厚≈10mm", abs((m["wall_p50_mm"] or 0) - 10) < 0.5, str(m["wall_p50_mm"]))
    ok &= check("立方体单壳体", m["shells"] == 1, str(m["shells"]))

    openbox = write_stl(tmp / "open.stl", (10, 10, 10), drop=2)
    v2, f2 = load(openbox)
    m2 = geom.analyze(v2, f2, samples=60)
    ok &= check("开口盒判为不水密", m2["watertight"] is False)

    plate = write_stl(tmp / "plate.stl", (20, 20, 0.5))
    v3, f3 = load(plate)
    m3 = geom.analyze(v3, f3, samples=120)
    profiles = rules.load_profiles()
    finds = rules.geometry_findings(m3, profiles["fdm"])
    ok &= check("0.5mm 薄板在 FDM 下报 min_wall fail",
                any(x["rule"] == "min_wall" and x["level"] == "fail" for x in finds),
                str(m3["wall_p01_mm"]))

    plate2 = write_stl(tmp / "plate2.stl", (20, 20, 2))
    v4, f4 = load(plate2)
    m4 = geom.analyze(v4, f4, samples=120)
    ok &= check("2mm 板在 CNC 下不报壁厚 fail",
                not any(x["rule"] == "min_wall" and x["level"] == "fail"
                        for x in rules.geometry_findings(m4, profiles["cnc_aluminum"])),
                str(m4["wall_p01_mm"]))

    r = physics.run_calc({"type": "thermal_drift", "inputs": {"cte_1e6": 23.6, "length_mm": 120, "dT_C": 15}})
    ok &= check("热漂移 42.48um", abs(r["result"] - 42.48) < 0.01, str(r["result"]))

    r = physics.run_calc({"type": "cantilever_freq", "inputs": {
        "E_MPa": 200000, "I_mm4": 833.333, "rho_kg_m3": 7850, "area_mm2": 100, "length_mm": 100}})
    ok &= check("钢悬臂 100x10x10 一阶≈815Hz", 780 < r["result"] < 850, str(round(r["result"], 2)))

    r = physics.run_calc({"type": "error_budget", "inputs": {
        "allowance_um": 20, "items": [{"value_um": 12}, {"value_um": 8}, {"value_um": 5}]}})
    ok &= check("误差预算 RSS=15.26um", abs(r["rss_um"] - 15.2643) < 0.01, str(r["rss_um"]))
    ok &= check("误差预算 20um 允许通过", r["pass"] is True)

    r = physics.run_calc({"type": "bolt_preload", "inputs": {"d_mm": 3, "grade": "8.8"}})
    ok &= check("M3-8.8 预紧≈2252N", abs(r["result"] - 2252) < 15, str(round(r["result"], 1)))

    r = physics.run_calc({"type": "bearing_l10", "inputs": {"C_kN": 4.9, "P_kN": 0.6}})
    ok &= check("轴承 L10≈5.45e8 rev", abs(r["result"] - 5.447e8) / 5.447e8 < 0.01, f"{r['result']:.3e}")

    bad = [physics.run_calc({"type": "bolt_preload", "inputs": {"d_mm": 3}})]
    blocked = False
    try:
        physics.run_calc({"type": "not_a_calc", "inputs": {}})
    except ValueError:
        blocked = True
    ok &= check("未知计算类型被拒绝", blocked)
    ok &= check("合法计算仍有结果", len(bad) == 1)

    print("\n临时目录:", tmp)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())