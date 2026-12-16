"""开源与第三方技术声明：扫描本作品实际用到的外部技术，生成 THIRD_PARTY.md。

赛制要求「作品及材料须原创、真实，不侵犯第三方权益」。本脚本只做一件事：
把「哪些能力是自研、哪些是调用外部技术」写成可核对的事实，而不是含糊表述。

扫描口径：
  1. Python 第三方包：AST 扫 import，排除标准库与本目录模块，版本/许可证取 pip 元数据
  2. 外部可执行：按候选表探测实际安装位置与版本
  3. 自研模块：统计脚本目录的 .py 数量与行数
  4. 公开算法与公式：固定表（经典力学闭式解与标准编号，不复制其数据）

用法：
  python tech_declaration.py --docs output/luma-chk/docs --sku luma
"""

from __future__ import annotations

import argparse
import ast
import importlib.metadata as md
import os
import re
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
SCRIPTS = os.path.join(ROOT, "engine", "skills", "product-chain", "scripts")

# import 名 → pip 分发包名（不少包两者不同）
DIST_ALIAS = {
    "OCP": "cadquery-ocp",
    "PIL": "Pillow",
    "yaml": "PyYAML",
    "cv2": "opencv-python",
}

# 用途说明：只写它在本作品里被用来做什么
PURPOSE = {
    "OCP": "B-rep 实体建模、抽壳、圆角、布尔、STEP 读写（OCCT 的 Python 绑定）",
    "numpy": "数值计算（板条弯曲级数解、网格与矩阵运算）",
    "PIL": "预览图与画布合成",
}

# 外部可执行：名称 / 显示名 / 许可证 / 用途 / 是否随包分发
EXTERNALS = [
    ("kicad-cli", "KiCad CLI", "GPL-3.0", "PCB 设计规则检查（DRC）与网表比对", "否，仅本机调用"),
    ("blender", "Blender", "GPL-2.0-or-later", "工程装配的 3D 预览渲染（缺失时记 gap）", "否，仅本机调用"),
    ("FreeCADCmd", "FreeCAD", "LGPL-2.1", "备用 CAD 内核（本链默认走 OCP）", "否，仅本机调用"),
    ("openscad", "OpenSCAD", "GPL-2.0", "备用实体脚本渲染", "否，仅本机调用"),
    ("gmsh", "Gmsh", "GPL-2.0-or-later", "网格生成（当前未接入，列为此后数值求解的准备项）", "否"),
    ("ccx", "CalculiX", "GPL-2.0-or-later", "结构有限元（当前未接入，数值档预留）", "否"),
    ("foamRun", "OpenFOAM", "GPL-3.0", "CFD（当前只生成算例包，不在本机求解）", "否"),
]

# 公开算法与公式：本作品代码自研，但方法本身来自公开文献/标准
FORMULAS = [
    ("Euler-Bernoulli 梁挠度与弯曲应力", "经典材料力学（如 Roark's Formulas for Stress and Strain）",
     "工程件静力校核、跌落冲击的板条弯曲模型"),
    ("板的 Navier 级数解", "经典板壳理论（Timoshenko & Woinowsky-Krieger）",
     "上/下壳等效刚度与挠度估算"),
    ("悬臂梁点载 PL³/3EI 与有限元互证", "经典解，用于自校验",
     "G11 的解析解与数值解交叉验证"),
    ("BEMT 叶素动量理论 + 涡管修正", "Sutton 旋翼气动、经典 BEMT 教材",
     "旋翼域（rotorcraft）的悬停性能估算"),
    ("集总热阻网络", "热传导基础（Rth_jc + Rth_ca 串联）",
     "SoC 结温与外壳温度的稳态估算"),
    ("腔体谐振与孔径屏蔽效能", "矩形腔模闭式解、屏蔽效能 20log10(λ/2l)",
     "EMC 估算（非全波、无暗室）"),
    ("迷宫布线（Lee 式波前扩展 + 多层代价）", "波前/迷宫布线思想，实现自研",
     "双层载板自动布线"),
    ("Gerber / Excellon 写出", "Ucamco Gerber 格式规范与 Excellon 钻孔格式（公开规范）",
     "PCB 制造文件生成（写出器自研）"),
]

