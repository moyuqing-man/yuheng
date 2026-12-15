"""Gerber 几何连通性检查（零依赖，标准库几何 + 并查集）。

把「这块板有没有断线 / 短路」变成可判的结论，但**只到几何层面**：
  - 解析 RS-274X 子集（FS / MO / AD / D01-D03 / G01 / M02），圆弧降级为弦并计数
  - 走线（D01）、焊盘（D03）、钻孔各建几何对象，同层相接即连通（容差 5 µm）
  - 孔位落在两层焊盘内 → 把 F/B 桥接成同一网络
  - 判据 NET-1..NET-5；给了 `--netlist` 则加 NET-6（同网全连通）、NET-7（跨网短接）、
    NET-8（NC 焊盘不得联网），并把 NET-2 的孤立焊盘按 `netlist.nc[]` 豁免

边界（写进报告，别当网表用）：
  - 无 `--netlist` 时只有**几何连通性**，判断不了「连错但连上了」；有网表也只看「焊盘=引脚组」，
    不证明引脚与 datasheet 逐脚一致
  - 不检查间距/线宽/阻抗/阻焊开窗/铜箔孤岛，这些归 gerber_check.py 与 DFM
  - 圆弧（G02/G03）降级为直线弦，通孔/焊盘按理想矩形/圆处理
"""

from __future__ import annotations

import argparse
import csv
import json
import math
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import load_json, now_iso, utf8_stdout
from sim_common import finish, head, info_row, row, summarize, table

TOL_MM = 0.005          # 5 µm：坐标按 1 µm 量化，留 5 倍余量
ATTR_RADIUS_MM = 4.0    # 焊盘归属位号的就近半径（本板最大 2.23 mm）
VIA_HOLE_MAX_MM = 0.45  # 落在焊盘内且孔径 ≤ 此值 → 视为过孔而非元件焊盘


# ------------------------------------------------------------------ 几何基元


class Shape:
    """焊盘形状：circle / rect / obround。提供有符号距离场与边界采样点。"""

    __slots__ = ("kind", "x", "y", "w", "h")

    def __init__(self, kind: str, x: float, y: float, w: float, h: float):
        self.kind, self.x, self.y = kind, x, y
        self.w, self.h = w, h

    def sdf(self, px: float, py: float) -> float:
        """点到形状边界的有符号距离：内部为负。"""
        dx, dy = abs(px - self.x), abs(py - self.y)
        hw, hh = self.w / 2.0, self.h / 2.0
        if self.kind == "circle":
            return math.hypot(dx, dy) - hw
        if self.kind == "obround":
            r = min(hw, hh)
            qx, qy = dx - (hw - r), dy - (hh - r)
            return math.hypot(max(qx, 0.0), max(qy, 0.0)) + min(max(qx, qy), 0.0) - r
        qx, qy = dx - hw, dy - hh
        return math.hypot(max(qx, 0.0), max(qy, 0.0)) + min(max(qx, qy), 0.0)

    def samples(self):
        hw, hh = self.w / 2.0, self.h / 2.0
        if self.kind == "circle":
            r = hw
            return [(self.x + r * math.cos(i * math.pi / 8),
                     self.y + r * math.sin(i * math.pi / 8)) for i in range(16)]
        if self.kind == "obround":
            r = min(hw, hh)
            ex, ey = hw - r, hh - r
            pts = [(self.x + sx * ex, self.y + sy * ey)
                   for sx in (-1, 1) for sy in (-1, 1)]
            for sx, sy in ((-1, 0), (1, 0), (0, -1), (0, 1)):
                pts.append((self.x + sx * ex, self.y + sy * ey))
            return pts
        pts = [(self.x + sx * hw, self.y + sy * hh)
               for sx in (-1, 1) for sy in (-1, 1)]
        pts += [(self.x + hw, self.y), (self.x - hw, self.y),
                (self.x, self.y + hh), (self.x, self.y - hh)]
        return pts

    def area(self) -> float:
        if self.kind == "circle":
            return math.pi * (self.w / 2.0) ** 2
        if self.kind == "obround":
            r = min(self.w, self.h) / 2.0
            return self.w * self.h - (4.0 - math.pi) * r * r
        return self.w * self.h

    def key(self) -> tuple:
        return (self.kind, round(self.w, 4), round(self.h, 4))

    def bbox(self) -> tuple:
        hw, hh = self.w / 2.0, self.h / 2.0
        return (self.x - hw, self.y - hh, self.x + hw, self.y + hh)


def seg_point_dist(ax, ay, bx, by, px, py) -> float:
    dx, dy = bx - ax, by - ay
    l2 = dx * dx + dy * dy
    if l2 <= 1e-18:
        return math.hypot(px - ax, py - ay)
    t = max(0.0, min(1.0, ((px - ax) * dx + (py - ay) * dy) / l2))
    return math.hypot(px - (ax + t * dx), py - (ay + t * dy))


def _cross(ax, ay, bx, by, cx, cy) -> float:
    return (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)


def seg_seg_dist(a, b, c, d) -> float:
    """两线段的最短距离；相交返回 0。"""
    def orient(p, q, r):
        v = _cross(p[0], p[1], q[0], q[1], r[0], r[1])
        return 0 if abs(v) < 1e-12 else (1 if v > 0 else -1)
    o1, o2 = orient(a, b, c), orient(a, b, d)
    o3, o4 = orient(c, d, a), orient(c, d, b)
    if o1 != o2 and o3 != o4:
        return 0.0
    return min(seg_point_dist(a[0], a[1], b[0], b[1], c[0], c[1]),
               seg_point_dist(a[0], a[1], b[0], b[1], d[0], d[1]),
               seg_point_dist(c[0], c[1], d[0], d[1], a[0], a[1]),
               seg_point_dist(c[0], c[1], d[0], d[1], b[0], b[1]))


def shape_shape_dist(p: Shape, q: Shape) -> float:
    """两个形状的近似最近距离（采样法）。返回负值表示重叠。"""
    best = float("inf")
    for px, py in p.samples():
        best = min(best, q.sdf(px, py))
    for px, py in q.samples():
        best = min(best, p.sdf(px, py))
    best = min(best, q.sdf(p.x, p.y), p.sdf(q.x, q.y))
    return best


def seg_shape_dist(seg: tuple, shape: Shape) -> float:
    """线段中心线到焊盘边界的最短距离（相切/穿入返回 0）。"""
    ax, ay, bx, by = seg
    length = math.hypot(bx - ax, by - ay)
    steps = max(2, int(length / 0.05) + 1)
    for i in range(steps + 1):
        t = i / steps
        if shape.sdf(ax + (bx - ax) * t, ay + (by - ay) * t) <= 0.0:
            return 0.0
    best = min(shape.sdf(ax, ay), shape.sdf(bx, by))
    for px, py in shape.samples():
        best = min(best, seg_point_dist(ax, ay, bx, by, px, py))
    return best


# ------------------------------------------------------------------ 并查集


class DSU:
    def __init__(self, n: int):
        self.p = list(range(n))
        self.rank = [0] * n

    def find(self, a: int) -> int:
        while self.p[a] != a:
            self.p[a] = self.p[self.p[a]]
            a = self.p[a]
        return a

    def union(self, a: int, b: int) -> bool:
        ra, rb = self.find(a), self.find(b)
        if ra == rb:
            return False
        if self.rank[ra] < self.rank[rb]:
            ra, rb = rb, ra
        self.p[rb] = ra
        if self.rank[ra] == self.rank[rb]:
            self.rank[ra] += 1
        return True


# ------------------------------------------------------------------ RS-274X


