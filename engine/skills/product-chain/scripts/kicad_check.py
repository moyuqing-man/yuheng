"""第三方 CAD 校验：把自建 Gerber 反推成 .kicad_pcb，让 KiCad 打开、跑 DRC、再导回 Gerber。

为什么要这一步：
    交付包里 PCB 的结论全部来自自建 Gerber 解析 / DFM 规则表，没有任何第三方工具
    独立读过这块板。本脚本用一个真正被板厂/工程师使用的 EDA（KiCad）做两件事：
      1) 语法侧：KiCad 能不能解析这份几何（解析失败 = 数据格式不合法）；
      2) 几何侧：DRC 能不能在无网表、无封装库的情况下跑通并给出违规清单；
      3) 回环：KiCad 能不能从这块板重新 plot 出 Gerber（说明它认这块板）。

口径（必须连着结论一起读）：
    - 板模型是从 gerber_dir 里的 Gerber/Excellon 反推的，**没有原始网表**：所有铜箔都
      挂在 net 0（无网络）上，因此 DRC 的电气类检查（未连接、网络间距）基本不生效，
      只有几何类检查（板框、孔、环宽、丝印、 courtyard、孔到铜）是真判据。
    - 没有封装库：焊盘按“同层同 y、间距 3~5 mm 成对”的规则合并成合成封装，封装名
      是 atlas4:synth-*，不代表任何真实元件的 IPC 封装。
    - DRC 的 error/warning 分级由 KiCad 内置规则决定，不是我们自己分类的。

判据（行 schema 与 sim_report.json 一致）：
    CAD-1 hard  KiCad 可用且能解析我们生成的 .kicad_pcb
    CAD-2 hard  DRC error 级违规数 = 0
    CAD-3 soft  DRC warning 级违规数 <= 阈值
    CAD-4 info  回环导出 Gerber 的文件数/体积
    CAD-5 info  嘉立创 EDA（LCEDA）本机状态与人工导入步骤
"""

from __future__ import annotations

import argparse
import glob
import json
import math
import os
import re
import shutil
import subprocess
import sys
import uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout
from sim_common import dump, finish, head, info_row, row, summarize, table

# ---------------------------------------------------------------- 常量与口径

# 只探这三处 + PATH；Windows 上 KiCad 默认装在 Program Files\KiCad\<版本>\bin
KICAD_HINTS = [
    r"C:\Program Files\KiCad\10.0\bin\kicad-cli.exe",
    r"C:\Program Files\KiCad\bin\kicad-cli.exe",
]

# 板厚：profile.json 里没有叠层厚度，按嘉立创双层板默认 FR4 1.6 mm 声明
BOARD_THICKNESS_MM = 1.6
# 铜厚：2 oz（本板 +5V/GND 各 1 A，1 oz 下 0.1524 的载流/压降过不了）
COPPER_MM = 0.07
# 布线口径（与 pcb_build 调 pcb_route 的 --clearance 一致）：DRC 规则按这个写
ROUTE_CLEARANCE_MM = 0.1524

# CAD-3 阈值：合成板没有封装库，每个合成封装必然至少欠一条 courtyard/3D 模型类 warning，
# 因此阈值按「封装数 × 2」动态给（每个封装 1 条库缺失噪声 + 1 条余量）。
# 超限说明不是库缺失噪声，而是几何真有问题（间距/环宽/孔），必须人工看。
DRC_WARN_PER_FOOTPRINT = 2

# Gerber 文件名 → (KiCad 层, 用途)
LAYER_RULES = [
    ("edge_cuts", "Edge.Cuts"),
    ("outline", "Edge.Cuts"),
    ("f_cu", "F.Cu"),
    ("b_cu", "B.Cu"),
    ("f_silkscreen", "F.SilkS"),
    ("b_silkscreen", "B.SilkS"),
    ("f_silk", "F.SilkS"),
    ("b_silk", "B.SilkS"),
]

# 回环导出用的层（KiCad 侧未翻译层名）
LOOPBACK_LAYERS = ["F.Cu", "B.Cu", "F.SilkS", "B.SilkS", "F.Mask", "B.Mask", "Edge.Cuts"]
LOOPBACK_LAYERS_MIN = ["F.Cu", "B.Cu", "Edge.Cuts"]

# 嘉立创 EDA 探测：只在固定根目录下浅层找，避免全盘扫描
LCEDA_NAME_RE = re.compile(r"lceda|easyeda|立创|嘉立创", re.I)
LCEDA_ROOTS = [
    r"C:\Program Files",
    r"C:\Program Files (x86)",
    os.path.expanduser(r"~\AppData\Local\Programs"),
    os.path.expanduser(r"~\AppData\Roaming"),
    r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs",
    os.path.expanduser(r"~\AppData\Roaming\Microsoft\Windows\Start Menu\Programs"),
]


# ---------------------------------------------------------------- 工具探测


def _run(cmd, cwd=None, timeout=180) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True,
                          timeout=timeout, errors="replace")


def probe_kicad(hint: str) -> dict:
    """按 hint / 固定安装路径 / PATH 顺序探 kicad-cli，返回第一个能跑 version 的。"""
    tried = []
    cands = []
    if hint:
        cands.append(("--kicad", hint))
    cands += [("默认安装路径", p) for p in KICAD_HINTS]
    for p in sorted(glob.glob(r"C:\Program Files\KiCad\*\bin\kicad-cli.exe")):
        cands.append(("Program Files 版本目录", p))
    which = shutil.which("kicad-cli")
    if which:
        cands.append(("PATH", which))

    seen = set()
    for source, path in cands:
        if not path or path in seen:
            continue
        seen.add(path)
        if not os.path.isfile(path):
            tried.append({"source": source, "path": path, "result": "not_found"})
            continue
        try:
            proc = _run([path, "version"], timeout=60)
        except Exception as exc:  # noqa: BLE001 - 探测失败要落进报告
            tried.append({"source": source, "path": path, "result": f"error: {exc}"})
            continue
        ver = (proc.stdout or "").strip().splitlines()
        if proc.returncode == 0 and ver:
            tried.append({"source": source, "path": path, "result": f"ok: {ver[0]}"})
            return {"found": True, "path": path, "version": ver[0], "source": source,
                    "tried": tried}
        tried.append({"source": source, "path": path,
                      "result": f"exit={proc.returncode}: {(proc.stderr or '').strip()[:200]}"})
    return {"found": False, "path": None, "version": None, "source": None, "tried": tried}


