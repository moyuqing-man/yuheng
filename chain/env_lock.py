#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""E2 · 锁版本环境自检（只读；--strict 只阻塞所选场景）。

场景：
  core     核心标准库 Python 脚本；Python 3.10+，不要求第三方包条目，
           但仍要求锁文件可读且无损坏行。
  lineart  numpy + opencv-contrib-python + pillow；已验证 Python 3.11 轻量锁。
  model3d  numpy + pillow + scipy；已验证 Python 3.11 轻量锁，OpenCV 仅可选增强。
  step     cadquery-ocp + cadquery-ocp-proxy；3.11 仅为 Python 兼容基线，
           OCP/STEP 未做干净安装及真实导出/回读/PMI E2E 验证。
  full     上述三个场景的并集，也是默认值。

报告同时列出其他场景是否满足/未检查。未运行 import、或非当前场景的依赖，
不会被伪装成“已验证可用”。浏览门禁、3D 预览和报告不需要 Python。

用法：
  py -3.11 chain/env_lock.py --strict                         # full
  py -3.11 chain/env_lock.py --strict --profile lineart        # 只阻塞线稿
  py -3.10 chain/env_lock.py --strict --profile core           # 核心脚本
  py -3.12 chain/env_lock.py --profile lineart --allow-unverified
  python chain/env_lock.py --skip-import                      # 只核对安装元数据
  python chain/env_lock.py --print-requirements --profile lineart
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
OPENCV_DISTS = (
    "opencv-contrib-python",
    "opencv-contrib-python-headless",
    "opencv-python",
    "opencv-python-headless",
)
VERIFIED_PYTHON = (3, 11)
CORE_PYTHON_MIN = (3, 10)
LOCKED_PYTHON_MIN = (3, 11)
# cadquery-ocp 8.0.1.1.0 的 Requires-Python 为 >=3.11,<3.15。
STEP_PYTHON_MAX_EXCLUSIVE = (3, 15)
PROFILES = ("full", "lineart", "model3d", "step", "core")

