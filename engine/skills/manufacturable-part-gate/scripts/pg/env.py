"""依赖自检：区分"阻断"与"降级"，不猜可用性。"""

from __future__ import annotations

import json
import shutil
import sys

PY_MODULES = {
    "numpy": ("必要", "壁厚射线与几何计算"),
    "scipy": ("可选", "连通分量加速"),
    "trimesh": ("可选", "STEP/GLB/PLY 读取与快速射线"),
    "jsonschema": ("可选", "规格卡 Schema 校验"),
}

BINARIES = {
    "FreeCADCmd": "B-rep/STEP 处理与 TechDraw 出图",
    "ccx": "CalculiX 求解器（FEA）",
    "prusa-slicer": "切片与打印可行性复核",
    "openscad": "参数化CSG备用",
}


def probe():
    modules = {}
    for name, (level, purpose) in PY_MODULES.items():
        try:
            __import__(name)
            modules[name] = {"level": level, "ok": True, "purpose": purpose}
        except Exception as exc:
            modules[name] = {"level": level, "ok": False, "purpose": purpose, "error": str(exc)[:120]}

    binaries = {}
    for name, purpose in BINARIES.items():
        path = shutil.which(name)
        binaries[name] = {"ok": bool(path), "path": path, "purpose": purpose}

    blocking = []
    if sys.version_info < (3, 9):
        blocking.append(f"Python {sys.version.split()[0]} 低于 3.9")
    if not modules["numpy"]["ok"]:
        blocking.append("缺少 numpy（必需）")

    return {
        "python": sys.version.split()[0],
        "executable": sys.executable,
        "platform": sys.platform,
        "modules": modules,
        "binaries": binaries,
        "blocking": blocking,
        "ready": not blocking,
        "degraded": [k for k, v in modules.items() if not v["ok"] and v["level"] == "可选"],
    }


def main():
    result = probe()
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if result["ready"] else 2