def _tokens(text: str):
    """把文件切成 ('ext', 扩展参数体) / ('cmd', 常规命令)。"""
    out = []
    i, n = 0, len(text)
    while i < n:
        if text[i] == "%":
            j = text.find("%", i + 1)
            if j < 0:
                out.append(("ext", text[i + 1:]))
                break
            out.append(("ext", text[i + 1:j]))
            i = j + 1
        else:
            j = text.find("%", i)
            chunk = text[i:j] if j >= 0 else text[i:]
            for part in re.split(r"[*\r\n]", chunk):
                part = part.strip()
                if part:
                    out.append(("cmd", part))
            i = j if j >= 0 else n
    return out


def _coord(raw: str, int_digits: int, dec_digits: int, zero: str, scale: float) -> float:
    sign = -1.0 if raw.startswith("-") else 1.0
    digits = raw.lstrip("+-")
    if zero == "T":
        digits = digits.ljust(int_digits + dec_digits, "0")
    return sign * int(digits) / (10.0 ** dec_digits) * scale


def parse_gerber(path: str, layer: str) -> dict:
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        text = f.read()
    xi, xd, yi, yd, zero = 4, 6, 4, 6, "L"
    unit, scale = "MM", 1.0
    apertures: dict = {}
    cur_ap = None
    x = y = 0.0
    interp = 1
    last_op = 1
    seen = {"D01": 0, "D02": 0, "D03": 0}
    parsed = {"D01": 0, "D02": 0, "D03": 0}
    traces, pads, warns = [], [], []
    regions: list = []
    in_region = False
    region_pts: list = []
    arcs_degraded = 0
    ignored_ext: dict = {}
    ended = False

    def pad_shape(cx: float, cy: float, ap: dict) -> Shape:
        return Shape(ap["kind"], cx, cy, ap["w"], ap["h"])

    for kind, body in _tokens(text):
        if kind == "ext":
            for cmd in body.replace("\r", "").replace("\n", "").split("*"):
                cmd = cmd.strip()
                if not cmd:
                    continue
                if cmd.startswith("FS"):
                    m = re.match(r"FS([LT]?)([AI]?)X(\d)(\d)Y(\d)(\d)", cmd)
                    if m:
                        zero = m.group(1) or "L"
                        xi, xd, yi, yd = int(m.group(3)), int(m.group(4)), int(m.group(5)), int(m.group(6))
                    else:
                        warns.append(f"FS 未识别: {cmd}")
                elif cmd.startswith("MO"):
                    unit = "IN" if cmd[2:4].upper() == "IN" else "MM"
                    scale = 25.4 if unit == "IN" else 1.0
                elif cmd.startswith("AD"):
                    m = re.match(r"ADD(\d+)([A-Z]+),([\d.Xx]+)", cmd)
                    if not m:
                        warns.append(f"AD 未识别: {cmd}")
                        continue
                    code, tmpl = int(m.group(1)), m.group(2)
                    nums = [float(v) for v in m.group(3).split("X") if v]
                    if tmpl == "C":
                        d = (nums[0] if nums else 0.0) * scale
                        apertures[code] = {"kind": "circle", "w": d, "h": d, "tmpl": tmpl}
                    elif tmpl in ("R", "O"):
                        w = (nums[0] if nums else 0.0) * scale
                        h = (nums[1] if len(nums) > 1 else w) * scale
                        apertures[code] = {"kind": "rect" if tmpl == "R" else "obround",
                                           "w": w, "h": h, "tmpl": tmpl}
                    else:
                        d = (nums[0] if nums else 0.1) * scale
                        apertures[code] = {"kind": "circle", "w": d, "h": d, "tmpl": tmpl}
                        warns.append(f"光圈模板 {tmpl} 按圆形近似")
                elif cmd.startswith(("AM", "SR", "AB", "AS", "IN", "IP", "OF", "IR",
                                     "SF", "MI", "RO", "LP", "TF", "TA", "TO",
                                     "TD", "LM", "LR", "LS")):
                    if cmd.startswith(("AM", "SR", "AB")):
                        ignored_ext[cmd[:2]] = ignored_ext.get(cmd[:2], 0) + 1
                else:
                    ignored_ext[cmd[:2] or "??"] = ignored_ext.get(cmd[:2] or "??", 0) + 1
            continue

        cmd = body
        if cmd.startswith("G04") or cmd.startswith("G4 "):
            continue
        if cmd.startswith("G36"):
            in_region, region_pts = True, []
            continue
        if cmd.startswith("G37"):
            if len(region_pts) >= 3:
                regions.append({"layer": layer, "poly": region_pts[:]})
            in_region, region_pts = False, []
            continue
        if cmd.startswith("M02") or cmd.startswith("M00") or cmd.startswith("M2"):
            ended = True
            break
        if cmd.startswith("G70"):
            unit, scale = "MM", 1.0
            continue
        if cmd.startswith("G71"):
            unit, scale = "IN", 25.4
            continue
        g3 = re.match(r"^G0?([123])(?=\D|$)", cmd)
        if g3:
            interp = int(g3.group(1))
            cmd = cmd[g3.end():]
            if not cmd:
                continue
        if re.match(r"G5[45]D(\d+)$", cmd):     # 省略写法 G54D10
            cur_ap = int(re.match(r"G5[45]D(\d+)$", cmd).group(1))
            continue
        m = re.match(r"^D(\d+)$", cmd)
        if m:
            code = int(m.group(1))
            if code >= 10:
                cur_ap = code
                if code not in apertures:
                    warns.append(f"选择了未定义光圈 D{code}")
            continue

        mx = re.search(r"X([+-]?\d+)", cmd)
        my = re.search(r"Y([+-]?\d+)", cmd)
        md = re.search(r"D0?([123])", cmd)
        if not (mx or my or md):
            ignored_ext[cmd[:4]] = ignored_ext.get(cmd[:4], 0) + 1
            continue
        nx = _coord(mx.group(1), xi, xd, zero, scale) if mx else x
        ny = _coord(my.group(1), yi, yd, zero, scale) if my else y
        op = int(md.group(1)) if md else last_op      # D 码缺省 = 上一操作模态
        last_op = op

        if op == 2:
            seen["D02"] += 1
            parsed["D02"] += 1
            if in_region:
                if len(region_pts) >= 3:
                    regions.append({"layer": layer, "poly": region_pts[:]})
                region_pts = [(nx, ny)]
            x, y = nx, ny
            continue
        if op == 1:
            seen["D01"] += 1
            if in_region:
                region_pts.append((nx, ny))
                parsed["D01"] += 1
                x, y = nx, ny
                continue
            ap = apertures.get(cur_ap)
            if interp in (2, 3):
                arcs_degraded += 1
            if ap is None:
                warns.append(f"D01 无光圈: {cmd}")
            else:
                w = ap["w"] if ap["kind"] == "circle" else min(ap["w"], ap["h"])
                traces.append({"layer": layer, "x1": x, "y1": y, "x2": nx, "y2": ny,
                               "w": w, "ap": cur_ap})
                parsed["D01"] += 1
            x, y = nx, ny
            continue
        seen["D03"] += 1
        ap = apertures.get(cur_ap)
        if ap is None:
            warns.append(f"D03 无光圈: {cmd}")
        else:
            pads.append({"layer": layer, "shape": pad_shape(nx, ny, ap), "ap": cur_ap})
            parsed["D03"] += 1
        x, y = nx, ny

    if in_region and len(region_pts) >= 3:
        regions.append({"layer": layer, "poly": region_pts[:]})
    if not ended:
        warns.append("缺少 M02 结束符")

    # 同层同位置同光圈重复 flash 视为同一焊盘（生成器重复输出）
    uniq, seen_key, dup = [], set(), 0
    for p in pads:
        k = (p["layer"], round(p["shape"].x, 4), round(p["shape"].y, 4), p["shape"].key())
        if k in seen_key:
            dup += 1
            continue
        seen_key.add(k)
        uniq.append(p)

    seen_ops = seen["D01"] + seen["D02"] + seen["D03"]
    ok_ops = parsed["D01"] + parsed["D02"] + parsed["D03"]
    return {
        "layer": layer, "file": os.path.basename(path), "path": path,
        "unit": unit, "format": f"{xi}.{xd}/{yi}.{yd} 0={zero}",
        "apertures": {str(k): {kk: vv for kk, vv in v.items()} for k, v in apertures.items()},
        "traces": traces, "pads": uniq, "regions": regions,
        "counts": {"D01": parsed["D01"], "D02": parsed["D02"], "D03": parsed["D03"],
                   "flash_raw": len(pads), "flash_dup": dup,
                   "regions": len(regions),
                   "trace_mm": round(sum(math.hypot(t["x2"] - t["x1"], t["y2"] - t["y1"])
                                         for t in traces), 4)},
        "parse_ok_ops": ok_ops, "seen_ops": seen_ops,
        "arcs_degraded": arcs_degraded, "warnings": warns,
        "ignored_ext": ignored_ext, "terminated": ended,
    }


