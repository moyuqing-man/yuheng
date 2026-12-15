#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""E2 · 锁版本环境自检。

做三件事，全部只读：
1. 核对当前解释器版本与「链上包」的实际版本（对照 chain/requirements.lock）；
2. 探测外部工具（kicad-cli / Blender / ffmpeg）与可用的 Python 解释器；
3. 把结论写成一份机器可读 JSON + 人读表格，`--strict` 在核心依赖缺失时返回非 0。

为什么要有它：本机默认 `python` 3.14 没有 cv2，线稿链必须 `py -3.11`；
只写一句“请用 3.11”不算锁定，必须能一条命令验明。

用法：
  py -3.11 chain/env_lock.py --out work/atlas4/env_selfcheck.json
  py -3.11 chain/env_lock.py --strict
  python chain/env_lock.py --skip-import     # 只读版本，不 import（默认 python 也能跑）
"""

from __future__ import annotations

import argparse
import importlib
import importlib.metadata as md
import json
import os
import re
import shutil
import subprocess
import sys
from datetime import datetime

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LOCK = os.path.join(ROOT, "chain", "requirements.lock")
PINYIN_NOTE = "opencv-python / -headless / -contrib 三者提供同一个 cv2；装一个即可，本锁按实测记录"

# 必需：缺任何一项，线稿 / 3D / 生产 STEP 至少一段跑不了
CORE = [
    {"name": "numpy", "import": "numpy", "min": "1.24", "why": "线稿/3D/几何全链"},
    {"name": "opencv-contrib-python", "import": "cv2", "min": "4.8", "why": "线稿、掩码、抽帧"},
    {"name": "pillow", "import": "PIL", "min": "9.5", "why": "图像读写与手机页重排"},
    {"name": "scipy", "import": "scipy", "min": "1.10", "why": "3D 内核最近邻/稀疏"},
    {"name": "cadquery-ocp", "import": "OCP", "min": "7.7", "why": "生产 STEP 真圆角 + 回读 + AP242 PMI"},
]
OPTIONAL = [
    {"name": "networkx", "import": "networkx", "min": "3.0", "why": "PCB 辅助分析（当前链不强制）"},
    {"name": "shapely", "import": "shapely", "min": "2.0", "why": "CAM/几何复核辅助（当前链不强制）"},
    {"name": "manifold3d", "import": "manifold3d", "min": "2.0", "why": "3D 布尔加速（缺则回退内置 BSP）"},
    {"name": "xatlas", "import": "xatlas", "min": "0.0.9", "why": "UV 展开加速（缺则回退立方投影）"},
    {"name": "trimesh", "import": "trimesh", "min": "4.0", "why": "网格 IO 加速（缺则回退内置）"},
]
TOOLS = [
    {"name": "kicad-cli", "globs": [r"C:\Program Files\KiCad\*\bin\kicad-cli.exe"],
     "why": "PCB DRC / OCC 导入回读", "required": False},
    {"name": "blender", "globs": [r"D:\steam\steamapps\common\Blender\blender.exe",
                                  r"C:\Program Files\Blender Foundation\Blender*\blender.exe"],
     "why": "独立 STL 体积复核与预览（缺则 skipped）", "required": False},
    {"name": "ffmpeg", "globs": [], "why": "视频抽帧（缺则 OpenCV 解码回退）", "required": False},
]


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def vtuple(v: str) -> tuple:
    nums = re.findall(r"\d+", str(v or ""))
    return tuple(int(n) for n in nums[:4]) or (0,)


def vge(installed: str, minimum: str) -> bool:
    a, b = vtuple(installed), vtuple(minimum)
    n = max(len(a), len(b))
    a += (0,) * (n - len(a))
    b += (0,) * (n - len(b))
    return a >= b


def read_lock(path: str) -> dict:
    """读 requirements.lock → {dist: version}，注释与空行跳过。"""
    pins = {}
    if not os.path.exists(path):
        return pins
    for line in open(path, encoding="utf-8"):
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        m = re.match(r"^([A-Za-z0-9_.\-]+)==([^\s;]+)", s)
        if m:
            pins[m.group(1).lower()] = m.group(2)
    return pins


def pkg_version(dist: str) -> str | None:
    try:
        return md.version(dist)
    except md.PackageNotFoundError:
        return None
    except Exception:
        return None


def import_ok(module: str) -> tuple:
    try:
        importlib.import_module(module)
        return True, ""
    except Exception as exc:  # noqa: BLE001 - 自检需要把失败原因原样报出
        return False, f"{type(exc).__name__}: {exc}"


def find_tool(spec: dict) -> dict:
    exe = shutil.which(spec["name"])
    if exe:
        return {"found": True, "path": exe, "how": "PATH"}
    for pat in spec.get("globs") or []:
        base = os.path.dirname(pat)
        name = os.path.basename(pat)
        # 支持 * 目录层级：用 glob 逐层展开
        import glob
        hits = sorted(glob.glob(pat))
        if hits:
            return {"found": True, "path": hits[-1], "how": "glob"}
    return {"found": False, "path": None, "how": None}


def probe_interpreters() -> list:
    """用 py 启动器列出本机解释器，并各自探测版本 / cv2 / numpy。"""
    out = []
    try:
        proc = subprocess.run(["py", "-0p"], capture_output=True, text=True, timeout=20)
        lines = (proc.stdout or "").splitlines()
    except Exception:
        lines = []
    for ln in lines:
        m = re.match(r"^\s*-V:([\d.]+)\s*\*?\s+(.+\.exe)\s*$", ln)
        if not m:
            continue
        ver, exe = m.group(1), m.group(2).strip()
        probe = {"version": ver, "executable": exe, "cv2": None, "numpy": None, "ocp": None}
        try:
            p = subprocess.run([exe, "-c", "import importlib\n"
                               "for n in ('cv2','numpy','OCP'):\n"
                               "    try:\n"
                               "        importlib.import_module(n); print(n,'ok')\n"
                               "    except Exception:\n"
                               "        print(n,'no')\n"],
                               capture_output=True, text=True, timeout=40)
            for line in (p.stdout or "").splitlines():
                k, _, v = line.partition(" ")
                if k.strip().lower() in probe:
                    probe[k.strip().lower()] = v.strip()
        except Exception:
            pass
        out.append(probe)
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description="锁版本环境自检")
    ap.add_argument("--lock", default=LOCK)
    ap.add_argument("--out", default=os.path.join(ROOT, "work", "atlas4", "env_selfcheck.json"))
    ap.add_argument("--strict", action="store_true", help="核心依赖不全时返回非 0")
    ap.add_argument("--skip-import", action="store_true", help="不实际 import，只读版本")
    ap.add_argument("--json", action="store_true", help="只打印 JSON")
    args = ap.parse_args()

    pins = read_lock(args.lock)
    rows = []
    core_bad = []
    opt_missing = []
    for group, items in (("core", CORE), ("optional", OPTIONAL)):
        for item in items:
            dist = item["name"]
            inst = pkg_version(dist)
            imp = None
            err = ""
            if inst and not args.skip_import:
                imp, err = import_ok(item["import"])
            pinned = pins.get(dist.lower())
            if not inst:
                status = "missing"
            elif imp is False:
                status = "import_fail"
            elif pinned and vtuple(inst) != vtuple(pinned):
                status = "version_drift"
            elif not vge(inst, item["min"]):
                status = "too_old"
            else:
                status = "ok"
            row = {"group": group, "name": dist, "import": item["import"],
                   "installed": inst, "pinned": pinned, "min": item["min"],
                   "status": status, "import_ok": imp, "error": err,
                   "why": item["why"]}
            rows.append(row)
            if group == "core" and status != "ok":
                core_bad.append(row)
            if group == "optional" and status not in ("ok",):
                opt_missing.append(row)

    tools = []
    for spec in TOOLS:
        hit = find_tool(spec)
        tools.append({**spec, **hit, "status": "found" if hit["found"] else "missing"})

    pyver = f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}"
    py_ok = (3, 10) <= sys.version_info[:2] < (3, 14)
    interps = probe_interpreters()
    rec = next((i for i in interps if i.get("cv2") == "ok" and i.get("numpy") == "ok"),
               None)
    payload = {
        "schema": "designchain/env@1",
        "generated_at": now_iso(),
        "lock_file": os.path.abspath(args.lock),
        "python": {"version": pyver, "executable": sys.executable, "satisfy": py_ok},
        "packages": rows,
        "tools": tools,
        "interpreters": interps,
        "recommended_interpreter": (rec or {}).get("executable"),
        "summary": {
            "core_total": len(CORE), "core_ok": len(CORE) - len(core_bad),
            "core_bad": [r["name"] for r in core_bad],
            "optional_missing": [r["name"] for r in opt_missing],
            "tools_missing": [t["name"] for t in tools if t["status"] == "missing"],
            "pass": bool(py_ok and not core_bad),
        },
        "notes": [
            "默认 python 3.14/3.15 没有 cv2 轮子；线稿链必须用 py -3.11。",
            PINYIN_NOTE,
            "manifold3d / xatlas / trimesh 缺失不影响交付：model3d 内置内核会回退。",
        ],
    }

    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False, indent=2)

    if args.json:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
    else:
        print(f"[env] python {pyver} ({'ok' if py_ok else '超出 3.10-3.13'})  {sys.executable}")
        print(f"{'包':28s} {'锁定':10s} {'实测':10s} 状态")
        for r in rows:
            print(f'{r["name"]:28s} {str(r["pinned"] or "-"):10s} '
                  f'{str(r["installed"] or "-"):10s} {r["status"]}')
        for t in tools:
            print(f'[tool] {t["name"]:10s} {t["status"]:8s} {t["path"] or "-"}')
        for i in interps:
            print(f'[py] {i["version"]:6s} cv2={i["cv2"]} numpy={i["numpy"]} OCP={i["ocp"]}  {i["executable"]}')
        print(f'[env] core {len(CORE) - len(core_bad)}/{len(CORE)} · '
              f'pass={payload["summary"]["pass"]} · -> {args.out}')
        if core_bad:
            print("[env] 缺核心依赖：")
            for r in core_bad:
                print(f'  - {r["name"]}（{r["status"]}）：{r["why"]}')
            if payload.get("recommended_interpreter"):
                print(f'[env] 建议解释器：{payload["recommended_interpreter"]}')
    if args.strict and not payload["summary"]["pass"]:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