# CORE 保留旧名字，表示 full 场景的关键包；具体场景由 profiles 决定。
CORE = [
    {"name": "numpy", "import": "numpy", "min": "2.3.4", "pin": "2.3.4",
     "profiles": {"lineart", "model3d"}, "why": "线稿/3D/几何全链"},
    {"name": "opencv-contrib-python", "import": "cv2", "min": "5.1.0.95",
     "pin": "5.1.0.95", "profiles": {"lineart"},
     "why": "线稿、掩码、抽帧；ximgproc.thinning 需要 contrib"},
    {"name": "pillow", "import": "PIL", "min": "10.4.0", "pin": "10.4.0",
     "profiles": {"lineart", "model3d"}, "why": "图像读写与手机页重排"},
    {"name": "scipy", "import": "scipy", "min": "1.17.1", "pin": "1.17.1",
     "profiles": {"model3d"}, "why": "3D 内核最近邻/稀疏"},
    {"name": "cadquery-ocp", "import": "OCP", "min": "8.0.1.1.0",
     "pin": "8.0.1.1.0", "profiles": {"step"},
     "why": "生产 STEP 真圆角 + 回读 + AP242 PMI"},
    {"name": "cadquery-ocp-proxy", "import": None, "min": "8.0.1.1.0",
     "pin": "8.0.1.1.0", "profiles": {"step"},
     "why": "OCP 8.x 的绑定代理，必须与主包同版本"},
]
OPTIONAL = [
    {"name": "networkx", "import": "networkx", "min": "3.6.1", "pin": "3.6.1",
     "why": "PCB 辅助分析（当前链不强制）"},
    {"name": "shapely", "import": "shapely", "min": "2.2.0", "pin": "2.2.0",
     "why": "CAM/几何复核辅助（当前链不强制）"},
    {"name": "manifold3d", "import": "manifold3d", "min": "2.0",
     "why": "3D 布尔加速（缺则回退内置 BSP）"},
    {"name": "xatlas", "import": "xatlas", "min": "0.0.9",
     "why": "UV 展开加速（缺则回退立方投影）"},
    {"name": "trimesh", "import": "trimesh", "min": "4.0",
     "why": "网格 IO 加速（缺则回退内置）"},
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


def read_lock_state(path: str) -> dict:
    """读取锁文件并保留错误；损坏行不能静默消失。

    readable=False 表示不存在/无法读取；invalid_lines 是非空、非注释但
    不符合精确 name==version 的行（例如 >=、裸包名、续行或手写说明）。
    """
    state = {
        "path": os.path.abspath(path),
        "readable": False,
        "valid": False,
        "entries": [],
        "pins": {},
        "invalid_lines": [],
        "error": "",
        "error_code": "",
    }
    try:
        with open(path, encoding="utf-8") as f:
            lines = list(f)
    except FileNotFoundError:
        state.update(error_code="lock_not_found", error=f"锁文件不存在：{path}")
        return state
    except OSError as exc:
        state.update(error_code="lock_read_error", error=f"无法读取锁文件：{exc}")
        return state
    except UnicodeError as exc:
        state.update(error_code="lock_decode_error", error=f"锁文件不是 UTF-8：{exc}")
        return state

    entries = []
    invalid = []
    for line_no, line in enumerate(lines, 1):
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        m = re.fullmatch(r"([A-Za-z0-9_.\-]+)==([^\s;\\]+)", s)
        if not m:
            invalid.append({"line": line_no, "text": s[:240]})
            continue
        entries.append({
            "name": m.group(1).lower(),
            "version": m.group(2),
            "line": line_no,
        })
    state.update({
        "readable": True,
        "valid": not invalid,
        "entries": entries,
        "pins": {entry["name"]: entry["version"] for entry in entries},
        "invalid_lines": invalid,
    })
    if invalid:
        state.update(
            error_code="lock_entries_invalid",
            error="锁文件存在非精确 == 条目或无法解析的行：" +
                   ", ".join(str(item["line"]) for item in invalid),
        )
    return state


def parse_lock_entries(path: str) -> list[dict]:
    """兼容旧调用：只返回成功解析的精确条目；严格检查应另读 lock_state。"""
    return read_lock_state(path)["entries"]


def read_lock(path: str) -> dict:
    """读 requirements.lock → {dist: version}；重复名以后者为准。"""
    return read_lock_state(path)["pins"]


def opencv_lock_conflicts(entries: list[dict]) -> list[str]:
    found = []
    for entry in entries:
        name = entry["name"].lower()
        if name in OPENCV_DISTS and name not in found:
            found.append(name)
    return found if len(found) > 1 else []


def pkg_version(dist: str) -> str | None:
    try:
        return md.version(dist)
    except md.PackageNotFoundError:
        return None
    except Exception:
        return None


def installed_versions(names=OPENCV_DISTS) -> dict[str, str]:
    out = {}
    for name in names:
        version = pkg_version(name)
        if version:
            out[name] = version
    return out


def import_ok(module: str) -> tuple:
    try:
        importlib.import_module(module)
        return True, ""
    except Exception as exc:  # noqa: BLE001 - 自检需要把失败原因原样报出
        return False, f"{type(exc).__name__}: {exc}"


def python_check(version, profile: str, allow_unverified: bool = False) -> dict:
    """区分核心标准库基线与已验证的锁定依赖口径。"""
    current = tuple(version[:2])
    full_version = tuple(version)
    if profile == "core":
        ok = current >= CORE_PYTHON_MIN
        return {
            "status": "ok" if ok else "too_old",
            "ok": ok,
            "verified": False,
            "baseline_allowed": ok,
            "minimum": "3.10",
            "verified_versions": ["3.11 full lock; 3.10+ standard-library baseline only"],
            "message": "核心 Python 脚本不因非 3.11 被一刀切：3.10+ 可做标准库基线检查，"
                       "但具体脚本仍需按其依赖/实测判断；第三方场景另见各 profile",
        }

    if current < LOCKED_PYTHON_MIN:
        return {
            "status": "too_old", "ok": False, "verified": False,
            "minimum": "3.11", "verified_versions": ["3.11"],
            "message": "当前锁中的 numpy/scipy/shapely 等要求 Python >=3.11",
        }
    if profile in ("full", "step") and current >= STEP_PYTHON_MAX_EXCLUSIVE:
        return {
            "status": "unsupported", "ok": False, "verified": False,
            "minimum": "3.11", "maximum_exclusive": "3.15",
            "verified_versions": ["3.11"],
            "message": "cadquery-ocp 8.0.1.1.0 声明 Python <3.15",
        }
    if current == VERIFIED_PYTHON:
        step_scope = profile in ("step", "full")
        return {
            "status": "ok", "ok": True, "verified": True,
            "verified_scope": (
                "python-version-baseline-only" if step_scope
                else "python-version-and-lightweight-lock"
            ),
            "functional_verified": False if step_scope else None,
            "minimum": "3.11", "verified_versions": ["3.11"],
            "message": (
                "Python 3.11 是 STEP/OCP 的版本兼容基线；不代表 OCP 干净安装、"
                "真实 STEP 导出/回读或 PMI 功能已验证"
                if step_scope else
                "Python 3.11 是线稿/建模轻量锁的已验证版本"
            ),
        }
    if allow_unverified:
        return {
            "status": "ok", "ok": True, "verified": False,
            "raw_status": "unverified", "minimum": "3.11",
            "verified_versions": ["3.11"],
            "message": f"Python {current[0]}.{current[1]} 尚未完成本锁实测；"
                       "--allow-unverified 仅表示继续报告，不代表官方支持",
        }
    return {
        "status": "unverified", "ok": False, "verified": False,
        "minimum": "3.11", "verified_versions": ["3.11"],
        "message": f"Python {current[0]}.{current[1]} 的 wheel/兼容性尚未逐版本验证；"
                   "请使用 3.11，或显式加 --allow-unverified 做信息性检查",
    }


def check_opencv(
    installed: dict[str, str],
    pins: dict[str, str],
    profile: str,
    lock_conflicts: list[str] | None = None,
) -> dict:
    """多个发行版共享 cv2，必须在 import 前判为环境损坏。"""
    lock_conflicts = lock_conflicts or []
    present = [name for name in OPENCV_DISTS if installed.get(name)]
    required = "opencv-contrib-python"
    base = {
        "installed": {name: installed[name] for name in present},
        "required": required,
        "fatal": False,
        "message": "",
    }
    if len(lock_conflicts) > 1 and profile in ("lineart", "full"):
        base.update({
            "status": "lock_conflict",
            "fatal": True,
            "lock_distributions": lock_conflicts,
            "message": "requirements.lock 同时包含多个 OpenCV 分发：" +
                       ", ".join(lock_conflicts) + "。请只保留 " + required +
                       " 并重建 venv；不要在同一环境逐个覆盖安装。",
        })
        return base
    if profile not in ("lineart", "full"):
        base["status"] = "not_required"
        if len(present) > 1:
            base["warning"] = (
                "检测到多个 OpenCV 分发；当前 profile 不要求 cv2，但线稿场景会失败。"
                "请在全新 venv 中只安装 opencv-contrib-python，不要逐个覆盖系统包。"
            )
        return base
    if len(present) > 1:
        base.update({
            "status": "conflict",
            "fatal": True,
            "message": "同时安装了多个 OpenCV 分发：" + ", ".join(present) +
                       "。它们共享 cv2 模块，版本可能被最后安装者覆盖；"
                       "请重建 venv，只保留 opencv-contrib-python，不要继续卸载/覆盖全局包。",
        })
        return base
    if not present:
        base.update({
            "status": "missing",
            "fatal": True,
            "message": "未安装 opencv-contrib-python；线稿需要 cv2.ximgproc.thinning。",
        })
        return base
    if present[0] != required:
        base.update({
            "status": "wrong_distribution",
            "fatal": True,
            "message": f"当前仅有 {present[0]}，不能保证提供 contrib 的 cv2.ximgproc.thinning；"
                       "请重建 venv 并只安装 opencv-contrib-python。",
        })
        return base
    expected = pins.get(required)
    actual = installed[required]
    if expected and actual != expected:
        base.update({
            "status": "version_drift",
            "fatal": True,
            "message": f"{required} 实际 {actual}，锁要求 {expected}；请按 lock 重建/安装。",
        })
        return base
    base["status"] = "ok"
    return base


def profile_specs(profile: str) -> list[dict]:
    if profile not in PROFILES:
        raise ValueError(f"unknown profile: {profile}")
    if profile == "core":
        return []
    if profile == "full":
        return [dict(spec) for spec in CORE]
    return [dict(spec) for spec in CORE if profile in spec["profiles"]]


def evaluate_profile(
    profile: str,
    *,
    pins: dict[str, str],
    installed: dict[str, str],
    import_results: dict[str, tuple] | None = None,
    skip_import: bool = False,
    lock_state: dict | None = None,
) -> list[dict]:
    """评估场景包；import_results 以分发名为键，便于测试与延迟导入。

    实际 pinned 只来自锁文件。spec["pin"] 仅是测试/元数据默认值，绝不能
    在锁条目缺失时把真实环境判成 ok。lock_state 不可读时所有条目直接失败。
    """
    import_results = import_results or {}
    rows = []
    for spec in profile_specs(profile):
        name = spec["name"]
        module = spec.get("import")
        inst = installed.get(name)
        pinned = pins.get(name.lower())
        imp = None
        err = ""
        status = "missing"
        if lock_state is not None and not lock_state.get("readable"):
            status = "lock_unreadable"
            err = lock_state.get("error", "lock file unreadable")
        elif lock_state is not None and not lock_state.get("valid"):
            status = "lock_entry_invalid"
            err = lock_state.get("error", "lock file contains invalid entries")
        elif not pinned:
            status = "lock_entry_missing"
        elif inst:
            if str(inst) != str(pinned):
                status = "version_drift"
            elif not vge(inst, spec["min"]):
                status = "too_old"
            elif module and not skip_import:
                if name in import_results:
                    imp, err = import_results[name]
                else:
                    imp, err = import_ok(module)
                status = "ok" if imp else "import_fail"
            elif module and skip_import:
                status = "import_skipped"
            else:
                # 无独立模块的分发（例如 OCP proxy）只能核对安装元数据。
                imp = None
                status = "ok"
        row = {
            "group": profile,
            "name": name,
            "import": module,
            "installed": inst,
            "pinned": pinned,
            "min": spec["min"],
            "status": status,
            "ok": status == "ok",
            "import_ok": imp,
            "import_verified": bool(module and imp is True),
            "error": err,
            "why": spec["why"],
        }
        rows.append(row)
    return rows


def scenario_states(
    selected: str,
    *,
    pins: dict[str, str],
    installed: dict[str, str],
    import_results: dict[str, tuple] | None = None,
    skip_import: bool = False,
    python_version=None,
    allow_unverified: bool = False,
    lock_conflicts: list[str] | None = None,
    lock_state: dict | None = None,
) -> dict[str, dict]:
    """给出每个真实场景的状态；not_checked 与 unmet 分开，不冒充全绿。"""
    python_version = python_version or sys.version_info
    verified_imports = dict(import_results or {})
    if selected != "core" and not skip_import:
        selected_opencv = check_opencv(
            installed, pins, selected, lock_conflicts=lock_conflicts
        )
        for spec in profile_specs(selected):
            module = spec.get("import")
            if (
                module
                and spec["name"] == "opencv-contrib-python"
                and selected_opencv.get("fatal")
            ):
                continue
            if module and spec["name"] not in verified_imports:
                verified_imports[spec["name"]] = import_ok(module)
    states = {}
    for profile in PROFILES:
        py = python_check(python_version, profile, allow_unverified)
        if profile == "core":
            # core 没有第三方包条目要求，但仍必须能读取有效锁文件。
            lock_bad = lock_state is not None and not lock_state.get("valid")
            bad = (["python"] if not py["ok"] else []) + (["lock"] if lock_bad else [])
            states[profile] = {
                "state": "unmet" if bad else "ok",
                "satisfied": not bad,
                "dependencies_met": not lock_bad,
                "missing": ["lock"] if lock_bad else [],
                "not_checked": [],
                "bad": bad,
                "python": py,
                "lock_valid": None if lock_state is None else lock_state.get("valid"),
                "selected": profile == selected,
                "functional_verified": None,
                "validation": "standard-library-baseline",
                "functional_note": "",
            }
            continue

        # full 已实际导入全部关键模块时，子集场景可继承该验证；
        # 否则只检查当前场景，其他场景仅汇总安装元数据。
        inherited_imports = (
            selected == "full"
            and not skip_import
            and all(
                verified_imports.get(spec["name"], (False, "not run"))[0]
                for spec in profile_specs(profile)
                if spec.get("import")
            )
        )
        opencv = check_opencv(
            installed, pins, profile, lock_conflicts=lock_conflicts
        )
        profile_skip_import = (
            True if profile != selected and not inherited_imports else skip_import
        ) or bool(opencv.get("fatal"))
        rows = evaluate_profile(
            profile,
            pins=pins,
            installed=installed,
            import_results=verified_imports,
            skip_import=profile_skip_import,
            lock_state=lock_state,
        )
        bad = []
        missing = []
        not_checked = []
        for row in rows:
            if row["status"] == "import_skipped":
                not_checked.append(row["name"])
            elif not row["ok"]:
                bad.append(row["name"])
                if row["status"] in ("missing", "version_drift", "lock_missing", "too_old"):
                    missing.append(row["name"])
        if opencv.get("fatal") and opencv["status"] != "missing":
            bad.append("opencv-distribution")
            missing.append("opencv-distribution")
        if not py["ok"]:
            bad.append("python")
            missing.append("python")

        if bad:
            state = "unmet"
            satisfied = False
        elif not_checked or (profile != selected and not inherited_imports):
            state = "not_checked"
            satisfied = False
        elif not py["verified"]:
            state = "unverified"
            satisfied = True
        else:
            state = "ok"
            satisfied = True
        states[profile] = {
            "state": state,
            "satisfied": satisfied,
            "dependencies_met": not bad,
            "missing": sorted(set(missing)),
            "not_checked": sorted(set(not_checked)),
            "bad": sorted(set(bad)),
            "python": py,
            "opencv": opencv,
            "selected": profile == selected,
            # Python 版本兼容、包安装/import 成功都不等于真实 CAD 功能验证。
            "functional_verified": False if profile in ("step", "full") else None,
            "validation": (
                "import-only/not-clean-verified"
                if profile in ("step", "full") else "dependency-check"
            ),
            "functional_note": (
                "OCP 可导入仅证明绑定可加载；未在干净 venv 执行并核对真实 "
                "STEP 导出、回读、圆角或 AP242 PMI，不能据此声称 STEP 端到端通过。"
                if profile in ("step", "full") else ""
            ),
        }
    return states


def find_tool(spec: dict) -> dict:
    exe = shutil.which(spec["name"])
    if exe:
        return {"found": True, "path": exe, "how": "PATH"}
    for pat in spec.get("globs") or []:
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


def print_requirements(profile: str, entries: list[dict]) -> int:
    """输出该场景在 lock 中出现的 name==version，供引导脚本直接安装。"""
    available = {entry["name"]: entry["version"] for entry in entries}
    # 该命令只输出场景核心包；脚本的 full 分支直接安装完整 requirements.lock，
    # 因而 networkx/shapely 等固定辅助包不会漏装，也不会混入 lineart/model3d。
    names = [spec["name"] for spec in profile_specs(profile)]
    missing = []
    for name in names:
        version = available.get(name.lower())
        if version:
            print(f"{name}=={version}")
        else:
            missing.append(name)
    if missing:
        print("[env] 锁文件缺少精确条目：" + ", ".join(missing), file=sys.stderr)
        return 1
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="锁版本环境自检（分场景）")
    ap.add_argument("--lock", default=LOCK)
    ap.add_argument("--out", default=os.path.join(ROOT, "work", "atlas4", "env_selfcheck.json"))
    ap.add_argument("--profile", choices=PROFILES, default="full",
                    help="strict 阻塞范围；默认 full（线稿+3D+STEP），其他场景只报告")
    ap.add_argument("--strict", action="store_true",
                    help="所选 profile 未满足或未实际 import 验证时返回非 0")
    ap.add_argument("--allow-unverified", action="store_true",
                    help="允许 3.12+ 做信息性检查；不视为已验证支持，OCP 的 Python 上限仍生效")
    ap.add_argument("--skip-import", action="store_true",
                    help="只读安装元数据，不 import；报告标记 not_checked，不算验证通过")
    ap.add_argument("--no-interpreters", action="store_true",
                    help="不枚举 py 启动器中的其他 Python（引导脚本使用）")
    ap.add_argument("--print-requirements", action="store_true",
                    help="打印所选 profile 的锁定 name==version 后退出")
    ap.add_argument("--json", action="store_true", help="只打印 JSON")
    args = ap.parse_args(argv)

    lock_state = read_lock_state(args.lock)
    entries = lock_state["entries"]
    pins = lock_state["pins"]
    if args.print_requirements:
        if not lock_state["valid"]:
            print(f"[env] 无法解析锁文件：{lock_state['error']}", file=sys.stderr)
            return 1
        return print_requirements(args.profile, entries)

    installed = {}
    names = [spec["name"] for spec in CORE + OPTIONAL] + list(OPENCV_DISTS)
    for name in dict.fromkeys(names):
        version = pkg_version(name)
        if version:
            installed[name] = version

    pyver = f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}"
    lock_conflicts = opencv_lock_conflicts(entries)
    py = python_check(sys.version_info, args.profile, args.allow_unverified)
    opencv = check_opencv(
        installed, pins, args.profile, lock_conflicts=lock_conflicts
    )
    selected_rows = evaluate_profile(
        args.profile,
        pins=pins,
        installed=installed,
        skip_import=args.skip_import or bool(opencv.get("fatal")),
        lock_state=lock_state,
    )
    selected_imports = {
        row["name"]: (row["import_ok"], row["error"])
        for row in selected_rows
        if row["import_ok"] is not None
    }
    optional_rows = []
    # 可选包不属于任何 profile 的阻塞集合；单独保留旧报告中的 optional 组。
    for spec in OPTIONAL:
        name = spec["name"]
        inst = installed.get(name)
        pinned = pins.get(name.lower())
        if not inst:
            status = "missing"
        elif not pinned:
            status = "lock_entry_missing"
        elif pinned and inst != pinned:
            status = "version_drift"
        elif not vge(inst, spec["min"]):
            status = "too_old"
        else:
            status = "ok"
        optional_rows.append({
            "group": "optional", "name": name, "import": spec.get("import"),
            "installed": inst, "pinned": pinned, "min": spec["min"],
            "status": status, "ok": status == "ok", "import_ok": None,
            "import_verified": False, "error": "", "why": spec["why"],
        })

    states = scenario_states(
        args.profile,
        pins=pins,
        installed=installed,
        import_results=selected_imports,
        skip_import=args.skip_import,
        python_version=sys.version_info,
        allow_unverified=args.allow_unverified,
        lock_conflicts=lock_conflicts,
        lock_state=lock_state,
    )
    selected_state = states[args.profile]
    selected_bad = selected_state.get("bad", [])
    selected_not_checked = selected_state.get("not_checked", [])
    # pass 只表示当前选择的场景；其他场景由 scenarios 明确区分 unmet/not_checked。
    lock_ok = lock_state["valid"]
    passed = bool(
        py["ok"]
        and lock_ok
        and not selected_bad
        and not selected_not_checked
        and not opencv.get("fatal")
    )
    if args.profile == "core":
        passed = py["ok"] and lock_ok

    tools = []
    for spec in TOOLS:
        hit = find_tool(spec)
        tools.append({**spec, **hit, "status": "found" if hit["found"] else "missing"})

    interps = [] if args.no_interpreters else probe_interpreters()
    rec = next((i for i in interps if i.get("cv2") == "ok" and i.get("numpy") == "ok"), None)
    rows = selected_rows + optional_rows
    core_bad = [row for row in selected_rows if not row["ok"]]
    opt_missing = [row for row in optional_rows if not row["ok"]]
    payload = {
        "schema": "designchain/env@1",
        "generated_at": now_iso(),
        "lock_file": os.path.abspath(args.lock),
        "lock": {
            "path": lock_state["path"],
            "readable": lock_state["readable"],
            "valid": lock_state["valid"],
            "error_code": lock_state["error_code"],
            "error": lock_state["error"],
            "invalid_lines": lock_state["invalid_lines"],
            "required_entries": [spec["name"] for spec in profile_specs(args.profile)],
        },
        "profile": args.profile,
        "python": {
            "version": pyver,
            "executable": sys.executable,
            "satisfy": py["ok"],
            "verified": py["verified"],
            "minimum": py.get("minimum"),
            "verified_versions": py.get("verified_versions", []),
            "message": py.get("message", ""),
        },
        "packages": rows,
        "opencv": opencv,
        "scenarios": states,
        "tools": tools,
        "interpreters": interps,
        "recommended_interpreter": (rec or {}).get("executable"),
        "summary": {
            "profile": args.profile,
            "core_total": len(selected_rows),
            "core_ok": sum(1 for row in selected_rows if row["ok"]),
            "core_bad": [row["name"] for row in core_bad],
            "not_checked": selected_not_checked,
            "optional_missing": [row["name"] for row in opt_missing],
            "tools_missing": [t["name"] for t in tools if t["status"] == "missing"],
            "pass": passed,
            "selected_state": selected_state["state"],
            "scenario_states": {name: state["state"] for name, state in states.items()},
            "unmet_scenarios": [name for name, state in states.items()
                                if state["state"] == "unmet"],
            "not_checked_scenarios": [name for name, state in states.items()
                                      if state["state"] == "not_checked"],
        },
        "notes": [
            "Python 3.11 是版本兼容基线；OCP/STEP 仅有安装/import 检查，"
            "未在干净 venv 验证真实 STEP 导出、回读或 PMI，functional_verified=false。",
            "浏览门禁、3D 预览和报告不需要 Python；core 仅指标准库 Python 脚本。",
            "线稿需要 contrib 的 cv2.ximgproc.thinning，不能用 headless 替代。",
            "多个 OpenCV 分发共享 cv2；冲突时请重建全新 venv，不要逐个覆盖安装。",
            "manifold3d / xatlas / trimesh 缺失不影响交付：model3d 内置内核会回退。",
            "3.12+ 尚未完成本锁实测；信息性检查可加 --allow-unverified，但不代表支持。",
        ],
    }

    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False, indent=2)

    if args.json:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
    else:
        print(f"[env] python {pyver} ({py['status']})  {sys.executable}")
        print(f"[env] profile={args.profile} · {py.get('message', '')}")
        if opencv.get("installed"):
            print(f"[env] opencv distributions: {', '.join(opencv['installed'])} · {opencv['status']}")
        if opencv.get("message"):
            print(f"[env] {opencv['message']}")
        print(f"{'包':28s} {'锁定':10s} {'实测':10s} 状态")
        for row in rows:
            print(f'{row["name"]:28s} {str(row["pinned"] or "-"):10s} '
                  f'{str(row["installed"] or "-"):10s} {row["status"]}')
        for tool in tools:
            print(f'[tool] {tool["name"]:10s} {tool["status"]:8s} {tool["path"] or "-"}')
        for interp in interps:
            print(f'[py] {interp["version"]:6s} cv2={interp["cv2"]} '
                  f'numpy={interp["numpy"]} OCP={interp["ocp"]}  {interp["executable"]}')
        print("[env] scenarios: " + ", ".join(
            f"{name}={state['state']}" for name, state in states.items()
        ))
        if args.profile in ("step", "full"):
            print("[env] STEP validation=import-only/not-clean-verified; "
                  "functional_verified=false (no real STEP export/reimport/PMI run).")
        print(f'[env] selected {args.profile}: {selected_state["state"]} · '
              f'pass={passed} · -> {args.out}')
        if selected_bad:
            print("[env] 当前场景未满足：")
            for name in selected_bad:
                print(f"  - {name}")
        if selected_not_checked:
            print("[env] 以下包未实际 import 验证：" + ", ".join(selected_not_checked))
        for name, state in states.items():
            if name == args.profile:
                continue
            if state["state"] == "unmet":
                print(f'[env] 可选场景 {name} 未满足：'
                      f'{", ".join(state.get("missing") or state.get("bad"))}')
        if payload.get("recommended_interpreter"):
            print(f'[env] 建议解释器：{payload["recommended_interpreter"]}')
        if not passed and args.strict:
            print("[env] strict 失败：请使用 scripts/setup_py_env.ps1，"
                  "或按上述场景安装依赖；冲突时重建 venv。")

    return 1 if args.strict and not passed else 0


if __name__ == "__main__":
    raise SystemExit(main())