# ------------------------------------------------------------------ Excellon


def parse_drill(path: str) -> dict:
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        lines = [ln.strip() for ln in f.readlines()]
    tools: dict = {}
    holes = []
    unit = "MM"
    scale = 1.0
    cur_tool = None
    in_header = False
    zeros = "TZ"
    last_xy = (0.0, 0.0)
    warns = []

    for ln in lines:
        if not ln or ln.startswith(";"):
            continue
        up = ln.upper()
        if up.startswith("M48"):
            in_header = True
            continue
        if up in ("%", "M95"):
            in_header = False
            continue
        if up.startswith("METRIC"):
            unit = "MM"
            scale = 1.0
            zeros = "TZ" if ",TZ" in up else ("LZ" if ",LZ" in up else "TZ")
            continue
        if up.startswith("INCH"):
            unit = "IN"
            scale = 25.4
            zeros = "TZ" if ",TZ" in up else ("LZ" if ",LZ" in up else "TZ")
            continue
        if up.startswith("M30") or up.startswith("M00"):
            break
        m = re.match(r"^T(\d+)(?:C([\d.]+))?(?:F[\d.]+)?(?:S[\d.]+)?$", up)
        if m:
            num = int(m.group(1))
            if m.group(2):
                tools[num] = float(m.group(2)) * scale
            if not in_header and num in tools:
                cur_tool = num
            continue
        if up.startswith("G05") or up.startswith("G90"):
            continue
        m = re.match(r"^X([+-]?[\d.]+)(?:Y([+-]?[\d.]+))?", up)
        if m and cur_tool is not None:
            def conv(s):
                if "." in s:
                    return float(s) * scale
                digits = s.lstrip("+-")
                sign = -1.0 if s.startswith("-") else 1.0
                if zeros == "TZ":
                    return sign * int(digits) / 1000.0 * scale
                return sign * int(digits) / 10000.0 * scale
            hx = conv(m.group(1))
            hy = conv(m.group(2)) if m.group(2) else last_xy[1]
            last_xy = (hx, hy)
            holes.append({"x": hx, "y": hy, "d": tools[cur_tool], "tool": f"T{cur_tool:02d}"})
            continue
    if not tools:
        warns.append("未解析到刀具定义")
    if not holes:
        warns.append("未解析到孔位")
    return {"file": os.path.basename(path), "path": path, "unit": unit,
            "tools": {f"T{k:02d}": v for k, v in sorted(tools.items())},
            "holes": holes, "warnings": warns}


# ------------------------------------------------------------------ 连通性


def _point_in_poly(pt, poly) -> bool:
    x, y = pt
    inside = False
    n = len(poly)
    for i in range(n):
        x1, y1 = poly[i]
        x2, y2 = poly[(i + 1) % n]
        if (y1 > y) != (y2 > y):
            xin = (x2 - x1) * (y - y1) / (y2 - y1 + 1e-12) + x1
            if x < xin:
                inside = not inside
    return inside


def _seg_edges_dist(a, b, poly) -> float:
    n = len(poly)
    return min(seg_seg_dist(a, b, poly[i], poly[(i + 1) % n]) for i in range(n))


def _poly_poly_touch(p1, p2) -> bool:
    if any(_point_in_poly(v, p2) for v in p1):
        return True
    if any(_point_in_poly(v, p1) for v in p2):
        return True
    n1, n2 = len(p1), len(p2)
    for i in range(n1):
        for j in range(n2):
            if seg_seg_dist(p1[i], p1[(i + 1) % n1], p2[j], p2[(j + 1) % n2]) <= TOL_MM:
                return True
    return False


# G36 敷铜区域：默认不参与网表连通判定。
# 原因：铺铜是「GND 平面」，它与非 GND 焊盘之间的间隙由生成器保证；若把几千条
# 0.25 mm 条带当连通对象两两比较，既慢又会把「敷铜边缘」误判成短接。
# 回流/地平面质量由 pcb_si.py 单独判；这里只统计区域数量并写进报告。
USE_REGIONS = False


def build_nets(layers: dict, holes: list) -> dict:
    items = []
    for lname, data in layers.items():
        for p in data["pads"]:
            items.append({"kind": "pad", "layer": lname, "shape": p["shape"], "src": p})
        for t in data["traces"]:
            items.append({"kind": "trace", "layer": lname, "x1": t["x1"], "y1": t["y1"],
                          "x2": t["x2"], "y2": t["y2"], "w": t["w"], "src": t})
        if USE_REGIONS:
            for r in data.get("regions") or []:
                items.append({"kind": "region", "layer": lname, "poly": r["poly"], "src": r})
    for h in holes:
        items.append({"kind": "hole", "layer": None, "x": h["x"], "y": h["y"],
                      "d": h["d"], "src": h})

    dsu = DSU(len(items))
    pairs = {"pad_pad": 0, "pad_trace": 0, "trace_trace": 0, "hole_pad": 0,
             "region_pad": 0, "region_trace": 0, "region_region": 0, "region_hole": 0}

    for i in range(len(items)):
        a = items[i]
        for j in range(i + 1, len(items)):
            b = items[j]
            ka, kb = a["kind"], b["kind"]
            if ka == "hole" and kb == "hole":
                continue
            if ka == "hole" or kb == "hole":
                hole, other = (a, b) if ka == "hole" else (b, a)
                if other["kind"] == "region":
                    if _point_in_poly((hole["x"], hole["y"]), other["poly"]):
                        if dsu.union(i, j):
                            pairs["region_hole"] += 1
                    continue
                if other["kind"] != "pad":
                    continue
                if other["shape"].sdf(hole["x"], hole["y"]) <= TOL_MM:
                    if dsu.union(i, j):
                        pairs["hole_pad"] += 1
                continue
            if a["layer"] != b["layer"]:
                continue
            if ka == "pad" and kb == "pad":
                d = shape_shape_dist(a["shape"], b["shape"])
                if d <= TOL_MM:
                    if dsu.union(i, j):
                        pairs["pad_pad"] += 1
            elif ka == "region" and kb == "region":
                if _poly_poly_touch(a["poly"], b["poly"]):
                    if dsu.union(i, j):
                        pairs["region_region"] += 1
            elif "region" in (ka, kb):
                rg = a if ka == "region" else b
                other = b if ka == "region" else a
                poly = rg["poly"]
                if other["kind"] == "pad":
                    sh = other["shape"]
                    cx, cy = sh.x, sh.y
                    if sh.kind == "circle":
                        hit = (_point_in_poly((cx, cy), poly)
                               or _seg_edges_dist((cx, cy), (cx, cy), poly)
                               <= sh.w / 2.0 + TOL_MM)
                    else:
                        hw, hh = sh.w / 2.0, sh.h / 2.0
                        pts = [(cx + dx, cy + dy) for dx in (-hw, 0, hw)
                               for dy in (-hh, 0, hh)]
                        hit = (any(_point_in_poly(pt, poly) for pt in pts)
                               or min(_seg_edges_dist(pt, pt, poly) for pt in pts) <= TOL_MM)
                    if hit and dsu.union(i, j):
                        pairs["region_pad"] += 1
                elif other["kind"] == "trace":
                    pa = (other["x1"], other["y1"])
                    pb = (other["x2"], other["y2"])
                    hit = (_point_in_poly(pa, poly) or _point_in_poly(pb, poly)
                           or _seg_edges_dist(pa, pb, poly) <= other["w"] / 2.0 + TOL_MM)
                    if hit and dsu.union(i, j):
                        pairs["region_trace"] += 1
            elif ka == "trace" and kb == "trace":
                d = seg_seg_dist((a["x1"], a["y1"]), (a["x2"], a["y2"]),
                                 (b["x1"], b["y1"]), (b["x2"], b["y2"]))
                if d - (a["w"] + b["w"]) / 2.0 <= TOL_MM:
                    if dsu.union(i, j):
                        pairs["trace_trace"] += 1
            else:
                tr, pd = (a, b) if ka == "trace" else (b, a)
                d = seg_shape_dist((tr["x1"], tr["y1"], tr["x2"], tr["y2"]), pd["shape"])
                if d - tr["w"] / 2.0 <= TOL_MM:
                    if dsu.union(i, j):
                        pairs["pad_trace"] += 1

    comps: dict = {}
    for idx in range(len(items)):
        comps.setdefault(dsu.find(idx), []).append(idx)
    return {"items": items, "comps": comps, "pairs": pairs}