STDLIB = set(getattr(sys, "stdlib_module_names", set())) | {
    "os", "sys", "json", "re", "math", "time", "datetime", "argparse", "hashlib", "shutil",
    "subprocess", "csv", "io", "glob", "random", "itertools", "collections", "functools",
    "pathlib", "typing", "dataclasses", "textwrap", "unicodedata", "zipfile", "struct",
    "base64", "traceback", "tempfile", "uuid", "string", "copy", "socket", "threading",
    "queue", "decimal", "fractions", "statistics", "bisect", "heapq", "operator",
    "warnings", "logging", "contextlib", "__future__", "importlib", "concurrent",
    "winreg", "array", "cmath", "pprint", "platform", "locale", "signal", "errno",
}


# 项目内其它技能目录的模块（不算第三方）
LOCAL_EXTRA = {"lib_spec", "pc_core", "footprint_lib"}
# 代码里存在但未安装的可选回退（不影响功能，单列说明，不混进依赖表）
OPTIONAL = {"pg"}


def clean_lic(raw: str) -> str:
    """许可证字段常是整段全文，这里归一成 SPDX 风格短名（用词边界，避免 limitation→MIT）。"""
    text = raw or ""
    low = text.lower()[:800]
    for pat, name in ((r"\bapache\b", "Apache-2.0"), (r"\blgpl\b", "LGPL-2.1"),
                      (r"\bgpl\b", "GPL-3.0"), (r"\bbsd\b", "BSD-3-Clause"),
                      (r"\bmit\b", "MIT"), (r"\bhpnd\b", "HPND"), (r"\bmpl\b", "MPL-2.0"),
                      (r"\bisc\b", "ISC")):
        if re.search(pat, low):
            return name
    first = text.strip().splitlines()[0].strip() if text.strip() else ""
    return first[:40] or "见官方元数据"


def local_modules() -> set:
    names = {os.path.splitext(f)[0] for f in os.listdir(SCRIPTS) if f.endswith(".py")}
    names |= LOCAL_EXTRA
    skills = os.path.dirname(os.path.dirname(SCRIPTS))
    for sib in ("spec-infer", "impl-spec"):
        d = os.path.join(skills, sib, "scripts")
        if os.path.isdir(d):
            names |= {os.path.splitext(f)[0] for f in os.listdir(d) if f.endswith(".py")}
    return names


def scan_imports() -> dict:
    local = local_modules()
    found = {}
    for fn in sorted(os.listdir(SCRIPTS)):
        if not fn.endswith(".py"):
            continue
        try:
            tree = ast.parse(open(os.path.join(SCRIPTS, fn), encoding="utf-8").read())
        except SyntaxError:
            continue
        names = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                names |= {a.name.split(".")[0] for a in node.names}
            elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
                names.add(node.module.split(".")[0])
        for n in names:
            if n in STDLIB or n in local or n in OPTIONAL:
                continue
            found.setdefault(n, set()).add(fn)
    return found


# 已核实的事实许可证（有的包 License 字段是整段全文，无法自动归一）
KNOWN_LIC = {"OCP": "Apache-2.0", "numpy": "BSD-3-Clause", "PIL": "HPND"}


def dist_info(mod: str) -> tuple:
    name = DIST_ALIAS.get(mod, mod)
    try:
        meta = md.metadata(name)
        ver = md.version(name)
        if mod in KNOWN_LIC:
            return name, ver, KNOWN_LIC[mod]
        lic = (meta.get("License-Expression") or meta.get("License") or "").strip()
        if not lic:
            cls = [c for c in (meta.get_all("Classifier") or []) if c.startswith("License ::")]
            lic = cls[0].split("::")[-1].strip() if cls else "见官方元数据"
        return name, ver, clean_lic(lic)
    except Exception:
        return name, "未通过 pip 安装", "见官方仓库"


def probe_exe(name: str) -> str:
    p = shutil.which(name)
    if p:
        return p
    for base in (r"C:\Program Files\KiCad", r"C:\Program Files\Blender Foundation",
                 r"C:\Program Files\FreeCAD"):
        if os.path.isdir(base):
            for root, _, files in os.walk(base):
                for f in files:
                    if f.lower() == f"{name.lower()}.exe":
                        return os.path.join(root, f)
    return ""


def exe_version(path: str, name: str) -> str:
    for flag in ("--version", "-v"):
        try:
            r = subprocess.run([path, flag], capture_output=True, text=True, timeout=25)
            out = (r.stdout or r.stderr or "").strip().splitlines()
            if out:
                return out[0][:60]
        except Exception:
            continue
    return "版本未探测"


def self_dev_stats() -> tuple:
    n = lines = 0
    for fn in os.listdir(SCRIPTS):
        if fn.endswith(".py"):
            n += 1
            lines += len(open(os.path.join(SCRIPTS, fn), encoding="utf-8").read().splitlines())
    return n, lines