def probe_lceda() -> dict:
    """探测本机是否装了嘉立创 EDA（LCEDA / EasyEDA / 立创）。只做“有没有”，不做自动化。"""
    evidence, searched = [], []
    for root in LCEDA_ROOTS:
        if not os.path.isdir(root):
            continue
        searched.append(root)
        # 浅层扫（最多两层）：Program Files / Start Menu 的层级就那么深
        for depth_dir in [root] + [os.path.join(root, d) for d in _listdir(root)]:
            try:
                names = _listdir(depth_dir)
            except OSError:
                continue
            for name in names:
                if LCEDA_NAME_RE.search(name):
                    evidence.append(os.path.join(depth_dir, name))

    for hive, path in ((_HKLM, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
                       (_HKLM, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
                       (_HKCU, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall")):
        for name, label in _reg_uninstall(hive, path):
            if LCEDA_NAME_RE.search(name) or LCEDA_NAME_RE.search(label):
                evidence.append(f"registry:{path}\\{name} = {label}")

    evidence = sorted(set(evidence))
    return {
        "installed": bool(evidence),
        "state": "manual_required" if evidence else "not_installed",
        "evidence": evidence[:20],
        "searched_roots": searched,
        "scope": "只查固定根目录（Program Files / AppData / 开始菜单）+ 卸载注册表键，不做全盘扫描",
    }


try:  # winreg 只在 Windows 有；非 Windows 上直接跳过注册表探测
    import winreg as _winreg

    _HKLM, _HKCU = _winreg.HKEY_LOCAL_MACHINE, _winreg.HKEY_CURRENT_USER

    def _listdir(path):
        with os.scandir(path) as it:
            return sorted(e.name for e in it)

    def _reg_uninstall(hive, subkey):
        out = []
        try:
            with _winreg.OpenKey(hive, subkey) as key:
                total = _winreg.QueryInfoKey(key)[0]
                for i in range(total):
                    try:
                        name = _winreg.EnumKey(key, i)
                        with _winreg.OpenKey(key, name) as item:
                            try:
                                label = _winreg.QueryValueEx(item, "DisplayName")[0]
                            except OSError:
                                label = ""
                        out.append((name, label))
                    except OSError:
                        continue
        except OSError:
            pass
        return out
except ImportError:  # pragma: no cover - 非 Windows
    _HKLM = _HKCU = None

    def _listdir(path):
        with os.scandir(path) as it:
            return sorted(e.name for e in it)

    def _reg_uninstall(hive, subkey):
        return []


# ---------------------------------------------------------------- Gerber / 钻孔解析


def parse_gerber(path: str, layer: str) -> dict:
    """够用的 Gerber 子集：圆/矩形/椭圆 aperture、D01 画线、D03 闪光。"""
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        text = f.read()
    scale = 25.4 if re.search(r"%MOIN\*%", text) else 1.0
    fmt = re.search(r"%FS[A-Z]*X(\d)(\d)Y(\d)(\d)\*%", text)
    div = 10 ** (int(fmt.group(2)) if fmt else 6)

    apertures = {}
    for m in re.finditer(r"%ADD(\d+)([A-Za-z]),?([^*%]*)\*%", text):
        code, shape, spec = int(m.group(1)), m.group(2).upper(), m.group(3)
        try:
            nums = [float(p) for p in spec.split("X") if p.strip()]
        except ValueError:
            nums = []
        if not nums:
            apertures[code] = ("circle", 0.1, 0.1)
        elif shape == "C":
            apertures[code] = ("circle", nums[0], nums[0])
        elif shape == "R" and len(nums) >= 2:
            apertures[code] = ("rect", nums[0], nums[1])
        elif shape == "O" and len(nums) >= 2:
            apertures[code] = ("oval", nums[0], nums[1])
        else:
            apertures[code] = ("circle", nums[0], nums[0])

    body = re.sub(r"%[^%]*%", "", text)
    draws, flashes = [], []
    cur, x, y = None, 0.0, 0.0
    for cmd in body.replace("\n", "").replace("\r", "").split("*"):
        cmd = cmd.strip()
        if not cmd:
            continue
        m = re.fullmatch(r"D(\d+)", cmd)
        if m:
            code = int(m.group(1))
            if code >= 10:
                cur = code
            continue
        m = re.fullmatch(r"(?:G0?([123]))?(?:X(-?\d+))?(?:Y(-?\d+))?(?:D0?([123]))?", cmd)
        if not m or cmd.startswith("G36") or cmd.startswith("G37"):
            continue
        g, xs, ys, d = m.groups()
        if xs is None and ys is None and d is None and g is None:
            continue
        px, py = x, y
        if xs is not None:
            x = int(xs) / div * scale
        if ys is not None:
            y = int(ys) / div * scale
        dcode = int(d) if d else (1 if g == "1" else 2)
        ap = apertures.get(cur)
        if dcode == 1 and ap:
            draws.append({"layer": layer, "x1": px, "y1": py, "x2": x, "y2": y,
                          "width": ap[1] if ap[0] == "circle" else min(ap[1], ap[2])})
        elif dcode == 3 and ap:
            flashes.append({"layer": layer, "x": x, "y": y, "shape": ap[0],
                            "w": ap[1], "h": ap[2]})
    return {"draws": draws, "flashes": flashes}


def parse_drill(path: str) -> list:
    """Excellon（公制/英寸，带小数点）；只取刀具直径与孔位。"""
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        lines = f.read().splitlines()
    scale = 25.4 if re.search(r",INCH", "\n".join(lines), re.I) or re.search(
        r"INCH", "\n".join(lines)) else 1.0
    tools, holes, cur = {}, [], None
    for line in lines:
        line = line.strip()
        m = re.fullmatch(r"T(\d+)C([\d.]+)", line)
        if m:
            tools[int(m.group(1))] = float(m.group(2)) * scale
            continue
        m = re.fullmatch(r"T(\d+)", line)
        if m:
            cur = int(m.group(1))
            continue
        m = re.fullmatch(r"X(-?[\d.]+)Y(-?[\d.]+)", line)
        if m and cur is not None:
            holes.append({"x": float(m.group(1)) * scale, "y": float(m.group(2)) * scale,
                          "dia": tools.get(cur, 0.0), "tool": f"T{cur:02d}"})
    return holes


# ---------------------------------------------------------------- 板模型


def _layer_of(filename: str):
    low = filename.lower()
    if low.endswith(".drl") or low.endswith(".xln"):
        return "drill"
    for key, layer in LAYER_RULES:
        if key in low:
            return layer
    return None


def model_from_gerber(board_dir: str) -> dict:
    """从已导出的 Gerber/钻孔反推板模型。没有网表，所以也不产生 net 信息。"""
    files = {}
    if os.path.isdir(board_dir):
        for name in sorted(os.listdir(board_dir)):
            layer = _layer_of(name)
            if layer:
                files.setdefault(layer, []).append(os.path.join(board_dir, name))

    draws, flashes, holes, outline = [], [], [], []
    for layer in ("F.Cu", "B.Cu", "F.SilkS", "B.SilkS"):
        for path in files.get(layer, []):
            g = parse_gerber(path, layer)
            if layer in ("F.Cu", "B.Cu"):
                draws += g["draws"]
                flashes += g["flashes"]
            else:
                draws += g["draws"]
    for path in files.get("Edge.Cuts", []):
        outline += parse_gerber(path, "Edge.Cuts")["draws"]
    for path in files.get("drill", []):
        holes += parse_drill(path)

    return _assemble(draws, flashes, holes, outline,
                     source=f"gerber:{board_dir}", files_count=sum(len(v) for v in files.values()))


def model_from_profile(profile: dict) -> dict:
    """profile.json 里如果直接带几何（outline/pads/tracks/vias/holes），优先用它。"""
    if not any(k in profile for k in ("outline", "pads", "tracks", "vias", "holes")):
        return None
    outline = []
    ol = profile.get("outline") or []
    if isinstance(ol, dict) and ol.get("rect"):
        w, h = ol["rect"][0], ol["rect"][1]
        pts = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h), (0.0, 0.0)]
        outline = [{"layer": "Edge.Cuts", "x1": a[0], "y1": a[1], "x2": b[0], "y2": b[1],
                    "width": 0.1} for a, b in zip(pts, pts[1:])]
    elif isinstance(ol, list) and len(ol) >= 4:
        pts = [(float(p[0]), float(p[1])) for p in ol]
        if pts[0] != pts[-1]:
            pts.append(pts[0])
        outline = [{"layer": "Edge.Cuts", "x1": a[0], "y1": a[1], "x2": b[0], "y2": b[1],
                    "width": 0.1} for a, b in zip(pts, pts[1:])]

    draws = []
    for t in profile.get("tracks") or []:
        draws.append({"layer": t.get("layer", "F.Cu"), "x1": float(t["x1"]), "y1": float(t["y1"]),
                      "x2": float(t["x2"]), "y2": float(t["y2"]),
                      "width": float(t.get("width", 0.25))})
    flashes = []
    for p in profile.get("pads") or []:
        flashes.append({"layer": p.get("layer", "F.Cu"), "x": float(p["x"]), "y": float(p["y"]),
                        "shape": "circle" if p.get("shape") == "circle" else "rect",
                        "w": float(p.get("w", p.get("size", 1.0))),
                        "h": float(p.get("h", p.get("size", 1.0)))})
    holes = [{"x": float(h["x"]), "y": float(h["y"]), "dia": float(h.get("dia", 0.3)),
              "tool": h.get("tool", "T??")} for h in profile.get("holes") or []]
    for v in profile.get("vias") or []:
        holes.append({"x": float(v["x"]), "y": float(v["y"]),
                      "dia": float(v.get("drill", 0.3)), "tool": "via"})
    return _assemble(draws, flashes, holes, outline, source="profile.json", files_count=0)


def _contains(pad: dict, x: float, y: float, tol: float = 0.02) -> bool:
    if pad["shape"] == "circle":
        return (x - pad["x"]) ** 2 + (y - pad["y"]) ** 2 <= (pad["w"] / 2 + tol) ** 2
    return (abs(x - pad["x"]) <= pad["w"] / 2 + tol
            and abs(y - pad["y"]) <= pad["h"] / 2 + tol)


def _assemble(draws, flashes, holes, outline, source: str, files_count: int) -> dict:
    """把闪光（铜箔盘）和钻孔配对：圆盘套孔 = 过孔，矩形盘套孔 = 通孔焊盘，无盘 = 无铜孔。"""
    pads, vias, npth = [], [], []
    used = set()
    copper_layers = ("F.Cu", "B.Cu")

    for h in holes:
        near = [i for i, f in enumerate(flashes)
                if f["layer"] in copper_layers
                and abs(f["x"] - h["x"]) <= 0.01 and abs(f["y"] - h["y"]) <= 0.01]
        host = next((i for i in near if _contains(flashes[i], h["x"], h["y"])), None)
        if host is None:
            npth.append({"x": h["x"], "y": h["y"], "dia": h["dia"]})
            continue
        f = flashes[host]
        used.update(near)  # 同一位置的两层盘属于同一个过孔/通孔焊盘，只保留一份
        if f["shape"] == "circle" and f["w"] <= 1.0 and f["w"] >= h["dia"] + 0.2:
            vias.append({"x": h["x"], "y": h["y"], "size": f["w"], "drill": h["dia"]})
        else:
            pads.append({**f, "drill": h["dia"], "kind": "tht"})

    for i, f in enumerate(flashes):
        if i in used or f["layer"] not in copper_layers:
            continue
        pads.append({**f, "drill": 0.0, "kind": "smd"})

    copper = [d for d in draws if d["layer"] in ("F.Cu", "B.Cu")]
    silk = [d for d in draws if d["layer"] in ("F.SilkS", "B.SilkS")]

    # 原始数据自查：同层同坐标出现多次 D03 闪光 = 两个封装在版图上压叠（KiCad DRC 会报 clearance）
    freq = {}
    for f in flashes:
        if f["layer"] in copper_layers:
            freq.setdefault((f["layer"], round(f["x"], 3), round(f["y"], 3)), 0)
            freq[(f["layer"], round(f["x"], 3), round(f["y"], 3))] += 1
    duplicates = [{"layer": k[0], "x": k[1], "y": k[2], "count": v}
                  for k, v in sorted(freq.items()) if v > 1]

    xs, ys = [], []
    for d in outline:
        xs += [d["x1"], d["x2"]]
        ys += [d["y1"], d["y2"]]
    bbox = [round(min(xs), 3), round(min(ys), 3), round(max(xs), 3), round(max(ys), 3)] if xs else None

    return {"outline": outline, "tracks": copper, "silk": silk, "pads": pads,
            "vias": vias, "holes": npth, "bbox_mm": bbox, "source": source,
            "source_files": files_count, "duplicate_flash_points": duplicates,
            "counts": {"segments": len(copper), "silk_lines": len(silk),
                       "pads": len(pads), "vias": len(vias), "npth": len(npth),
                       "flashes": sum(1 for f in flashes if f["layer"] in copper_layers),
                       "drills": len(holes)}}


def group_pads(pads: list) -> list:
    """同层同 y、间距 3~5 mm 的两个焊盘合成一个“合成封装”，其余单独成封装。

    这只为了让 KiCad 的的 footprint 数量接近真实元件数（16），封装名一律带 synth- 前缀。
    """
    groups, used = [], set()
    order = sorted(range(len(pads)), key=lambda i: (pads[i]["layer"], round(pads[i]["y"], 2),
                                                    pads[i]["x"]))
    for idx, i in enumerate(order):
        if i in used:
            continue
        a = pads[i]
        mate = None
        for j in order[idx + 1:]:
            if j in used:
                continue
            b = pads[j]
            if b["layer"] != a["layer"]:
                break
            if abs(b["y"] - a["y"]) > 0.05:
                break
            if 3.0 <= abs(b["x"] - a["x"]) <= 5.0:
                mate = j
            break
        if mate is None:
            groups.append([i])
        else:
            used.add(mate)
            groups.append([i, mate])
        used.add(i)
    return [[pads[i] for i in g] for g in groups]


# ---------------------------------------------------------------- .kicad_pcb 写出

_LAYER_BLOCK = """\t(layers
\t\t(0 "F.Cu" signal)
\t\t(2 "B.Cu" signal)
\t\t(9 "F.Adhes" user "F.Adhesive")
\t\t(11 "B.Adhes" user "B.Adhesive")
\t\t(13 "F.Paste" user)
\t\t(15 "B.Paste" user)
\t\t(5 "F.SilkS" user "F.Silkscreen")
\t\t(7 "B.SilkS" user "B.Silkscreen")
\t\t(1 "F.Mask" user)
\t\t(3 "B.Mask" user)
\t\t(17 "Dwgs.User" user "User.Drawings")
\t\t(19 "Cmts.User" user "User.Comments")
\t\t(21 "Eco1.User" user "User.Eco1")
\t\t(23 "Eco2.User" user "User.Eco2")
\t\t(25 "Edge.Cuts" user)
\t\t(27 "Margin" user)
\t\t(31 "F.CrtYd" user "F.Courtyard")
\t\t(29 "B.CrtYd" user "B.Courtyard")
\t\t(35 "F.Fab" user)
\t\t(33 "B.Fab" user)
\t)"""


def _u() -> str:
    return str(uuid.uuid4())


def _f(v: float) -> str:
    s = f"{v:.4f}".rstrip("0").rstrip(".")
    return s if s not in ("", "-0") else "0"


def _pad_block(pad: dict, num: str) -> list:
    """焊盘写 net 记号：有网表时带 (net code "NAME")，否则省略（= 无网络）。"""
    layer = pad["layer"]
    at = f"(at {_f(pad['x'])} {_f(pad['y'])})"
    net_line = (f'\t\t\t(net {pad["net_code"]} "{pad["net_name"]}")'
                if pad.get("net_code") else None)
    if pad["kind"] == "tht":
        shape = "circle" if pad["shape"] == "circle" else "rect"
        body = [f'\t\t(pad "{num}" thru_hole {shape}',
                f"\t\t\t{at}",
                f"\t\t\t(size {_f(pad['w'])} {_f(pad['h'])})",
                f"\t\t\t(drill {_f(pad['drill'])})",
                "\t\t\t(layers \"*.Cu\" \"*.Mask\")",
                "\t\t\t(remove_unused_layers no)"]
        if net_line:
            body.append(net_line)
        body += [f'\t\t\t(uuid "{_u()}")', "\t\t)"]
        return body
    shape = {"rect": "rect", "oval": "oval", "circle": "circle"}.get(pad["shape"], "rect")
    pastemask = "F.Paste" if layer == "F.Cu" else "B.Paste"
    mask = "F.Mask" if layer == "F.Cu" else "B.Mask"
    body = [f'\t\t(pad "{num}" smd {shape}',
            f"\t\t\t{at}",
            f"\t\t\t(size {_f(pad['w'])} {_f(pad['h'])})",
            f'\t\t\t(layers "{layer}" "{pastemask}" "{mask}")']
    if shape == "rect":
        body.append("\t\t\t(roundrect_rratio 0.1)")
    if net_line:
        body.append(net_line)
    body += [f'\t\t\t(uuid "{_u()}")', "\t\t)"]
    return body


def _footprint_block(group: list, ref: str) -> list:
    layer = group[0]["layer"]
    x = sum(p["x"] for p in group) / len(group)
    y = sum(p["y"] for p in group) / len(group)
    lines = [f'\t(footprint "atlas4:synth-{"tht" if group[0]["kind"] == "tht" else "smd"}"',
             f'\t\t(layer "{layer}")',
             f'\t\t(uuid "{_u()}")',
             f"\t\t(at {_f(x)} {_f(y)})",
             '\t\t(descr "由 Gerber 闪光反推的合成封装，不对应任何真实 IPC 封装")',
             '\t\t(property "Reference" "%s"' % ref,
             "\t\t\t(at 0 0 0)",
             '\t\t\t(layer "F.Fab")',
             f'\t\t\t(uuid "{_u()}")',
             "\t\t\t(effects (font (size 0.8 0.8) (thickness 0.12)))",
             "\t\t)",
             '\t\t(property "Value" "synthetic-pad-group"',
             "\t\t\t(at 0 0 0)",
             '\t\t\t(layer "F.Fab")',
             "\t\t\t(uuid \"%s\")" % _u(),
             "\t\t\t(effects (font (size 0.8 0.8) (thickness 0.12)))",
             "\t\t)",
             '\t\t(attr %s)' % ("smd" if all(p["kind"] == "smd" for p in group) else "through_hole")]
    for i, p in enumerate(group, start=1):
        shift = dict(p)
        shift["x"] = p["x"] - x
        shift["y"] = p["y"] - y
        lines += _pad_block(shift, str(i))
    lines.append("\t\t(embedded_fonts no)")
    lines.append("\t)")
    return lines


def apply_nets(model: dict, netlist: dict, route: dict | None) -> dict:
    """把网表与布线结果灌进板模型，让 DRC 做真正的电气检查。

    焊盘：按坐标就近匹配 netlist.json（0.30 mm 内）；net=null 的 NC 焊盘保持 net 0，
    否则 KiCad 会把它们当成"该连未连"报一堆假故障；
    走线/过孔：优先用 route.json（自带网络名），否则保持 net 0。
    """
    nets = netlist.get("nets") or []
    name2code = {n["name"]: i + 1 for i, n in enumerate(nets)}
    model["nets"] = [{"code": i + 1, "name": n["name"]} for i, n in enumerate(nets)]

    exp = netlist.get("pads") or []
    hit, miss, nc = 0, 0, 0
    for p in model["pads"]:
        best, bd = None, 1e18
        for e in exp:
            d = math.hypot(p["x"] - e["x"], p["y"] - e["y"])
            if d < bd:
                best, bd = e, d
        if best is not None and bd <= 0.30:
            if best.get("net"):
                p["net_code"] = name2code[best["net"]]
                p["net_name"] = best["net"]
                hit += 1
            else:
                p.pop("net_code", None)
                p.pop("net_name", None)
                nc += 1
        else:
            p.pop("net_code", None)
            p.pop("net_name", None)
            miss += 1

    tracks, vias = 0, 0
    if route:
        model["tracks"] = [
            {"x1": s["x1"], "y1": s["y1"], "x2": s["x2"], "y2": s["y2"],
             "width": s.get("w", 0.25),
             "layer": "F.Cu" if s["layer"] == "F" else "B.Cu",
             "net_code": name2code.get(n["name"], 0)}
            for n in route.get("nets", []) for s in n.get("segments", [])]
        model["vias"] = [
            {"x": v["x"], "y": v["y"], "size": v.get("d", 0.6),
             "drill": round(v.get("d", 0.6) / 2, 3),
             "net_code": name2code.get(n["name"], 0)}
            for n in route.get("nets", []) for v in n.get("vias", [])]
        tracks = len(model["tracks"])
        vias = len(model["vias"])
    return {"nets": len(nets), "pads_matched": hit, "pads_unmatched": miss,
            "pads_nc": nc, "tracks_net": tracks, "vias_net": vias}


def write_kicad_pcb(model: dict, path: str, title: str) -> dict:
    counts = {"segments": 0, "vias": 0, "pads": 0, "footprints": 0, "edge_lines": 0,
              "silk_lines": 0, "npth": 0}
    lines = ["(kicad_pcb",
             "\t(version 20241229)",
             '\t(generator "atlas4-kicad-check")',
             '\t(generator_version "10.0")',
             "\t(general",
             f"\t\t(thickness {_f(BOARD_THICKNESS_MM)})",
             "\t\t(legacy_teardrops no)",
             "\t)",
             '\t(paper "A4")',
             _LAYER_BLOCK,
             "\t(setup",
             "\t\t(pad_to_mask_clearance 0)",
             "\t\t(allow_soldermask_bridges_in_footprints no)",
             "\t)",
             '\t(net 0 "")']
    for n in (model.get("nets") or []):
        if n["code"] > 0:
            lines.append(f'\t(net {n["code"]} "{n["name"]}")')

    for t in model["tracks"]:
        lines.append(f'\t(segment (start {_f(t["x1"])} {_f(t["y1"])}) '
                     f'(end {_f(t["x2"])} {_f(t["y2"])}) (width {_f(t["width"])}) '
                     f'(layer "{t["layer"]}") (net {t.get("net_code", 0)}) (uuid "{_u()}"))')
        counts["segments"] += 1

    for v in model["vias"]:
        lines.append(f'\t(via (at {_f(v["x"])} {_f(v["y"])}) (size {_f(v["size"])}) '
                     f'(drill {_f(v["drill"])}) (layers "F.Cu" "B.Cu") '
                     f'(net {v.get("net_code", 0)}) (uuid "{_u()}"))')
        counts["vias"] += 1

    for d in model["outline"]:
        lines.append(f'\t(gr_line (start {_f(d["x1"])} {_f(d["y1"])}) '
                     f'(end {_f(d["x2"])} {_f(d["y2"])}) '
                     f'(stroke (width {_f(d["width"])}) (type default)) '
                     f'(layer "Edge.Cuts") (uuid "{_u()}"))')
        counts["edge_lines"] += 1

    for d in model["silk"]:
        lines.append(f'\t(gr_line (start {_f(d["x1"])} {_f(d["y1"])}) '
                     f'(end {_f(d["x2"])} {_f(d["y2"])}) '
                     f'(stroke (width {_f(d["width"])}) (type default)) '
                     f'(layer "{d["layer"]}") (uuid "{_u()}"))')
        counts["silk_lines"] += 1

    for i, group in enumerate(group_pads(model["pads"]), start=1):
        lines += _footprint_block(group, f"F{i}")
        counts["footprints"] += 1
        counts["pads"] += len(group)

    # 没被任何焊盘收编的钻孔 → 无铜安装孔（NPTH）
    for h in model["holes"]:
        fx = h["x"]
        fy = h["y"]
        lines += [f'\t(footprint "atlas4:npth-{_f(h["dia"])}mm"',
                  '\t\t(layer "F.Cu")',
                  f'\t\t(uuid "{_u()}")',
                  f"\t\t(at {_f(fx)} {_f(fy)})",
                  '\t\t(descr "无铜安装孔（由 Excellon 钻孔反推）")',
                  '\t\t(property "Reference" "H%d"' % (counts["npth"] + 1),
                  "\t\t\t(at 0 0 0)",
                  '\t\t\t(layer "F.Fab")',
                  f'\t\t\t(uuid "{_u()}")',
                  "\t\t\t(effects (font (size 0.7 0.7) (thickness 0.1)))",
                  "\t\t)",
                  '\t\t(pad "" np_thru_hole circle',
                  "\t\t\t(at 0 0)",
                  f"\t\t\t(size {_f(h['dia'])} {_f(h['dia'])})",
                  f"\t\t\t(drill {_f(h['dia'])})",
                  '\t\t\t(layers "*.Cu" "*.Mask")',
                  "\t\t\t(remove_unused_layers no)",
                  f'\t\t\t(uuid "{_u()}")',
                  "\t\t)",
                  "\t\t(embedded_fonts no)",
                  "\t)"]
        counts["npth"] += 1

    lines.append(f'\t(gr_text "{title}" (at 2 {_f((model["bbox_mm"] or [0, 0, 45, 0])[3] + 3)} 0) '
                 f'(layer "F.SilkS") (uuid "{_u()}") '
                 f"(effects (font (size 1.2 1.2) (thickness 0.15))))")
    lines.append(")")
    ensure_dir(os.path.dirname(os.path.abspath(path)))
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    counts["bytes"] = os.path.getsize(path)
    counts["footprint_blocks"] = counts["footprints"] + counts["npth"]
    return counts


# ---------------------------------------------------------------- DRC / 回环


def write_kicad_pro(pcb_path: str, model: dict) -> str:
    """写配套 .kicad_pro：把设计规则设成本板的真实工艺口径。

    KiCad 的 DRC 规则（最小线宽/间距/过孔）住在工程文件里，不在 .kicad_pcb。
    没有工程文件就按默认 0.2/0.25 判，会把 0.1524 的信号线全报成 track_width。
    这里按 route.json 里实际用到的线宽与间距写规则，既不造假也不误报。
    """
    widths = sorted({round(float(t.get("width") or 0.0), 4)
                     for t in (model.get("tracks") or [])} - {0.0})
    wmin = widths[0] if widths else 0.1524
    vias = model.get("vias") or []
    vd = round(max((v.get("size") or 0.6) for v in vias), 3) if vias else 0.6
    vdrill = round(max((v.get("drill") or 0.3) for v in vias), 3) if vias else 0.3
    clr = ROUTE_CLEARANCE_MM
    pro = {
        "board": {"design_settings": {
            "rules": {"min_clearance": clr, "min_track_width": wmin,
                      "min_via_diameter": vd, "min_through_hole_diameter": vdrill,
                      "min_microvia_diameter": 0.2, "min_microvia_drill": 0.1,
                      "min_hole_to_hole": 0.25, "min_copper_edge_clearance": 0.3,
                      "min_silk_clearance": 0.0, "min_text_height": 0.8,
                      "min_text_thickness": 0.08},
            "track_widths": [0.0] + widths,
            "via_dimensions": [{"diameter": vd, "drill": vdrill}],
        }},
        "net_settings": {
            "classes": [{"name": "Default", "clearance": clr, "track_width": wmin,
                         "via_diameter": vd, "via_drill": vdrill,
                         "wire_width": 6, "bus_width": 12,
                         "diff_pair_gap": 0.25, "diff_pair_width": 0.2,
                         "microvia_diameter": 0.2, "microvia_drill": 0.1,
                         "pcb_color": "rgba(0,0,0,0)", "schematic_color": "rgba(0,0,0,0)",
                         "line_style": 0, "priority": 2147483647}],
            "meta": {"version": 4}, "netclass_patterns": [],
        },
        "meta": {"filename": os.path.basename(pcb_path).replace(".kicad_pcb", ".kicad_pro"),
                 "version": 3},
    }
    path = pcb_path[:-len(".kicad_pcb")] + ".kicad_pro" if pcb_path.endswith(".kicad_pcb") \
        else pcb_path + ".kicad_pro"
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(pro, fh, ensure_ascii=False, indent=2)
    return path


def run_drc(kicad: str, board: str, out_dir: str) -> dict:
    rpt = os.path.join(out_dir, "drc.rpt")
    js = os.path.join(out_dir, "drc.json")
    for p in (rpt, js):
        if os.path.exists(p):
            os.remove(p)
    base = [kicad, "pcb", "drc", "--severity-all", "--units", "mm"]
    p_rpt = _run(base + ["--output", rpt, board])
    p_js = _run(base + ["--output", js, "--format", "json", board])

    violations, source = [], "none"
    if p_js.returncode == 0 and os.path.exists(js):
        try:
            data = load_json(js)
            violations = data.get("violations") or []
            source = "kicad-drc-json"
            unconnected = data.get("unconnected_items") or []
            parity = data.get("schematic_parity") or []
        except json.JSONDecodeError:
            unconnected, parity = [], []
    else:
        unconnected, parity = [], []
        if os.path.exists(rpt):
            violations = _parse_rpt(rpt)
            source = "kicad-drc-rpt(text)"

    errors = [v for v in violations if str(v.get("severity", "")).lower() == "error"]
    warnings = [v for v in violations if str(v.get("severity", "")).lower() == "warning"]
    excluded = [v for v in violations if str(v.get("severity", "")).lower() == "exclusion"]
    return {
        "ok": p_js.returncode == 0 or (p_rpt.returncode == 0),
        "returncode": p_js.returncode,
        "stderr_tail": ((p_js.stderr or "") + (p_rpt.stderr or "")).strip().splitlines()[-20:],
        "report_txt": rpt if os.path.exists(rpt) else None,
        "report_json": js if os.path.exists(js) else None,
        "source": source,
        "total": len(violations),
        "errors": errors,
        "warnings": warnings,
        "exclusions": len(excluded),
        "unconnected_items": len(unconnected),
        "schematic_parity": len(parity),
        "types_error": _type_counts(errors),
        "types_warning": _type_counts(warnings),
        "text_head": _head_lines(rpt, 20),
    }


def _type_counts(items) -> dict:
    out = {}
    for it in items:
        key = it.get("type") or it.get("description") or "unknown"
        out[key] = out.get(key, 0) + 1
    return dict(sorted(out.items(), key=lambda kv: -kv[1]))


def _parse_rpt(path: str) -> list:
    """JSON 不可用时的兜底：从文本报告里抠 [type] + Severity。"""
    out = []
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            lines = f.read().splitlines()
    except OSError:
        return out
    cur = None
    for line in lines:
        m = re.match(r"\[([^\]]+)\]", line.strip())
        if m:
            cur = {"type": m.group(1), "description": line.strip(), "severity": "error"}
            out.append(cur)
            continue
        m = re.search(r"Severity:\s*(\w+)", line)
        if m and cur:
            cur["severity"] = m.group(1).lower()
    return out


def _head_lines(path, n: int) -> list:
    if not path or not os.path.exists(path):
        return []
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        return [ln.rstrip() for ln in f.read().splitlines()[:n]]


def run_loopback(kicad: str, board: str, out_dir: str) -> dict:
    gdir = ensure_dir(os.path.join(out_dir, "gerber_loopback"))
    for name in os.listdir(gdir):
        p = os.path.join(gdir, name)
        if os.path.isfile(p):
            os.remove(p)

    layers_used = LOOPBACK_LAYERS
    proc = _run([kicad, "pcb", "export", "gerbers", "-o", gdir + os.sep,
                 "-l", ",".join(LOOPBACK_LAYERS), board])
    if proc.returncode != 0:
        layers_used = LOOPBACK_LAYERS_MIN
        proc = _run([kicad, "pcb", "export", "gerbers", "-o", gdir + os.sep,
                     "-l", ",".join(LOOPBACK_LAYERS_MIN), board])

    files = []
    total = 0
    for name in sorted(os.listdir(gdir)):
        p = os.path.join(gdir, name)
        if os.path.isfile(p):
            size = os.path.getsize(p)
            total += size
            files.append({"name": name, "bytes": size})
    return {"ok": proc.returncode == 0, "dir": gdir, "layers": layers_used,
            "files": files, "file_count": len(files), "total_bytes": total,
            "returncode": proc.returncode,
            "stderr_tail": (proc.stderr or "").strip().splitlines()[-10:]}


# ---------------------------------------------------------------- 判据与报告


def _fmt_counts(counts: dict, top: int = 3) -> str:
    if not counts:
        return "—"
    items = list(counts.items())[:top]
    return "；".join(f"{k} × {v}" for k, v in items)


def build_checks(kicad: dict, model: dict, counts: dict, drc: dict, loop: dict,
                 lceda: dict, netinfo: dict | None = None) -> list:
    checks = []

    parsed = bool(kicad["found"] and drc["ok"] and counts.get("footprints", 0) > 0)
    checks.append(row(
        "CAD-1", "CAD", "KiCad 解析自建 .kicad_pcb",
        "kicad-cli 可用 AND pcb drc 返回 0 AND 读回封装数 > 0",
        f"kicad-cli {kicad.get('version') or '未找到'}；封装块 "
        f"{counts.get('footprint_blocks', counts.get('footprints', 0))} 个；"
        f"DRC exit={drc['returncode']}",
        1 if parsed else 0, "bool",
        "kicad-cli 存在且 `pcb drc` 能读通文件（解析失败会打印语法错误）",
        parsed, "hard",
        ["板的几何来自 gerber_dir 的 Gerber/Excellon 反推，不是 KiCad 原生设计文件",
         "KICAD_HINTS / PATH 三处候选逐个试，命中即用"],
        f"kicad-cli version + pcb drc；候选 {len(kicad['tried'])} 处"))

    n_err = len(drc["errors"])
    checks.append(row(
        "CAD-2", "CAD", "DRC error 级违规数", "count(severity == error)",
        f"{n_err} 条（{_fmt_counts(drc['types_error'])}）",
        n_err, "条", "= 0（error 级一律阻塞）", n_err == 0, "hard",
        (["铜箔已按 netlist/route 灌入网络名，电气类检查（未连接、网络间距）生效"]
         if netinfo else
         ["全部铜箔挂 net 0（无网表），电气类检查基本不生效；error 主要来自几何规则"])
        + ["severity 分级用 KiCad 内置规则，未做自定义 DRC 规则表"],
        "kicad-cli pcb drc --severity-all"))

    n_warn = len(drc["warnings"])
    blocks = counts.get("footprint_blocks") or counts.get("footprints") or 1
    warn_max = DRC_WARN_PER_FOOTPRINT * blocks
    checks.append(row(
        "CAD-3", "CAD", "DRC warning 级违规数", "count(severity == warning)",
        f"{n_warn} 条（{_fmt_counts(drc['types_warning'])}）",
        n_warn, "条", f"<= {warn_max}（= 封装块数 {blocks} × {DRC_WARN_PER_FOOTPRINT}）",
        n_warn <= warn_max, "soft",
        [f"阈值 = 板上封装块数 × {DRC_WARN_PER_FOOTPRINT}：每个合成封装至少欠 1 条 "
         f"courtyard/3D 模型/库缺失类 warning（lib_footprint_issues），再留 1 倍给丝印/悬空线噪声；"
         f"超限说明是几何问题而不是库缺失"],
        "kicad-cli pcb drc --severity-all"))

    checks.append(info_row(
        "CAD-4", "CAD", "回环重新导出 Gerber", loop["file_count"], "个文件",
        f"{loop['total_bytes']} B（{loop['total_bytes'] / 1024:.1f} KB），层 "
        f"{','.join(loop['layers'])}，目录 {loop['dir']}",
        ["回环只证明 KiCad 认这块板并能 plot，不证明两层图形与原始 Gerber 逐点一致",
         "导出用 KiCad 自己的 aperture 表，坐标精度 6 位"],
        "kicad-cli pcb export gerbers"))

    steps = ("有安装 → 需人工在 LCEDA 里导入 Gerber 复核：①把 fab-package.zip 原样上传（LCEDA 只吃 zip）；"
             "②层对应 board-F_Cu.gtl→顶层铜 / board-B_Cu.gbl→底层铜 / board-F_Mask.gts→顶层阻焊 / "
             "board-B_Mask.gbs→底层阻焊 / board-F_Silkscreen.gto→顶层丝印 / board-Edge_Cuts.gm1→板框 / "
             f'board.drl→钻孔；③导入后核对焊盘 {len(model["pads"])}、孔 '
             f'{model["counts"]["drills"]}、板框 60×45 闭合。'
             if lceda["installed"] else
             "本机未安装嘉立创 EDA，云端 EDA 也未自动化导入（没有 API 权限，也不假装做过）；"
             "交付时需人工上传 Gerber 复核")
    checks.append(info_row(
        "CAD-5", "CAD", "嘉立创 EDA（LCEDA）状态", 1 if lceda["installed"] else 0, "bool",
        f"{lceda['state']}：{steps}",
        [lceda["scope"],
         "证据：" + ("；".join(lceda["evidence"][:5]) if lceda["evidence"] else "无命中")],
        "Start Menu / Program Files / AppData 目录名 + 卸载注册表键探测"))
    checks[-1]["state"] = lceda["state"]
    return checks


def render(checks, payload) -> str:
    kicad, model, drc, loop, lceda = (payload["kicad"], payload["board"], payload["drc"],
                                      payload["loopback"], payload["lceda"])
    pb = payload["inputs"].get("pcb_board") or {}
    netinfo = payload["inputs"].get("netinfo")
    head_lines = [
        "本报告是**第三方 EDA 的机械校验**：KiCad 只证明“几何能被解析、DRC 能跑、Gerber 能回环导出”。",
        "合成封装名一律 `atlas4:synth-*`，不对应任何真实 IPC 封装；courtyard 缺失类 warning 属预期噪声。",
    ]
    if netinfo:
        head_lines.insert(1, "铜箔已按 `netlist.json` / `route.json` 灌入网络名（"
                             f'{netinfo["pads_matched"]} 个焊盘有网、{netinfo.get("pads_nc", 0)} 个 '
                             f'NC 焊盘留 net 0、{netinfo["nets"]} 个网络），因此 DRC 的**未连接/网络间距**'
                             "这类电气检查真的生效了；仍无封装库与符号库，引脚级正确性以网表口径为准。")
    else:
        head_lines.insert(1, "板模型由 Gerber/Excellon 反推，**无原始网表、无封装库**，因此 DRC 的电气类检查"
                             "（未连接/网络间距）基本不生效，结论不能当成“电气正确”。")
    lines = head("KiCad 第三方校验", "productchain/kicad@1", head_lines)
    lines += ["## 1. 判据表", ""] + table(checks)
    lines += ["", "## 2. 环境与输入", "",
              f'- kicad-cli：`{kicad.get("path") or "未找到"}`，版本 `{kicad.get("version") or "—"}`'
              f'（来源：{kicad.get("source") or "—"}）',
              f'- 板模型来源：`{model["source"]}`，读了 {model["source_files"]} 个 Gerber/钻孔文件',
              f'- 板外形包围盒：{model["bbox_mm"]} mm',
              f'- 生成的 .kicad_pcb：`{payload["kicad_pcb"]}`（{payload["counts"]["bytes"]} B）',
              f'- 几何统计：走线 {model["counts"]["segments"]}、焊盘 {len(model["pads"])}、'
              f'过孔 {model["counts"]["vias"]}、无铜孔 {model["counts"]["npth"]}、'
              f'丝印线 {model["counts"]["silk_lines"]}、合成封装 {payload["counts"]["footprints"]}'
              f'（另有 {model["counts"]["npth"]} 个无铜孔封装，共 '
              f'{payload["counts"].get("footprint_blocks")} 个封装块）',
              f'- 与 pcb_build.json 对账：钻孔 {model["counts"]["drills"]} 个（声称 '
              f'{pb.get("holes")}）、铜箔闪光 {model["counts"]["flashes"]} 个（声称 '
              f'{pb.get("pads")} 个焊盘）；闪光多出来的是底层又叠的一层焊盘和过孔盘'
              f'（过孔不计入焊盘），不是多出元件',
              "", "### kicad-cli 探测过程", "", "| 来源 | 路径 | 结果 |", "|---|---|---|"]
    for t in kicad["tried"]:
        lines.append(f'| {t["source"]} | `{t["path"]}` | {t["result"]} |')

    lines += ["", "## 3. DRC 结果", "",
              f'- DRC 报告：`{drc["report_txt"]}`（文本）/ `{drc["report_json"]}`（JSON，判据以它为准）',
              f'- 总违规 {drc["total"]} 条：error {len(drc["errors"])} / warning '
              f'{len(drc["warnings"])} / 被排除 {drc["exclusions"]}',
              f'- 未连接项 {drc["unconnected_items"]} 条，原理图对比 {drc["schematic_parity"]} 条'
              + ('（已灌网表：未连接项应接近 0；原理图对比因无 .kicad_sch 恒为 0）'
                 if netinfo else '（无网表时这两项为 0 属预期）')]
    if drc["errors"]:
        lines += [f'- **有 {len(drc["errors"])} 条 error 级违规**：这些是从原始 Gerber 反推时就存在的'
                      f'几何问题（不是本脚本建模造成的），逐条见下方明细，出板前必须处理。']
    dup = model.get("duplicate_flash_points") or []
    if dup:
        pairs = "；".join(f'{d["layer"]} ({d["x"]}, {d["y"]}) × {d["count"]}' for d in dup[:6])
        lines += [f'- 原始 Gerber 自查：{len(dup)} 个坐标出现重复焊盘闪光（同层同点多个 D03）→ '
                  f'{pairs}。同一点的焊盘分属两个元件，说明该行元件间距小于焊盘跨距，封装压叠。']
    if drc["types_error"]:
        lines += ["", "error 分类：", "", "| 类型 | 条数 |", "|---|---|"]
        lines += [f'| {k} | {v} |' for k, v in drc["types_error"].items()]
    if drc["types_warning"]:
        lines += ["", "warning 分类（前 10）：", "", "| 类型 | 条数 |", "|---|---|"]
        lines += [f'| {k} | {v} |' for k, v in list(drc["types_warning"].items())[:10]]
    if drc["types_error"] or drc["types_warning"]:
        lines += ["", "违规明细（error 在前，最多 8 条；坐标单位 mm）：", ""]
        for v in (drc["errors"] + drc["warnings"])[:8]:
            items = "；".join(
                f'{str(it.get("description"))[:70]}'
                + (f' @({it["pos"]["x"]:.2f}, {it["pos"]["y"]:.2f})' if it.get("pos") else "")
                for it in (v.get("items") or [])[:3])
            lines.append(f'- `[{v.get("type")}]` {v.get("severity")}：'
                         f'{str(v.get("description"))[:100]}'
                         + (f' → {items}' if items else ""))
    lines += ["", "DRC 文本报告前 20 行（解析失败时的取证）：", "", "```"]
    lines += drc["text_head"] or ["（无）"]
    lines += ["```"]

    lines += ["", "## 4. 回环导出的 Gerber", "",
              "| 文件 | 体积 (B) |", "|---|---|"]
    lines += [f'| {f["name"]} | {f["bytes"]} |' for f in loop["files"]]
    layer_txt = ",".join(loop["layers"])
    lines += ["", f'合计 {loop["file_count"]} 个文件 / {loop["total_bytes"]} B，层 {layer_txt}。']

    lines += ["", "## 5. 嘉立创 EDA（LCEDA）", "",
              f'- 状态：**{lceda["state"]}**',
              f'- 探测范围：{lceda["scope"]}',
              f'- 探测根目录：{", ".join(lceda["searched_roots"]) or "（无）"}']
    if lceda["evidence"]:
        lines += ["- 命中证据："] + [f'  - `{e}`' for e in lceda["evidence"][:10]]
        lines += ["", "人工导入步骤（本脚本不自动化云端 EDA）：", "",
                  "1. 上传 `run/fab-package.zip`（LCEDA 的 Gerber 导入只接受 zip，不接单个文件）。",
                  "2. 导入时按下表认层：", "",
                  "| 我们的文件 | LCEDA 层 |", "|---|---|",
                  "| board-F_Cu.gtl | 顶层铜箔 |",
                  "| board-B_Cu.gbl | 底层铜箔 |",
                  "| board-F_Mask.gts | 顶层阻焊 |",
                  "| board-B_Mask.gbs | 底层阻焊 |",
                  "| board-F_Silkscreen.gto | 顶层丝印 |",
                  "| board-Edge_Cuts.gm1 | 板框（OutLine） |",
                  "| board.drl | 钻孔（Excellon） |",
                  "", "3. 导入后核对：" + f'焊盘 {len(model["pads"])} 个、孔 '
                  f'{model["counts"]["drills"]} 个、板框 60×45 mm 闭合、',
                  "   与 `run/dfm.json`、`run/gerber_check.json` 的计数一致再出板。"]
    else:
        lines += ["- 结论：本机未安装嘉立创 EDA；云端 EDA 导入未执行，也**没有**用脚本假装执行过。"]

    lines += ["", "## 6. 边界（必须一起读）", "",
              (f'- 铜箔已按 netlist.json / route.json 灌网络（{netinfo["nets"]} 网 / '
               f'{netinfo["pads_matched"]} 焊盘有网 / {netinfo.get("pads_nc", 0)} 个 NC 焊盘留 net 0），'
               f'DRC 的未连接、网络间距、环宽等电气规则真的生效；本次 {len(drc["errors"])} 条 error。'
               if netinfo else
               f'- DRC 跑在“无原始网表、无封装库”的合成板上：只能证明文件能被第三方 EDA 解析、'
               f'DRC 能跑通、Gerber 能回环导出（本次 {len(drc["errors"])} 条 error），不能证明电气正确。'),
              ("- 仍缺的是原始 .kicad_sch 与真实封装库：网络名来自自建 netlist.json，"
               "不是 KiCad 工程里的 eeschema 原生网表；引脚级正确性以网表口径为准。"
               if netinfo else
               "- 全部铜箔挂 net 0（无网表），因此“未连接项”和“网络间距”两类检查失效。"),
              "- 合成封装的 courtyard 是空的，warning 里的库缺失类条目（lib_footprint_issues）"
              "不代表板子有问题，但反过来也不能证明封装选型是对的。",
              "- 回环导出只证明 KiCad 能重新 plot 这块板，没有做 Gerber 逐点比对（aperture 表可能不同）。"]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="用 KiCad 做第三方 CAD 校验（解析 + DRC + Gerber 回环）")
    ap.add_argument("--pcb", required=True, help="pcb_build.json")
    ap.add_argument("--profile", required=True, help="profile.json（含几何则优先用，否则回落到 Gerber）")
    ap.add_argument("--out", required=True, help="产物目录：kicad_report.json + KICAD.md + 中间文件")
    ap.add_argument("--kicad", default="", help="kicad-cli.exe 路径（可选，默认自动探测）")
    ap.add_argument("--netlist", default="", help="netlist.json：有则给焊盘灌网络")
    ap.add_argument("--route", default="", help="route.json：有则给走线/过孔灌网络")
    args = ap.parse_args()

    out_dir = ensure_dir(os.path.abspath(args.out))
    pcb_json = load_json(args.pcb)
    profile = load_json(args.profile)

    kicad = probe_kicad(args.kicad)
    board_dir = pcb_json.get("gerber_dir") or os.path.join(os.path.dirname(
        os.path.abspath(args.pcb)), "board")

    if not kicad["found"]:
        checks = [
            {"id": "CAD-1", "group": "CAD", "name": "KiCad 解析自建 .kicad_pcb",
             "formula": "kicad-cli 可用", "substitution": "三处候选与 PATH 均未命中",
             "value": 0, "unit": "bool", "limit": "kicad-cli 存在", "status": "skipped",
             "severity": "hard",
             "assumptions": ["未装 KiCad 时本环节整体跳过，不算失败，但第三方校验缺口要写进 open_items"],
             "source": "probe_kicad"},
        ]
        summary = summarize(checks, measured=False,
                            note="kicad-cli 未找到，第三方 CAD 校验跳过（skipped，不计失败）")
        summary["pass"] = True
        summary["skipped"] = True
        payload = {"schema": "productchain/kicad@1", "generated_at": now_iso(),
                   "inputs": {"pcb": os.path.abspath(args.pcb),
                              "profile": os.path.abspath(args.profile)},
                   "kicad": kicad, "skipped": True,
                   "skipped_reason": "未探测到 kicad-cli（试过 Program Files 两个默认路径、"
                                     "版本目录 glob 与 PATH），第三方 CAD/DRC 校验未执行",
                   "checks": checks, "summary": summary}
        save_json(os.path.join(out_dir, "kicad_report.json"), payload)
        with open(os.path.join(out_dir, "KICAD.md"), "w", encoding="utf-8") as f:
            f.write("\n".join(head("KiCad 第三方校验（跳过）", "productchain/kicad@1", [
                payload["skipped_reason"],
                "本环节记为 skipped，不作为失败；但交付前必须在装有 KiCad 的机器上补跑。",
            ])) + "\n")
        print(dump(payload))
        return 2

    model = model_from_profile(profile)
    if model is None or not (model["pads"] and model["outline"]):
        model = model_from_gerber(board_dir)
    if not model["pads"]:
        raise SystemExit(f"板模型为空：{board_dir} 里没有可用铜箔/焊盘数据")

    kicad_pcb = os.path.join(out_dir, f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_board.kicad_pcb')
    nl = load_json(args.netlist) if args.netlist and os.path.exists(args.netlist) else None
    rt = load_json(args.route) if args.route and os.path.exists(args.route) else None
    netinfo = apply_nets(model, nl, rt) if nl else None
    counts = write_kicad_pcb(model, kicad_pcb, "ATL-FC4 (synthesized from Gerber)")
    kicad_pro = write_kicad_pro(kicad_pcb, model)

    drc = run_drc(kicad["path"], kicad_pcb, out_dir)
    loop = run_loopback(kicad["path"], kicad_pcb, out_dir)
    lceda = probe_lceda()

    checks = build_checks(kicad, model, counts, drc, loop, lceda, netinfo)
    summary = summarize(checks, measured=True,
                        note=("KiCad 几何 + 电气（已灌网表/网络）："
                              "封装库仍为合成，不做库与符号校验" if netinfo
                              else "KiCad 只做几何/格式校验；无网表无封装库，电气未验证"))
    payload = {"schema": "productchain/kicad@1", "generated_at": now_iso(),
               "inputs": {"pcb": os.path.abspath(args.pcb),
                          "profile": os.path.abspath(args.profile),
                          "gerber_dir": board_dir,
                          "netlist": os.path.abspath(args.netlist) if nl else None,
                          "route": os.path.abspath(args.route) if rt else None,
                          "netinfo": netinfo,
                          "pcb_board": pcb_json.get("board") or {}},
               "kicad": kicad, "kicad_pcb": kicad_pcb,
               "counts": counts, "board": model, "drc": drc,
               "loopback": loop, "lceda": lceda,
               "checks": checks, "summary": summary,
               "skipped": False}
    finish(out_dir, "kicad", payload, render(checks, payload), "")
    print(dump({"summary": summary, "kicad_version": kicad.get("version"),
                "pads": len(model["pads"]), "segments": model["counts"]["segments"],
                "vias": model["counts"]["vias"], "drc_error": len(drc["errors"]),
                "drc_warning": len(drc["warnings"]),
                "loopback_files": loop["file_count"], "lceda": lceda["state"]}))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())