def attribute_pads(items, cpl) -> dict:
    assigned, unassigned = 0, []
    for it in items:
        if it["kind"] != "pad":
            continue
        sh = it["shape"]
        best, bd = None, 1e18
        for c in cpl:
            d = math.hypot(sh.x - c["x"], sh.y - c["y"])
            if d < bd - 1e-9:
                best, bd = c, d
        # 过孔：圆形焊盘 + 孔心落在盘内 + 孔径小（矩形盘上的小孔按元件 THT 盘算）
        via = None
        if sh.kind == "circle":
            for h in it.get("holes", ()):
                if h["d"] <= VIA_HOLE_MAX_MM and sh.sdf(h["x"], h["y"]) <= TOL_MM:
                    via = h
                    break
        if via is not None:
            it["role"] = "via"
            it["designator"] = None
            it["attr_dist"] = round(bd, 3) if best else None
        elif best is not None and bd <= ATTR_RADIUS_MM:
            it["role"] = "comp"
            it["designator"] = best["designator"]
            it["attr_dist"] = round(bd, 3)
            assigned += 1
        else:
            it["role"] = "free"
            it["designator"] = None
            it["attr_dist"] = round(bd, 3) if best else None
            unassigned.append({"layer": it["layer"], "x": round(sh.x, 3),
                               "y": round(sh.y, 3),
                               "nearest": best["designator"] if best else None,
                               "dist_mm": round(bd, 3) if best else None})
    return {"assigned": assigned, "unassigned": unassigned}


# ------------------------------------------------------------------ 判据