def render(sku: str) -> str:
    imports = scan_imports()
    n_py, n_lines = self_dev_stats()
    L = [f"# 开源与第三方技术声明（{sku}）", "",
         "> 本页由 `tech_declaration.py` 自动扫描生成，用于说明「哪些是自研、哪些是调用」。",
         "> 赛制要求：作品及材料须原创、真实，不侵犯第三方权益。以下逐项列出本作品使用的外部技术。",
         "",
         "## 1. 自研部分", "",
         f"- 产品链脚本：`{n_py}` 个 Python 模块，约 `{n_lines}` 行（几何构造、门禁判定、网表与布线、",
         "  文档与交付打包、需求解析与 spec 树生成）。",
         "- 自研的具体内容：几何特征构造与抽壳/圆角策略、迷宫布线器、Gerber/Excellon 写出、",
         "  仿真闭式解与判据、G0–G13 门禁规则、交付清单与总账、spec 树与 gap 台账。",
         "- **不是自研的部分**：B-rep 布尔/圆角/STEP 读写的底层内核（调用 OCCT），",
         "  PCB 设计规则检查（调用 KiCad），3D 预览渲染（调用 Blender）。",
         "",
         "## 2. Python 第三方依赖", "",
         "| 模块 | 分发包 | 版本 | 许可证 | 在本作品中的用途 |",
         "|---|---|---|---|---|"]
    for mod in sorted(imports, key=lambda m: -len(imports[m])):
        dist, ver, lic = dist_info(mod)
        use = PURPOSE.get(mod, "（见该模块官方文档）")
        L.append(f"| `{mod}` | {dist} | {ver} | {lic} | {use} |")

    L += ["", "## 3. 外部可执行程序", "",
          "| 工具 | 本机路径 | 版本 | 许可证 | 用途 | 是否随包分发 |",
          "|---|---|---|---|---|---|"]
    for name, label, lic, use, dist in EXTERNALS:
        path = probe_exe(name)
        ver = exe_version(path, name) if path else "未安装"
        L.append(f"| {label} | `{path}` | {ver} | {lic} | {use} | {dist} |"
                 if path else f"| {label} | 未安装 | — | {lic} | {use} | {dist} |")

    L += ["", "## 4. 公开算法与公式来源", "",
          "> 代码为自研实现，但方法本身来自公开文献与标准；未复制其表格数据或源码。", "",
          "| 方法 | 出处 | 本作品用途 |", "|---|---|---|"]
    for a, b, c in FORMULAS:
        L.append(f"| {a} | {b} | {c} |")

    L += ["", "## 5. 前端本地化库（随仓库分发）", "",
          "| 库 | 版本 | 许可证 | 位置 | 用途 |",
          "|---|---|---|---|---|",
          "| three.js（three.module.min.js + GLTFLoader / OrbitControls / RoomEnvironment / BufferGeometryUtils） | r160 (0.160.0) | MIT | `ui/vendor/three/`（含 `LICENSE` 原文） | 3D 验证台 PBR 光照（MeshStandardMaterial / PMREM / ACES）、GLB 读取、轨道相机 |",
          "",
          "> three.js 以 MIT 许可随仓库离线分发（未修改源码）；许可证原文见 `ui/vendor/three/LICENSE`。",
          "",
          "## 6. 声明", "",
          "1. 本交付包**不分发**任何第三方二进制或源码（前端本地化库 three.js 除外，见 §5，MIT）；上述工具均以「本机调用外部程序」方式使用。",
          "2. 许可证信息取自各分发包的 pip 元数据或官方仓库；具体条款以官方 LICENSE 为准。",
          "3. 若后续接入 Gmsh / CalculiX / OpenFOAM 等 GPL 系求解器，只以独立进程调用，",
          "   不链接、不修改、不再分发；该边界建议在正式参赛前按赛事细则确认。",
          "4. 代码中有 1 处可选回退（`pg`）未安装、未参与实际计算；不计入依赖。",
          "5. 本页可由脚本重新生成：`python chain/tech_declaration.py --docs <docs目录> --sku <sku>`。",
          ""]
    return "\n".join(L)


def main() -> int:
    ap = argparse.ArgumentParser(description="生成开源与第三方技术声明")
    ap.add_argument("--docs", required=True)
    ap.add_argument("--sku", default="product")
    args = ap.parse_args()
    os.makedirs(args.docs, exist_ok=True)
    out = os.path.join(args.docs, "THIRD_PARTY.md")
    open(out, "w", encoding="utf-8").write(render(args.sku))
    print(f"THIRD_PARTY.md -> {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