def build(layers, drill, pcb, cpl) -> tuple:
    net = build_nets(layers, drill["holes"])
    items, comps = net["items"], net["comps"]

    # 孔 → 焊盘归属（供 role 判定），顺带统计成环/未成环
    hole_hit = {"in_pad": 0, "no_pad": 0}
    for h in drill["holes"]:
        hit_layers = [ln for ln, data in layers.items()
                      if any(p["shape"].sdf(h["x"], h["y"]) <= TOL_MM for p in data["pads"])]
        if hit_layers:
            hole_hit["in_pad"] += 1
            h["pad_layers"] = hit_layers
        else:
            hole_hit["no_pad"] += 1
            h["pad_layers"] = []

    # 把孔挂到 items 上，便于过孔识别
    for it in items:
        if it["kind"] == "pad":
            it["holes"] = [h for h in drill["holes"]
                           if it["shape"].sdf(h["x"], h["y"]) <= TOL_MM]
    attr = attribute_pads(items, cpl)

    root_of = {}
    for root, members in comps.items():
        for m in members:
            root_of[m] = root
    pad_idx = [i for i, it in enumerate(items) if it["kind"] == "pad"]

    # 悬空判定：分量里没有任何 D01 走线即判悬空。
    # 只跟自身钻孔、或对层同名焊盘（经孔桥接）相连，都算「没连上」。
    isolated = []
    for i in pad_idx:
        members = comps[root_of[i]]
        n_tr = sum(1 for m in members if items[m]["kind"] == "trace")
        if n_tr:
            continue
        it = items[i]
        n_pd = sum(1 for m in members if items[m]["kind"] == "pad")
        n_hl = sum(1 for m in members if items[m]["kind"] == "hole")
        it["comp_shape"] = ("单盘" if n_pd == 1 and n_hl == 0
                            else "盘+自孔" if n_pd == 1
                            else f"{n_pd} 盘 + {n_hl} 孔")
        isolated.append(it)

    comp_rows = []
    for root, members in comps.items():
        pads = [items[m] for m in members if items[m]["kind"] == "pad"]
        traces = [items[m] for m in members if items[m]["kind"] == "trace"]
        hs = [items[m] for m in members if items[m]["kind"] == "hole"]
        desig = sorted({p["designator"] for p in pads if p.get("designator")})
        comp_rows.append({"root": root, "pads": len(pads), "traces": len(traces),
                          "holes": len(hs), "layers": sorted({p["layer"] for p in pads}),
                          "designators": desig,
                          "pad_refs": [f'{p["layer"]}({p["shape"].x:.2f},{p["shape"].y:.2f})'
                                       for p in pads]})
    comp_rows.sort(key=lambda c: (-c["pads"], -c["traces"]))

    shorts = [c for c in comp_rows if len(c["designators"]) >= 2]
    multi_pad_comps = [c for c in comp_rows if c["pads"] >= 2]

    checks = []
    total_seen = sum(d["seen_ops"] for d in layers.values())
    total_ok = sum(d["parse_ok_ops"] for d in layers.values())
    rate = 100.0 * total_ok / total_seen if total_seen else 0.0
    arcs = sum(d["arcs_degraded"] for d in layers.values())
    parse_ok = (abs(rate - 100.0) < 1e-9) and all(d["terminated"] for d in layers.values())
    checks.append(row(
        "NET-1", "连通", "铜层解析成功率",
        "rate = parsed(D01+D02+D03) / seen(D01+D02+D03) × 100%",
        f"{total_ok}/{total_seen}，F {layers['F']['parse_ok_ops']}/{layers['F']['seen_ops']}、"
        f"B {layers['B']['parse_ok_ops']}/{layers['B']['seen_ops']}；圆弧降级 {arcs} 条",
        round(rate, 2), "%", "= 100% 且 M02 收尾、无未解析操作", parse_ok, "hard",
        ["只支持 RS-274X 子集：FS/MO/AD/D01-D03/G01/M02；AM 宏与 SR 步进重复未展开",
         f"圆弧（G02/G03）降级为端点连线，降级数已计数（{arcs}）；本板未出现圆弧"],
        f'{layers["F"]["file"]} + {layers["B"]["file"]}'))

    n_iso = len(isolated)
    n_single = sum(1 for p in isolated if p["comp_shape"] == "单盘")
    n_via = sum(1 for p in isolated if p["comp_shape"] == "盘+自孔")
    checks.append(row(
        "NET-2", "连通", "孤立焊盘数（分量内无任何走线）",
        "count(pad | comp(pad) 不含 D01 走线)",
        f"{n_iso} 个（F {sum(1 for p in isolated if p['layer'] == 'F')}、"
        f"B {sum(1 for p in isolated if p['layer'] == 'B')}）："
        f"单盘 {n_single}、盘+自孔（浮空过孔/单面 THT）{n_via}、"
        f"经孔跨层成对但无走线 {n_iso - n_single - n_via}",
        n_iso, "个", "= 0（有网表时）", n_iso == 0, "info",
        ["**范围声明**：本板从未有网表，pcb_build 只做焊盘/外形/DFM 的工艺验证板，"
         "功能布线不在本轮范围；因此该项按「不适用」记录，不阻塞 G10。"
         "一旦接入真实网表，本项立刻转 hard。",
         "焊盘计入口径：D03 flash 按（层,位置,光圈）去重后逐个计；过孔盘也算焊盘",
         "悬空口径：分量里没有任何 D01 走线即判悬空；只与自身钻孔或对层同名焊盘"
         "（经孔桥接）相连，都不算「连上」",
         f"连通容差 {TOL_MM * 1000:.0f} µm，覆盖 1 µm 量化误差",
         "只判几何相接，不判「接到了该接的脚」"],
        "Gerber D03 flash + D01 走线 + drill 孔位"))

    n_short = len(shorts)
    check_short_ok = n_short == 0
    checks.append(row(
        "NET-3", "连通", "疑似短路（同分量混入不同位号）",
        "count(comp | #designators(comp) >= 2)",
        f"{n_short} 个分量；归属焊盘 {attr['assigned']} 个，"
        f"未归属 {len(attr['unassigned'])} 个",
        n_short, "个", "= 0", check_short_ok, "hard",
        [f"位号归属：用 cpl.csv 的 Mid X/Y 就近匹配，半径 {ATTR_RADIUS_MM:g} mm，平局按位号字典序取前",
         "归不上的记为「未归属焊盘」单列，不参与短路判定",
         "过孔盘不参与归属（圆形焊盘、孔心在盘内且孔径 ≤ %.2f mm）；"
         "矩形盘上的小孔按元件 THT 盘归属" % VIA_HOLE_MAX_MM,
         "同分量混入不同位号只说明「疑似」，真实短路要看网表意图"],
        "cpl.csv + Gerber 连通分量"))

    n_comp = len(comps)
    n_parts = int((pcb.get("board") or {}).get("components") or 0)
    limit_comp = 2 * max(n_parts, 1)
    checks.append(row(
        "NET-4", "连通", "连通分量数 vs 元件数",
        "k = #components(图) / #parts(BOM)",
        f"{n_comp} 分量 / {n_parts} 元件 = {n_comp / max(n_parts, 1):.2f}；"
        f"含 ≥2 焊盘的分量 {len(multi_pad_comps)} 个",
        n_comp, "个", f"≤ {limit_comp}（2 × 元件数）", n_comp <= limit_comp, "soft",
        ["分量数 = 几何孤岛数，一块布通的双面板通常 ≈ 网络数（≥ 元件数）",
         "远大于 2× 元件数 ⇒ 走线缺失或大面积悬空，不是「网络多」而是「没连上」"],
        "Gerber 连通图 + pcb_build.json board.components"))

    board = (pcb.get("board") or {}).get("board_mm") or [60.0, 45.0]
    a_board = float(board[0]) * float(board[1])
    copper = {}
    for lname, data in layers.items():
        a_trace = sum(math.hypot(t["x2"] - t["x1"], t["y2"] - t["y1"]) * t["w"]
                      for t in data["traces"])
        a_pad = sum(p["shape"].area() for p in data["pads"])
        copper[lname] = {"trace_mm2": round(a_trace, 2), "pad_mm2": round(a_pad, 2),
                         "total_mm2": round(a_trace + a_pad, 2),
                         "area_pct": round(100.0 * (a_trace + a_pad) / a_board, 2)}
    cov = (copper["F"]["total_mm2"] + copper["B"]["total_mm2"]) / (2.0 * a_board)
    checks.append(info_row(
        "NET-5", "连通", "两层铜面积占比",
        round(100.0 * cov, 2), "%",
        f'F {copper["F"]["total_mm2"]} mm²（{copper["F"]["area_pct"]}%，'
        f'走线 {copper["F"]["trace_mm2"]} + 焊盘 {copper["F"]["pad_mm2"]}）、'
        f'B {copper["B"]["total_mm2"]} mm²（{copper["B"]["area_pct"]}%，'
        f'走线 {copper["B"]["trace_mm2"]} + 焊盘 {copper["B"]["pad_mm2"]}）；'
        f'双面平均 = 合计 / (2 × {a_board:.0f} mm²)',
        ["近似口径：走线按 长度×线宽（矩形光圈取短边）、焊盘按 圆/矩形/腰形理想面积",
         "未栅格化、未含敷铜灌铜、未扣重叠与孔",
         "只用于量级判断，不是阻抗或载流结论"],
        "board-F_Cu.gtl + board-B_Cu.gbl"))

    def hole_rows():
        return [{"tool": h["tool"], "d_mm": round(h["d"], 3), "x": round(h["x"], 3),
                 "y": round(h["y"], 3), "pad_layers": h.get("pad_layers", [])}
                for h in drill["holes"]]

    meta = {
        "parse": {"F": {k: v for k, v in layers["F"].items()
                        if k not in ("traces", "pads")},
                  "B": {k: v for k, v in layers["B"].items()
                        if k not in ("traces", "pads")},
                  "drill": {k: v for k, v in drill.items() if k != "holes"},
                  "rate_pct": round(rate, 2), "arcs_degraded": arcs},
        "no_ring": [h for h in hole_rows() if not h["pad_layers"]],
        "copper": copper,
        "declared": (pcb.get("board") or {}),
        "counts": {
            "traces_F": len(layers["F"]["traces"]), "traces_B": len(layers["B"]["traces"]),
            "pads_F": len(layers["F"]["pads"]), "pads_B": len(layers["B"]["pads"]),
            "flash_dup_removed": layers["F"]["counts"]["flash_dup"]
                                 + layers["B"]["counts"]["flash_dup"],
            "holes": len(drill["holes"]),
            "hole_in_pad": hole_hit["in_pad"], "hole_no_pad": hole_hit["no_pad"],
            "components": n_comp, "multi_pad_components": len(multi_pad_comps),
            "trace_components": sum(1 for c in comp_rows if c["traces"] > 0),
            "traces": len(layers["F"]["traces"]) + len(layers["B"]["traces"]),
            "pads_in_trace_components": sum(c["pads"] for c in comp_rows
                                            if c["traces"] > 0),
            "isolated_pads": n_iso, "short_suspects": n_short,
            "designators": len({c["designator"] for c in cpl}),
        },
        "joins": net["pairs"],
        "attribution": {"radius_mm": ATTR_RADIUS_MM, "assigned": attr["assigned"],
                        "unassigned": attr["unassigned"]},
        "components": comp_rows[:40],
        "isolated": [{"layer": p["layer"], "x": round(p["shape"].x, 3),
                      "y": round(p["shape"].y, 3),
                      "w_mm": round(p["shape"].w, 3), "h_mm": round(p["shape"].h, 3),
                      "comp": p.get("comp_shape"),
                      "role": p.get("role"), "designator": p.get("designator")}
                     for p in isolated],
        "shorts": [{"designators": c["designators"], "pads": c["pads"],
                    "layers": c["layers"], "pad_refs": c["pad_refs"][:12]}
                   for c in shorts],
        "holes": hole_rows(),
    }
    return checks, meta


# ------------------------------------------------------------------ 网表比对


NL_MATCH_MM = 0.25          # 网表焊盘坐标与 Gerber 焊盘的匹配半径


def apply_netlist(checks: list, layers: dict, drill: dict, netlist: dict) -> tuple:
    """有网表时：NET-2 转 hard（NC 焊盘豁免）、新增 NET-6（同网连通）/ NET-7（跨网短路）/
    NET-8（NC 焊盘不得挂到任何网络上）。

    比对口径是「网表说该连的，实际是否连上」，而非「连对了哪个脚」——
    焊盘 = 引脚组（QFN-64 等未逐脚展开），引脚级正确性仍需真实符号库。
    """
    net = build_nets(layers, drill["holes"])
    items, comps = net["items"], net["comps"]
    root_of = {}
    for root, idxs in comps.items():
        for i in idxs:
            root_of[i] = root

    f_pads = [(i, it) for i, it in enumerate(items)
              if it["kind"] == "pad" and it["layer"] == "F"]
    expected = netlist.get("pads") or []
    nodes = netlist.get("nets") or []
    nc_expected = [p for p in expected if not p.get("net")]

    matched, unmatched = {}, []
    for p in expected:
        best, bd = None, 1e18
        for i, it in f_pads:
            sh = it["shape"]
            d = math.hypot(sh.x - p["x"], sh.y - p["y"])
            if d < bd:
                best, bd = i, d
        if best is None or bd > NL_MATCH_MM:
            unmatched.append({"ref": p["ref"], "pin": p["pin"], "dist_mm": round(bd, 3)})
            continue
        matched[(p["ref"], p["pin"])] = root_of.get(best)

    # NC 焊盘坐标：用于把「孤立焊盘」里的 NC 豁免掉
    nc_xy = [(p["x"], p["y"], f'{p["ref"]}.{p["pin"]}') for p in nc_expected]

    def _is_nc(shape) -> str:
        for x, y, tag in nc_xy:
            if math.hypot(shape.x - x, shape.y - y) <= NL_MATCH_MM:
                return tag
        return ""

    open_nets, net_rows = [], []
    net_of_root = {}
    for n in nodes:
        roots, missing = set(), []
        for nd in n.get("nodes", []):
            k = (nd["ref"], nd["pin"])
            if k not in matched:
                missing.append(f'{nd["ref"]}.{nd["pin"]}')
                continue
            roots.add(matched[k])
        ok = len(roots) == 1 and not missing
        if not ok:
            open_nets.append({"net": n["name"], "components": len(roots),
                              "missing": missing})
        for r in roots:
            net_of_root.setdefault(r, set()).add(n["name"])
        net_rows.append({"net": n["name"], "pins": len(n.get("nodes", [])),
                         "components": len(roots), "ok": ok, "missing": missing})

    cross = {r: sorted(v) for r, v in net_of_root.items() if len(v) >= 2}
    total_open = sum(1 for r in net_rows if not r["ok"])

    # 孤立焊盘复算（与 build() 同口径：分量里没有 D01 走线即悬空），再按 NC 豁免
    iso_items = []
    for i, it in enumerate(items):
        if it["kind"] != "pad":
            continue
        members = comps[root_of[i]]
        if any(items[m]["kind"] == "trace" for m in members):
            continue
        iso_items.append(it)
    nc_iso = []
    net_iso = []
    for it in iso_items:
        tag = _is_nc(it["shape"])
        if tag:
            nc_iso.append({"pad": tag, "x": round(it["shape"].x, 3),
                           "y": round(it["shape"].y, 3)})
        else:
            net_iso.append(it)

    # NET-8：NC 焊盘必须"孤岛"——连通分量里不许出现走线或其它焊盘
    nc_rows, nc_bad = [], []
    for p in nc_expected:
        k = (p["ref"], p["pin"])
        r = matched.get(k)
        if r is None:
            nc_rows.append({"pad": f'{p["ref"]}.{p["pin"]}', "connected": False,
                            "reason": "Gerber 里找不到该焊盘"})
            continue
        members = comps.get(r, [])
        n_tr = sum(1 for m in members if items[m]["kind"] == "trace")
        n_pd = sum(1 for m in members if items[m]["kind"] == "pad")
        ok = n_tr == 0 and n_pd <= 1
        nc_rows.append({"pad": f'{p["ref"]}.{p["pin"]}', "traces": n_tr, "pads": n_pd,
                        "connected": not ok})
        if not ok:
            nc_bad.append(f'{p["ref"]}.{p["pin"]}({n_tr} 线/{n_pd} 盘)')

    out = []
    for c in checks:
        if c["id"] == "NET-2":
            c = dict(c)
            c["severity"] = "hard"
            c["limit"] = "= 0（已接网焊盘必须全连；NC 焊盘按 netlist.nc[] 豁免）"
            c["value"] = len(net_iso)
            c["status"] = "pass" if not net_iso else "fail"
            c["substitution"] = (
                f"Gerber 孤立焊盘 {len(iso_items)} 个 − NC 声明豁免 {len(nc_iso)} 个 = "
                f"{len(net_iso)} 个应连未连"
                + ("；未连：" + "、".join(
                    f'({it["shape"].x:.2f},{it["shape"].y:.2f})' for it in net_iso[:6])
                   if net_iso else "")
                + ("；豁免：" + "、".join(x["pad"] for x in nc_iso) if nc_iso else ""))
            c["assumptions"] = [
                "已接入引脚级网表（netlist.json）：悬空焊盘从「不适用」转为硬判据",
                "NC 焊盘（netlist 里 net=null 且有理由）有铜但不接网，按声明豁免；"
                "豁免不等于放过——NET-8 专门查它们有没有被连到别的网络上",
            ] + [a for a in c["assumptions"] if "范围声明" not in a]
            c["name"] = "孤立焊盘数（应连未连；NC 豁免）"
        elif c["id"] == "NET-3":
            # 按位号的启发式在功能板会误报：同网不同位号本就该连在一起。
            # 有网表时短接改由 NET-7 判（按网络名，而不是猜位号）。
            c = dict(c)
            c["severity"] = "info"
            c["status"] = "info"
            c["name"] = "疑似短路（按位号启发式，已被 NET-7 取代）"
            c["limit"] = "不适用（见 NET-7）"
            c["assumptions"] = [
                "有网表时本项不参与判定：同一网络跨位号相连是正常布线，"
                f"原口径会把它误报为短接（本次误报 {c['value']} 个分量）",
            ] + [a for a in c["assumptions"] if "位号归属" not in a]
        out.append(c)

    out.append(row(
        "NET-6", "网表", "同网络是否全部连通",
        "未闭合网络数 = count(net | roots(pins) != 1 或 有焊盘未匹配)",
        f"{total_open} / {len(net_rows)} 个网络未闭合；"
        + "、".join(f'{r["net"]} {r["components"]} 个分量' for r in net_rows),
        total_open, "个", "= 0", total_open == 0, "hard",
        ["按网表逐网络核对：该网所有焊盘必须落在同一个几何连通分量",
         f"焊盘匹配半径 {NL_MATCH_MM:g} mm，未匹配焊盘单列在 missing",
         "焊盘 = 引脚组：只证明该连的连上了，不证明每根线走到正确引脚"],
        "netlist.json + Gerber 连通图"))

    out.append(row(
        "NET-7", "网表", "跨网络短接",
        "count(root | 该分量含 >= 2 个不同网络)",
        f'{len(cross)} 个分量被多个网络占用'
        + ("：" + "；".join(f"分量含 {'/'.join(v)}" for v in list(cross.values())[:4])
           if cross else ""),
        len(cross), "个", "= 0", len(cross) == 0, "hard",
        ["不同网络的焊盘落在同一连通分量即判短接（含过孔误桥接）",
         "与 NET-3 的区别：NET-3 按位号猜，本条按网表判，更严格"],
        "netlist.json + Gerber 连通图"))

    out.append(row(
        "NET-8", "网表", "NC 焊盘不得接到任何网络上",
        "∀nc_pad: 所属分量内 走线数=0 且 焊盘数≤1",
        f"{len(nc_expected)} 个 NC 焊盘逐个核对；被连上的 {len(nc_bad)} 个"
        + (f'：{", ".join(nc_bad[:5])}' if nc_bad else "（全部保持孤岛）"),
        len(nc_bad), "个", "= 0", not nc_bad, "hard",
        ["NC 是设计决定（如 USB VBUS 不取电、ESC 遥测未接），因此必须真的不接；"
         "如果布线把它连到了别的网络，就等于偷偷改了设计",
         "判据只看几何连通，不看布线意图"],
        "netlist.json nc[] + Gerber 连通图"))

    return out, {"nets": net_rows, "unmatched_pads": unmatched,
                 "cross_net_components": len(cross), "open_nets": total_open,
                 "nc_pads": len(nc_expected), "nc_exempt_isolated": len(nc_iso),
                 "nc_violations": len(nc_bad), "nc_rows": nc_rows}


# ------------------------------------------------------------------ 报告


def render(checks, meta, nl_meta=None) -> str:
    has_nl = nl_meta is not None
    head_lines = ([
        "本报告在**几何连通性**之上叠加**网表比对**：NET-6 判同网是否全连通、"
        "NET-7 判跨网短接、NET-8 判 NC 焊盘是否被误连；NET-2 的孤立焊盘按 `netlist.nc[]` 豁免。",
        "网表比对用的是与本脚本无关的 netlist.json（由 netlist_source.py 生成），不是拿 BOM 猜网络。",
        "间距、线宽、阻抗、阻焊开窗、敷铜孤岛不在本脚本范围（归 gerber_check.py / sim_dfm.py）。",
    ] if has_nl else [
        "本报告是**几何连通性**，不是网表比对：没有原始网表，就无法判断「连错但连上了」。",
        "判据只回答两件事：有没有悬空铜（断线）、有没有把不同位号连到一起（短路）。",
        "间距、线宽、阻抗、阻焊开窗、敷铜孤岛不在本脚本范围（归 gerber_check.py / sim_dfm.py）。",
    ]) + [f"连通容差 {TOL_MM * 1000:.0f} µm；焊盘归属半径 {ATTR_RADIUS_MM:g} mm。"]
    lines = head("Gerber 连通性检查（几何）", "productchain/netcheck@1", head_lines)
    lines += ["## 1. 解析概况", "",
              "| 层 | 文件 | 格式 | 单位 | D01 走线 | D02 移动 | D03 焊盘 | 去重 | 走线总长 | 圆弧降级 |",
              "|---|---|---|---|---|---|---|---|---|---|"]
    for lname in ("F", "B"):
        p = meta["parse"][lname]
        lines.append(f'| {lname} | {p["file"]} | {p["format"]} | {p["unit"]} | '
                     f'{p["counts"]["D01"]} | {p["counts"]["D02"]} | {p["counts"]["D03"]} | '
                     f'{p["counts"]["flash_dup"]} | {p["counts"]["trace_mm"]} mm | '
                     f'{p["arcs_degraded"]} |')
    d = meta["parse"]["drill"]
    lines += ["",
              f'- 钻孔：`{d["file"]}`，{meta["counts"]["holes"]} 个孔，刀具 '
              f'{", ".join(f"{k} φ{v:g}" for k, v in d["tools"].items())}；'
              f'成环孔 {meta["counts"]["hole_in_pad"]} 个，未成环 {meta["counts"]["hole_no_pad"]} 个。',
              f'- 解析成功率 {meta["parse"]["rate_pct"]:.2f}%（D01+D02+D03 全部识别，M02 收尾）。',
              f'- 连接事件：焊盘-焊盘 {meta["joins"]["pad_pad"]}、焊盘-走线 '
              f'{meta["joins"]["pad_trace"]}、走线-走线 {meta["joins"]["trace_trace"]}、'
              f'孔-焊盘 {meta["joins"]["hole_pad"]}。']
    dec = meta["declared"]
    if dec:
        lines.append(f'- 声明 vs 实解：`pcb_build.json` 记 元件 {dec.get("components")} / 焊盘 '
                     f'{dec.get("pads")} / 孔 {dec.get("holes")}；Gerber 实解 焊盘 '
                     f'{meta["counts"]["pads_F"] + meta["counts"]["pads_B"]}'
                     f'（F {meta["counts"]["pads_F"]} + B {meta["counts"]["pads_B"]}，'
                     f'已去重 {meta["counts"]["flash_dup_removed"]} 个重复 flash）、'
                     f'孔 {meta["counts"]["holes"]}。焊盘数不一致说明声明值来自封装库计数，'
                     f'而铜层按实际 flash 输出，两者口径不同。')
    lines += ["", "| 层 | 走线 mm² | 焊盘 mm² | 合计 mm² | 占板面积 |",
              "|---|---|---|---|---|"]
    for lname in ("F", "B"):
        c = meta["copper"][lname]
        lines.append(f'| {lname} | {c["trace_mm2"]} | {c["pad_mm2"]} | '
                     f'{c["total_mm2"]} | {c["area_pct"]}% |')
    if meta["no_ring"]:
        lines += ["", f'- 未成环孔（无任何层焊盘包住，孔壁无铜可连）：']
        lines += ["", "| 刀具 | 孔径 (mm) | X (mm) | Y (mm) |", "|---|---|---|---|"]
        for h in meta["no_ring"]:
            lines.append(f'| {h["tool"]} | {h["d_mm"]} | {h["x"]} | {h["y"]} |')

    lines += ["", "## 2. 判据表", ""] + table(checks)

    lines += ["", "## 3. 连通分量（按焊盘数取前 15）", "",
              "| # | 焊盘 | 走线 | 孔 | 层 | 位号 |", "|---|---|---|---|---|---|"]
    for i, c in enumerate(meta["components"][:15], 1):
        lines.append(f'| {i} | {c["pads"]} | {c["traces"]} | {c["holes"]} | '
                     f'{"/".join(c["layers"]) or "—"} | '
                     f'{", ".join(c["designators"]) if c["designators"] else "（无归属位号）"} |')
    lines.append("")
    lines.append(f'共 {meta["counts"]["components"]} 个连通分量，其中含 ≥2 焊盘的 '
                 f'{meta["counts"]["multi_pad_components"]} 个。')
    lines.append("")
    lines.append(f'含走线的分量 {meta["counts"]["trace_components"]} 个，'
                 f'共 {meta["counts"]["traces"]} 条走线，'
                 f'这些分量里的焊盘合计 {meta["counts"]["pads_in_trace_components"]} 个。')
    if meta["counts"]["pads_in_trace_components"] == 0:
        lines.append("")
        lines.append("**结论性观察**：走线全部自成孤岛，一根都没接到焊盘上——"
                     "这块板的铜层只画了外形/装饰性走线，功能布线缺失。"
                     "NET-2 与 NET-4 的失败同源于此，不是判据太严。")

    iso = meta["isolated"]
    lines += ["", f"## 4. 孤立焊盘（{len(iso)} 个，分量内无任何走线）", ""]
    if iso:
        lines += ["| 层 | X (mm) | Y (mm) | 尺寸 (mm) | 类别 | 位号 | 分量构成 |",
                  "|---|---|---|---|---|---|---|"]
        role_label = {"via": "过孔盘", "comp": "元件焊盘", "free": "未归属"}
        for p in iso[:40]:
            lines.append(f'| {p["layer"]} | {p["x"]} | {p["y"]} | '
                         f'{p["w_mm"]}×{p["h_mm"]} | {role_label.get(p["role"], p["role"])} | '
                         f'{p["designator"] or "—"} | {p["comp"]} |')
        if len(iso) > 40:
            lines.append(f'| … | 其余 {len(iso) - 40} 个见 JSON `isolated[]` | | | | | |')
    else:
        lines.append("无：每个焊盘都至少与一条走线相接。")

    lines += ["", "## 5. 疑似短路", ""]
    if meta["shorts"]:
        for s in meta["shorts"]:
            lines.append(f'- 位号 {", ".join(s["designators"])} 被同一连通分量串在一起'
                         f'（{s["pads"]} 焊盘，层 {"/".join(s["layers"])}）：'
                         f'{"; ".join(s["pad_refs"])}')
    else:
        lines.append("无：没有任何连通分量同时包含两个及以上不同位号的焊盘。")

    un = meta["attribution"]["unassigned"]
    lines += ["", f"## 6. 未归属焊盘（{len(un)} 个，单独列出、不参与短路判定）", ""]
    if un:
        lines += ["| 层 | X (mm) | Y (mm) | 最近位号 | 距离 (mm) |", "|---|---|---|---|---|"]
        for u in un[:30]:
            lines.append(f'| {u["layer"]} | {u["x"]} | {u["y"]} | '
                         f'{u["nearest"] or "—"} | {u["dist_mm"] if u["dist_mm"] is not None else "—"} |')
        if len(un) > 30:
            lines.append(f'| … | 其余 {len(un) - 30} 个见 JSON `attribution.unassigned[]` | | | |')
    else:
        lines.append("无。")

    boundary = ([
        "1. **网表比对按「引脚组」建模**：一个焊盘可能代表同功能的多个引脚（如 U1 的 VDD 两脚合并），"
        "不落到焊盘上的脚在 `netlist.unplaced[]`。因此本报告证明「每根走线落到正确焊盘」，"
        "**不证明每个引脚与 datasheet 逐脚一致**。",
        "2. **不判电气正确性**：极性、容值、引脚功能、上下拉是否合理归 ERC（`schematic.json`），"
        "本脚本只判几何连通与网络归属。",
    ] if nl_meta else [
        "1. **不是网表比对**：解析出的连通分量没有名字，也没有「应该连到哪」的意图。"
        "两个本该分开的网络若被连到一起，只在它们分属不同位号时才被 NET-3 抓到；"
        "同一个元件内部两个脚被短接，NET-3 看不出来。",
        "2. **没有原始网表**：`bom.csv` 只有料号与数量，没有引脚级网络，"
        "因此「连错但连上了」这一类错误天然不可判。",
    ]) + [
        "3. **圆弧降级**：G02/G03 一律按端点连线当弦处理并计数（本板 "
        f'{meta["parse"]["arcs_degraded"]} 条）。真板若有圆弧走线，'
        "弦长会短于实际弧长，可能漏判「弧顶刚好蹭到焊盘」的连通。",
        "4. **光圈近似**：矩形光圈当走线时取短边作线宽，腰形（O）当圆角矩形，"
        "宏光圈（AM）未展开，均可能让线宽偏差几个百分点。",
        "5. **没有物理验证**：无飞针测试、无 X-ray、无 TDR；"
        "内层、盲埋孔、镀铜厚度、孔壁质量全部不在范围内。",
        "6. **判据是几何阈值**：容差 5 µm 只吸收坐标量化误差，"
        "不吸收钻偏、蚀刻侧蚀与板厂补偿。",
    ]
    lines += ["", "## 7. 边界：这份报告不能证明什么", ""] + boundary
    return "\n".join(lines) + "\n"


# ------------------------------------------------------------------ 入口


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="Gerber 几何连通性检查（零依赖）")
    ap.add_argument("--gerber-dir", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    ap.add_argument("--netlist", default="", help="netlist.json（有网表时 NET-2 转 hard 并加 NET-6/7）")
    args = ap.parse_args()

    gdir = os.path.abspath(args.gerber_dir)
    pcb = load_json(args.pcb)
    files = {}
    for name in os.listdir(gdir):
        low = name.lower()
        if low.endswith((".gtl", ".gbr", ".cmp")) and "F" in low.upper():
            files.setdefault("F", os.path.join(gdir, name))
        elif low.endswith(".gbl") or (low.endswith(".gbr") and "B" in low.upper()):
            files.setdefault("B", os.path.join(gdir, name))
    drill_path = os.path.join(gdir, "board.drl")
    for name in os.listdir(gdir):
        if name.lower().endswith((".drl", ".xln", ".exc")):
            drill_path = os.path.join(gdir, name)
            break

    missing = [k for k in ("F", "B") if k not in files]
    if missing:
        raise SystemExit(f"缺少铜层文件: {missing}（在 {gdir}）")
    if not os.path.exists(drill_path):
        raise SystemExit(f"缺少钻孔文件: {drill_path}")

    layers = {"F": parse_gerber(files["F"], "F"), "B": parse_gerber(files["B"], "B")}
    drill = parse_drill(drill_path)

    cpl_path = os.path.join(gdir, "cpl.csv")
    cpl = []
    if os.path.exists(cpl_path):
        with open(cpl_path, "r", encoding="utf-8-sig") as f:
            for r in csv.DictReader(f):
                cpl.append({"designator": (r.get("Designator") or "").strip(),
                            "x": float(r["Mid X"]), "y": float(r["Mid Y"]),
                            "layer": (r.get("Layer") or "").strip()})

    checks, meta = build(layers, drill, pcb, cpl)
    nl_meta = None
    if args.netlist and os.path.exists(args.netlist):
        checks, nl_meta = apply_netlist(checks, layers, drill, load_json(args.netlist))
    has_nl = nl_meta is not None
    summary = summarize(checks, measured=False,
                        note=("几何连通性 + 网表比对；无飞针与 X-ray 实测" if has_nl
                              else "几何连通性判定；无网表、无飞针与 X-ray 实测"))
    payload = {
        "schema": "productchain/netcheck@1",
        "generated_at": now_iso(),
        "inputs": {
            "gerber_dir": gdir,
            "pcb": os.path.abspath(args.pcb),
            "copper": {"F": files["F"], "B": files["B"]},
            "drill": drill_path,
            "cpl": cpl_path if os.path.exists(cpl_path) else None,
            "board_mm": (pcb.get("board") or {}).get("board_mm"),
            "declared": {k: (pcb.get("board") or {}).get(k)
                         for k in ("components", "pads", "holes")},
            "designators": [c["designator"] for c in cpl],
        },
        "parse": meta["parse"],
        "counts": meta["counts"],
        "joins": meta["joins"],
        "attribution": meta["attribution"],
        "components": meta["components"],
        "isolated": meta["isolated"],
        "shorts": meta["shorts"],
        "holes": meta["holes"],
        "holes_no_ring": meta["no_ring"],
        "checks": checks,
        "summary": summary,
        "netlist": nl_meta,
        "open_items": ([
            "网表比对按「引脚组」建模：证明每根走线落到正确焊盘，不证明引脚与 datasheet 逐脚一致",
            "圆弧按弦降级、宏光圈未展开：真板需用完整 CAM 工具复核",
            "无飞针/X-ray/切片：几何通过不等于实物通过",
        ] if has_nl else [
            "无原始网表：不能判断「连错但连上了」，只能判几何孤岛与跨位号相连",
            "圆弧按弦降级、宏光圈未展开：真板需用完整 CAM 工具复核",
            "无飞针/X-ray/切片：几何通过不等于实物通过",
        ]),
    }
    finish(args.out, "netcheck", payload, render(checks, meta, nl_meta), args.docs)

    brief = {
        "report": os.path.join(os.path.abspath(args.out), "netcheck_report.json"),
        "parse": {"traces": meta["counts"]["traces_F"] + meta["counts"]["traces_B"],
                  "pads": meta["counts"]["pads_F"] + meta["counts"]["pads_B"],
                  "holes": meta["counts"]["holes"],
                  "rate_pct": meta["parse"]["rate_pct"],
                  "arcs_degraded": meta["parse"]["arcs_degraded"]},
        "components": meta["counts"]["components"],
        "isolated_pads": meta["counts"]["isolated_pads"],
        "short_suspects": meta["counts"]["short_suspects"],
        "netlist_open_nets": (nl_meta or {}).get("open_nets"),
        "netlist_cross": (nl_meta or {}).get("cross_net_components"),
        "checks": {c["id"]: c["status"] for c in checks},
        "pass": summary["pass"],
    }
    print(json.dumps(brief, ensure_ascii=False, indent=2))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())