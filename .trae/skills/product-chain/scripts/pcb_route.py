#!/usr/bin/env python3
"""两层迷宫布线器（零依赖，只用标准库）。

把 netlist_source.py 里的**引脚级**网络真正布通，产出 work/atlas4/pcb/route/route.json。
网络共 33 个、141 个焊盘（GND 37 脚、VBAT 10 脚、VDD33 10 脚、+5V 8 脚、SW 4 脚，
其余为 2-3 脚信号网），NC 焊盘（8 个）只保留铜、不布线，且必须与任何网络的铜保持间距。

口径（实际调用值，pcb_build.py 传参）：
  * 网格 **0.0625 mm**，板内 3 mm 边距（避开板边 0.3 间隙与 M2.5 安装孔）。
  * 两层 F（顶）/ B（底）；走线 **0.1524 mm**（半宽 0.0762），换层用过孔 φ0.6。
    （`--power-trace` 可以给个别网络加宽，本板不用：0.5 mm pitch 焊盘区一旦加宽，
    宽线的禁布区会把邻焊盘的逃逸口吞掉；+5V 的载流改由 2 oz 铜皮满足。）
  * 禁布区按"边到边 0.1524"算（圆形禁区向上取整到 0.0625 的整数倍），即
        走线中心线 -> 其它网络走线中心线 >= 0.0762 + 0.1524
        走线中心线 -> 其它网络焊盘边沿   >= 0.1524
        过孔中心   -> 其它网络走线中心线 >= 0.0762 + 0.1524 + 0.30
        过孔中心   -> 其它网络焊盘边沿   >= 0.1524
        过孔 -> 过孔 >= 0.60 + 0.1524
    本网络自己的焊盘/走线/过孔都不挡自己；NC 焊盘用独立的 bit0，任何网络都绕开它。
  * **焊盘按官方封装原尺寸**建禁布区（每颗焊盘各算 rx/ry，不再全场统一 1.0×0.9）。
  * 焊盘按 SMD（只占 F 层）建模：B 层铜箔可以从顶面焊盘下方穿过（两层板常规做法），
    但**过孔**的顶面环也在 F 层，所以过孔对其它网络的焊盘仍然按上面的间距避开。
  * 0.0625 栅格是被逼出来的：0.5 mm pitch 的 LQFP-64 / LGA-14 在本链规则下无法系统性
    逃逸（需 4 层或扇出），故 U1/U2/U3 在 footprint_lib.SITE 里用 2.5 mm 站点落焊盘
    （尺寸/开窗/钢网仍是官方封装原值）；0.25 栅格下相邻站点的禁布矩形只剩 2 格通道，
    一条走线就把邻居焊盘封死，换到 0.0625 后同一间隙有 20 格，才不会"活着但出不去"。

算法：
  1. 每个网络按曼哈顿距离求最小生成树（Prim）。
  2. 每条树边用 A*（状态 = 格 x、格 y、层、进入方向），4 邻域步进；换层 = 原地加过孔
     (+via_cost，缺省 8)；转向 +turn_cost（缺省 0.3）；180° 回折加罚 +0.6（不许直接掉头）。
  3. 顺序：**全场按包围盒由小到大（贴着芯片的短网先出脚）→ GND 最后**
     （37 脚，靠 B 层权重 0.5 就近落地总线收口）。早先试过「电源骨架优先」，VBAT 会先在
     U4 右侧拉一条贯穿线、封死 U4.8(BST) 的逃逸口；改成短网优先后一轮即 33/33。
     电源的载流靠 2 oz 铜与 SI 压降复核，不靠排序优先。整轮最多试 3 遍，上一轮失败的
     网络在下一轮提到最前（优先级提升式 rip-up），**按未布通的边数**挑最优轮落地——
     按失败网络数挑会出现「牺牲 10 脚电源干线只换 1 条 2 脚信号」的坏选择。
  4. 某条边失败：清掉本网络本次已布的边重试一次（失败边提到最前），仍失败如实记 failed。
  5. 上面整段还要按 **COST_PROFILES 三组代价权重各跑一遍**（代价扰动重启）：一条网
     如果在当前走廊里真的无路可走，换顺序救不回来，但换「转弯费/过孔费」会让前序网络
     走别的走廊，出口就腾出来了；按 (未布通边数, 失败网络数, 总线长) 挑最优。
  6. 仍有「A* 无通路」的硬失败时，做**局部拆线重布**：只拆几何落在失败边
     包围盒内（外扩 1.5 mm）的信号网，让失败网络先布，被拆的按原顺序补回；
     只有失败数真的变少才保留，否则整轮回滚。整体重排会顾此
     失彼（失败网络提到最前，往往把电源骨架挤掉），局部拆线不会。

产物末尾的 verify 是**独立复算**：不复用布线过程的任何中间状态，只用 route.json 里的
焊盘/线段/过孔重新建图（同层距离 <= 5 µm 视为相接，过孔桥接两层），用并查集检查
"每个网络的焊盘是否同属一个连通分量"、"不同网络是否被连到一起"、"NC 焊盘是否被误连"。
焊盘中心按落盘口径取 3 位小数，避免 0.5 µm 的表示误差被报成孤立焊盘。
"""

from __future__ import annotations

import argparse
import copy
import heapq
import json
import math
import sys
from array import array
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import importlib
import os
import netlist_source as _default_ns  # noqa: E402
ns = importlib.import_module(os.environ.get("PRODUCTCHAIN_NETLIST", "netlist_source")) \
    if os.environ.get("PRODUCTCHAIN_NETLIST") else _default_ns

BOARD_W, BOARD_H = ns.BOARD_W, ns.BOARD_H
MARGIN = 3.0                       # 板内边距（板边 0.3 间隙 + 安装孔避让）
HOLE_R = 1.35                      # M2.5 安装孔半径
HOLES = [(4.0, 4.0), (56.0, 4.0), (4.0, 41.0), (56.0, 41.0)]

FL, BL = 0, 1
LAYER_NAME = ("F", "B")
DIRS = ((1, 0), (0, 1), (-1, 0), (0, -1))

TURN_COST = 0.30         # 每转 90° 的额外代价（单位：一个网格步长 = 0.0625 mm）
VIA_COST = 8.0           # 换层代价 = 0.5 mm 等效长度
TOL = 5e-6               # 自验判相触的门限：5 µm

# run() 的代价扰动重启序列：同一块板，三组权重会走出不同的走廊。
# 第一组是默认值（能全布通时不会触发重启），第二组几乎不收转弯费（愿意绕），
# 第三组把换层抬到很贵（尽量不打断 B 层的地）。
COST_PROFILES = ((TURN_COST, VIA_COST), (0.05, VIA_COST), (TURN_COST, 20.0))

# 层偏好（F, B）：GND 32 脚，代价把 F 层压高、强制就近落到 B 层当地总线，
# 这样 F 层留给电源轨与信号；电源轨次之，信号两层次任意用
LAYER_PREF = {"GND": (3.0, 0.50), "VBAT": (1.0, 1.25), "+5V": (1.0, 1.25),
              "VDD33": (1.0, 1.25), "SW": (1.0, 1.00),
              # USB FS 差分对尽量同层（B 层是铺铜，换层会打断回流）
              "USB_DP": (0.5, 3.5), "USB_DM": (0.5, 3.5),
              "SPI_SCLK": (0.5, 3.0)}

SCHEMA = "productchain/route@1"

# 需要加宽的网络（电流大）：默认不加宽（Atlas-4 用 2 oz 铜皮解决）；
# PRODUCTCHAIN_WIDE_NETS="+5V,VBAT" 时按 --power-trace 加宽（LUMA 载板 1 A 轨）
WIDE_NETS = frozenset(n.strip() for n in
                      (os.environ.get("PRODUCTCHAIN_WIDE_NETS") or "").split(",")
                      if n.strip())


# --------------------------------------------------------------------------- #
# 通用小工具
# --------------------------------------------------------------------------- #
def _r3(v: float) -> float:
    return round(float(v) + 0.0, 3)


def _pt_seg_dist(px, py, x1, y1, x2, y2):
    dx, dy = x2 - x1, y2 - y1
    L2 = dx * dx + dy * dy
    if L2 <= 0.0:
        return math.hypot(px - x1, py - y1)
    t = ((px - x1) * dx + (py - y1) * dy) / L2
    if t < 0.0:
        t = 0.0
    elif t > 1.0:
        t = 1.0
    return math.hypot(px - (x1 + t * dx), py - (y1 + t * dy))


def _seg_intersect(a, b):
    """两条线段的真交叉（含端点接触）。a/b = (x1,y1,x2,y2)。"""
    ax1, ay1, ax2, ay2 = a
    bx1, by1, bx2, by2 = b
    d1 = (ax2 - ax1) * (by1 - ay1) - (ay2 - ay1) * (bx1 - ax1)
    d2 = (ax2 - ax1) * (by2 - ay1) - (ay2 - ay1) * (bx2 - ax1)
    d3 = (bx2 - bx1) * (ay1 - by1) - (by2 - by1) * (ax1 - bx1)
    d4 = (bx2 - bx1) * (ay2 - by1) - (by2 - by1) * (ax2 - bx1)
    if ((d1 > 0) != (d2 > 0)) and ((d3 > 0) != (d4 > 0)):
        return True
    return False


def _seg_seg_dist(a, b):
    if _seg_intersect(a, b):
        return 0.0
    return min(
        _pt_seg_dist(a[0], a[1], *b), _pt_seg_dist(a[2], a[3], *b),
        _pt_seg_dist(b[0], b[1], *a), _pt_seg_dist(b[2], b[3], *a),
    )


def _ivl_dist(a1, a2, b1, b2):
    lo1, hi1 = (a1, a2) if a1 <= a2 else (a2, a1)
    lo2, hi2 = (b1, b2) if b1 <= b2 else (b2, b1)
    if hi1 < lo2:
        return lo2 - hi1
    if hi2 < lo1:
        return lo1 - hi2
    return 0.0


def _seg_rect_dist(seg, cx, cy, hw, hh):
    """水平/垂直线段到轴对齐矩形（中心 cx,cy 半宽 hw,hh）的距离。"""
    x1, y1, x2, y2 = seg
    dx = _ivl_dist(x1, x2, cx - hw, cx + hw)
    dy = _ivl_dist(y1, y2, cy - hh, cy + hh)
    return math.hypot(dx, dy)


class DSU:
    def __init__(self, n):
        self.p = list(range(n))
        self.r = [0] * n

    def find(self, a):
        p = self.p
        while p[a] != a:
            p[a] = p[p[a]]
            a = p[a]
        return a

    def union(self, a, b):
        ra, rb = self.find(a), self.find(b)
        if ra == rb:
            return
        if self.r[ra] < self.r[rb]:
            ra, rb = rb, ra
        self.p[rb] = ra
        if self.r[ra] == self.r[rb]:
            self.r[ra] += 1


# --------------------------------------------------------------------------- #
# 布线器
# --------------------------------------------------------------------------- #
class Router:
    def __init__(self, pitch=0.125, trace=0.25, clearance=0.25, via=0.60,
                 power_trace=None):
        self.pitch = float(pitch)
        self.trace = float(trace)
        # A* 的代价权重做成实例属性：run() 里用几组权重重启（代价扰动），
        # 因为同一块板在「少转弯」和「少换层」两种偏好下会走出不同的走廊，
        # 一条网被别的网堵死时，换一组权重往往就通了
        self.turn_cost = TURN_COST
        self.via_cost = VIA_COST
        self.power_trace = float(power_trace or trace)
        self.clearance = float(clearance)
        self.via_d = float(via)
        half = self.trace / 2.0
        self.half = half
        p = self.pitch

        self.nx = int(round((BOARD_W - 2.0 * MARGIN) / p)) + 1
        self.ny = int(round((BOARD_H - 2.0 * MARGIN) / p)) + 1
        self.nc = self.nx * self.ny

        def rad(mm):
            return int(math.ceil(mm / p - 1e-9))

        self._rad = rad

        # 禁布区半径（单位：网格数）；焊盘按各自封装尺寸算，见 _build_base
        # 走线禁布区按「本线宽 + 间距」算：(R+1)*pitch >= w + clearance。
        # 电源轨加宽到 0.3 mm 后自己的禁布区跟着变大；信号仍是 4 格（0.25 mm），
        # 这样 USB-C 0.5 mm 焊盘区的细线逃逸通道不会被加宽规则挤死。
        self._tr_rad = {}

        def tr_rad(w):
            key = round(float(w), 4)
            if key not in self._tr_rad:
                self._tr_rad[key] = max(1, rad(w + clearance) - 1)
            return self._tr_rad[key]

        self._tr_rad_of = tr_rad
        self.r_tr = tr_rad(self.trace)
        self.r_vtr = rad(self.via_d / 2 + clearance + self.trace / 2)
        self.r_vv = rad(self.via_d + clearance)
        self.r_hole = rad(HOLE_R + clearance + max(self.trace / 2, self.via_d / 2))

        # 网络与焊盘：net_index 从 1 开始，bit0 留给 NC 焊盘（任何网络都得绕开它）
        table = ns.net_table()
        self.nets = [n["name"] for n in table]
        self.net_index = {n["name"]: i + 1 for i, n in enumerate(table)}
        self.role = {n["name"]: n["role"] for n in table}
        pad_net = {}
        for n in table:
            for nd in n["nodes"]:
                pad_net[(nd["ref"], nd["pin"])] = n["name"]

        # 焊盘按封装原尺寸建禁布区：每颗焊盘各自算半径，不再全场 1.0×0.9
        self.r_pad_v_of, self.r_pad_nv_of = {}, {}
        self.pads = []
        for pd in ns.pads():
            nm = pad_net.get((pd["ref"], pd["pin"]))
            gx = int(round((pd["x"] - MARGIN) / p))
            gy = int(round((pd["y"] - MARGIN) / p))
            ax = MARGIN + gx * p
            ay = MARGIN + gy * p
            if abs(ax - pd["x"]) > p / 2 + 1e-9 or abs(ay - pd["y"]) > p / 2 + 1e-9:
                raise SystemExit(f'焊盘 {pd["ref"]}.{pd["pin"]} 偏离栅格超过半个格距：'
                                 f'{pd["x"]},{pd["y"]}')
            self.pads.append({
                "ref": pd["ref"], "pin": pd["pin"], "name": pd["name"], "domain": pd["domain"],
                "x": float(pd["x"]), "y": float(pd["y"]), "w": float(pd["w"]),
                "h": float(pd["h"]), "drill": float(pd.get("drill") or 0.0),
                "net": nm, "ni": self.net_index[nm] if nm else 0,
                "gx": gx, "gy": gy, "ax": round(ax, 4), "ay": round(ay, 4),
            })

        # 掩膜：obs = 走线禁布，via = 过孔禁布（两者都是"其它网络的铜"）
        self.obs = [[0] * self.nc for _ in range(2)]
        self.via = [[0] * self.nc for _ in range(2)]
        self.hard = bytearray(self.nc)         # 安装孔等两层全禁
        self.novia = bytearray(self.nc)        # 焊盘上不许打孔（via-in-pad 需填孔电镀）
        self._build_base()

        # A* 复用的数组
        self._nstate = self.nc * 2 * 5
        self._stamp = array("i", bytes(4 * self._nstate))
        self._g = array("d", bytes(8 * self._nstate))
        self._par = array("i", bytes(4 * self._nstate))
        self._gen = 0

        # 网络层权重：GND 偏 B 层（当地总线），电源/信号两层次任意用
        self.layer_w = {}
        for nm in self.nets:
            # 默认信号网强偏好 F 层：B 层现在是 GND 铺铜（近似地平面），
            # 信号走 F 才能让回流贴着自己的参考地；B 层只留给电源/GND。
            self.layer_w[self.net_index[nm]] = LAYER_PREF.get(nm, (1.0, 2.2))

        self.committed = {}   # net -> {"segs": [...], "vias": [...], "stubpads": [...]}
        self.failures = []

        # 每个网络的线宽：只把电流最大的 +5V 加宽（1 A 走 0.1524 的压降/载流都过不了），
        # 其余保持细线——本板 0.5 mm pitch 焊盘与 SOIC 逃逸区经不起全场加宽
        self.width_of = {}
        for nm in self.nets:
            self.width_of[self.net_index[nm]] = (self.power_trace
                                                 if nm in WIDE_NETS else self.trace)

    # ---------------- 掩膜 ----------------
    def _rect(self, mask, cx, cy, rx, ry, bit):
        nx, ny = self.nx, self.ny
        x0, x1 = max(0, cx - rx), min(nx - 1, cx + rx)
        y0, y1 = max(0, cy - ry), min(ny - 1, cy + ry)
        for y in range(y0, y1 + 1):
            base = y * nx
            for x in range(x0, x1 + 1):
                mask[base + x] |= bit

    def _build_base(self):
        nx, ny = self.nx, self.ny
        for hx, hy in HOLES:
            cx = int(round((hx - MARGIN) / self.pitch))
            cy = int(round((hy - MARGIN) / self.pitch))
            rr = self.r_hole
            for y in range(max(0, cy - rr), min(ny - 1, cy + rr) + 1):
                for x in range(max(0, cx - rr), min(nx - 1, cx + rr) + 1):
                    if (x - cx) ** 2 + (y - cy) ** 2 <= rr * rr:
                        self.hard[y * nx + x] = 1
        for pd in self.pads:
            bit = 1 << pd["ni"]
            rx = self._rad(pd["w"] / 2 + self.clearance + self.half)
            ry = self._rad(pd["h"] / 2 + self.clearance + self.half)
            rv = self._rad(max(pd["w"], pd["h"]) / 2 + self.clearance + self.via_d / 2)
            rnv = self._rad(max(pd["w"], pd["h"]) / 2 + self.via_d / 2 + 0.10)
            # F 层焊盘挡走线；THT 焊盘两层都有铜，B 层也必须挡
            self._rect(self.obs[FL], pd["gx"], pd["gy"], rx, ry, bit)
            if pd.get("drill"):
                self._rect(self.obs[BL], pd["gx"], pd["gy"], rx, ry, bit)
            self._rect(self.via[FL], pd["gx"], pd["gy"], rv, rv, bit)
            self._rect(self.via[BL], pd["gx"], pd["gy"], rv, rv, bit)
            # 任何焊盘上都不许落过孔：普通工艺的 via-in-pad 会漏锡，KiCad DRC 也按孔间距报错
            self._rect(self.novia, pd["gx"], pd["gy"], rnv, rnv, 1)
        self.base_obs = [self.obs[0][:], self.obs[1][:]]
        self.base_via = [self.via[0][:], self.via[1][:]]

    def _stamp_seg(self, layer, a, b, bit, w):
        nx, ny = self.nx, self.ny
        cx0, cy0 = a
        cx1, cy1 = b
        for mask, r in ((self.obs[layer], self._tr_rad_of(w)),
                        (self.via[layer], self.r_vtr)):
            x0, x1 = min(cx0, cx1) - r, max(cx0, cx1) + r
            y0, y1 = min(cy0, cy1) - r, max(cy0, cy1) + r
            x0, x1 = max(0, x0), min(nx - 1, x1)
            y0, y1 = max(0, y0), min(ny - 1, y1)
            for y in range(y0, y1 + 1):
                base = y * nx
                for x in range(x0, x1 + 1):
                    mask[base + x] |= bit

    def _stamp_via(self, c, bit):
        x, y = c
        for mask, r in ((self.obs[FL], self.r_vtr), (self.obs[BL], self.r_vtr),
                        (self.via[FL], self.r_vv), (self.via[BL], self.r_vv)):
            self._rect(mask, x, y, r, r, bit)

    def restore(self):
        self.obs = [self.base_obs[0][:], self.base_obs[1][:]]
        self.via = [self.base_via[0][:], self.base_via[1][:]]
        for nm, geo in self.committed.items():
            bit = 1 << self.net_index[nm]
            w = self.width_of[self.net_index[nm]]
            for layer, a, b in geo["segs"]:
                self._stamp_seg(layer, a, b, bit, w)
            for c in geo["vias"]:
                self._stamp_via(c, bit)

    # ---------------- 状态编解码 ----------------
    def _enc(self, x, y, layer, d):
        return (((y * self.nx + x) * 2 + layer) * 5) + d

    # ---------------- A* ----------------
    def _astar(self, ni, start, goal):
        nx = self.nx
        bit = 1 << ni
        notbit = ~bit
        wF, wB = self.layer_w[ni]
        hw = min(wF, wB)
        obsf, obsb = self.obs[FL], self.obs[BL]
        viaf, viab = self.via[FL], self.via[BL]
        hard = self.hard
        gx1, gy1 = goal
        self._gen += 1
        gen = self._gen
        stamp, gv, par = self._stamp, self._g, self._par
        enc = self._enc

        s0 = enc(start[0], start[1], FL, 4)
        stamp[s0] = gen
        gv[s0] = 0.0
        par[s0] = -1
        heap = [((abs(start[0] - gx1) + abs(start[1] - gy1)) * hw, 0.0, s0)]
        push = heapq.heappush
        pop = heapq.heappop
        expanded = 0

        while heap:
            _f, g, s = pop(heap)
            if gv[s] != g:
                continue
            expanded += 1
            d = s % 5
            r = s // 5
            l = r % 2
            c = r // 2
            y = c // nx
            x = c - y * nx
            if l == FL and x == gx1 and y == gy1:
                path = []
                cur = s
                while cur != -1:
                    dd = cur % 5
                    rr = cur // 5
                    ll = rr % 2
                    cc = rr // 2
                    yy = cc // nx
                    path.append((cc - yy * nx, yy, ll))
                    cur = par[cur]
                path.reverse()
                self.last_expanded = expanded
                return path

            # 平面移动
            for nd in range(4):
                back = (d != 4 and nd == (d + 2) % 4)   # 180° 回折：允许但加罚（否则死胡同必失败）
                dx, dy = DIRS[nd]
                x2 = x + dx
                y2 = y + dy
                if x2 < 0 or y2 < 0 or x2 >= nx or y2 >= self.ny:
                    continue
                c2 = y2 * nx + x2
                if hard[c2]:
                    continue
                if ((obsf[c2] if l == FL else obsb[c2]) & notbit):
                    continue
                step = (wF if l == FL else wB) + (self.turn_cost if (d != 4 and nd != d) else 0.0)
                if back:
                    step += 0.6
                g2 = g + step
                s2 = enc(x2, y2, l, nd)
                if stamp[s2] != gen or g2 < gv[s2] - 1e-12:
                    stamp[s2] = gen
                    gv[s2] = g2
                    par[s2] = s
                    push(heap, (g2 + (abs(x2 - gx1) + abs(y2 - gy1)) * hw, g2, s2))

            # 换层（过孔）
            if (self.novia[c] == 0
                    and ((viaf[c] & notbit) == 0) and ((viab[c] & notbit) == 0)):
                l2 = 1 - l
                g2 = g + self.via_cost
                s2 = enc(x, y, l2, d)
                if stamp[s2] != gen or g2 < gv[s2] - 1e-12:
                    stamp[s2] = gen
                    gv[s2] = g2
                    par[s2] = s
                    push(heap, (g2 + (abs(x - gx1) + abs(y - gy1)) * hw, g2, s2))

        return None

    @staticmethod
    def _path_geometry(path):
        """把 (x,y,layer) 折线拆成 (segments, vias)；segments 用格坐标。"""
        segs, vias = [], []
        i, n = 0, len(path)
        while i < n - 1:
            x0, y0, l0 = path[i]
            x1, y1, l1 = path[i + 1]
            if l0 != l1:
                if not vias or vias[-1] != (x0, y0):
                    vias.append((x0, y0))
                i += 1
                continue
            dx = (x1 > x0) - (x1 < x0)
            dy = (y1 > y0) - (y1 < y0)
            j = i + 1
            while (j + 1 < n and path[j + 1][2] == l0
                   and path[j + 1][0] - path[j][0] == dx
                   and path[j + 1][1] - path[j][1] == dy):
                j += 1
            segs.append((l0, (x0, y0), (path[j][0], path[j][1])))
            i = j
        return segs, vias

    def _route_one(self, ni, pa, pb, geo):
        path = self._astar(ni, (pa["gx"], pa["gy"]), (pb["gx"], pb["gy"]))
        if path is None:
            return None
        segs, vias = self._path_geometry(path)
        bit = 1 << ni
        w = self.width_of[ni]
        for layer, a, b in segs:
            self._stamp_seg(layer, a, b, bit, w)
        for c in vias:
            self._stamp_via(c, bit)
        geo["segs"].extend(segs)
        geo["vias"].extend(vias)
        for pd in (pa, pb):
            # 键必须带坐标：J1 的 A1/B1、A4/B4 是**两颗**同名焊盘（USB-C 屏蔽脚成对），
            # 只用 (ref,pin) 会让后一颗覆盖前一颗，被覆盖的那颗就没有短桩、自验报孤立
            key = (pd["ref"], pd["pin"], pd["ax"], pd["ay"])
            if key not in geo["stubpads"]:
                geo["stubpads"][key] = pd
        return segs

    # ---------------- 最小生成树 ----------------
    @staticmethod
    def _mst(pads):
        n = len(pads)
        if n < 2:
            return []
        D = [[abs(pads[i]["x"] - pads[j]["x"]) + abs(pads[i]["y"] - pads[j]["y"])
              for j in range(n)] for i in range(n)]
        used = [False] * n
        best = [math.inf] * n
        prev = [-1] * n
        best[0] = 0.0
        edges = []
        for _ in range(n):
            u = -1
            for i in range(n):
                if not used[i] and (u < 0 or best[i] < best[u]):
                    u = i
            used[u] = True
            if prev[u] >= 0:
                edges.append((prev[u], u))
            for v in range(n):
                if not used[v] and D[u][v] < best[v] - 1e-12:
                    best[v] = D[u][v]
                    prev[v] = u
        return [(pads[a], pads[b]) for a, b in edges]

    # ---------------- 逐网络布线 ----------------
    def route_net(self, name):
        ni = self.net_index[name]
        pads = [p for p in self.pads if p["ni"] == ni]
        edges = self._mst(pads)
        order = list(range(len(edges)))
        geo = None
        failed_idx = None
        blocked = []
        ok_count = 0

        for attempt in range(2):
            self.restore()
            geo = {"segs": [], "vias": [], "stubpads": {}}
            failed_idx = None
            blocked = []
            ok_count = 0
            for pos, k in enumerate(order):
                pa, pb = edges[k]
                if self._route_one(ni, pa, pb, geo) is None:
                    failed_idx = k
                    blocked = order[pos:]
                    break
                ok_count += 1
            if failed_idx is None:
                break
            # rip-up：只清本网络，失败边提到最前重试一次
            if attempt == 0:
                order = [failed_idx] + [k for k in order if k != failed_idx]

        # 掩膜里现在正好是本网络最后一次尝试留下的痕迹；成功/失败都照实落地
        self.committed[name] = geo
        for i, k in enumerate(blocked):
            a, b = edges[k]
            self.failures.append({
                "net": name,
                "edge": f"{a['ref']}.{a['pin']}-{b['ref']}.{b['pin']}",
                "reason": ("A* 在 2 次尝试后仍无通路（已扩展 %d 状态）" % getattr(self, "last_expanded", 0))
                          if i == 0 else "前序边失败，rip-up 已用尽，本边未布",
            })

        return {"name": name, "edges": len(edges), "routed": ok_count,
                "failed": len(edges) - ok_count}

    # ---------------- 局部拆线用的小工具 ----------------
    def _edge_bbox(self, edge, margin=24):
        """失败边的包围盒（网格坐标，外扩 margin 格≈1.5 mm）。"""
        pts = []
        for refpin in edge.split("-"):
            ref, pin = refpin.split(".")
            for p in self.pads:
                if p["ref"] == ref and p["pin"] == pin:
                    pts.append((p["gx"], p["gy"]))
        if not pts:
            return None
        xs = [p[0] for p in pts]
        ys = [p[1] for p in pts]
        return (min(xs) - margin, min(ys) - margin, max(xs) + margin, max(ys) + margin)

    def _geo_in_bbox(self, geo, bbox):
        if not bbox or not geo:
            return False
        x0, y0, x1, y1 = bbox
        for _layer, a, b in geo.get("segs") or []:
            if max(a[0], b[0]) < x0 or min(a[0], b[0]) > x1:
                continue
            if max(a[1], b[1]) < y0 or min(a[1], b[1]) > y1:
                continue
            return True
        for c in geo.get("vias") or []:
            if x0 <= c[0] <= x1 and y0 <= c[1] <= y1:
                return True
        return False

    def _purge_fail(self, name):
        self.failures = [x for x in self.failures if x["net"] != name]

    @staticmethod
    def _snap_len(snap):
        """快照的总走线长（网格单位，只用于同分时挑更短的那组）。"""
        tot = 0.0
        for geo in snap.values():
            for _layer, a, b in geo["segs"]:
                tot += abs(a[0] - b[0]) + abs(a[1] - b[1])
        return tot

    def _attempt(self, base_order):
        """当前代价权重下跑最多 3 轮（失败网络提到最前 = 优先级提升式 rip-up）。

        返回 (未布通边数, 失败网络数, 总线长, 快照, summary, failures, 权重)。
        按「未布通的边数」挑最优轮，而不是按失败网络数：否则会出现
        「牺牲一条 10 脚电源干线、只换来一条 2 脚信号网」的坏选择。
        """
        best = None
        order = list(base_order)
        for _ in range(3):
            self.committed = {}
            self.failures = []
            self.restore()
            summary = [self.route_net(name) for name in order]
            failed = [s["name"] for s in summary if s["failed"]]
            cand = (sum(s["failed"] for s in summary), len(failed),
                    self._snap_len(self.committed), copy.deepcopy(self.committed),
                    summary, copy.deepcopy(self.failures),
                    (self.turn_cost, self.via_cost))
            if best is None or (cand[0], cand[1], cand[2]) < (best[0], best[1], best[2]):
                best = cand
            if not failed:
                break
            order = failed + [n for n in base_order if n not in failed]
        return best

    def run(self):
        # 顺序 = 策略：**全场按包围盒由小到大**，GND 最后（两层铺铜与地总线收口）。
        # 早先按「电源骨架优先」排，VBAT 会先在 U4 右侧拉一条 y=30.6 的贯穿线，
        # 正好封死 U4.8(BST) 的逃逸口——A* 扩了 26 万状态仍无通路；
        # 短网（bst/fb/comp/freq 这些贴着 U4 的补偿网络）先出脚，电源再绕过去就通了。
        # 电源的电流能力靠 2 oz 铜与 SI 的压降复核，不靠排序优先。
        def key(name):
            pads = [p for p in self.pads if p["ni"] == self.net_index[name]]
            if name == "GND":
                return (2, 0, 0, name)
            xs = [p["gx"] for p in pads]
            ys = [p["gy"] for p in pads]
            span = (max(xs) - min(xs)) + (max(ys) - min(ys)) if xs else 0
            return (0, span, len(pads), name)

        base_order = sorted(self.nets, key=key)
        # 代价扰动重启：一条网被别的网堵死时（A* 已无通路，改顺序也救不回来），
        # 换一组「转弯/换层」权重让前序网络走别的走廊，往往就腾出出口。
        # 三组权重按序试，第一组就是默认值（通过的板不会多花时间）；按
        # (未布通边数, 失败网络数, 总线长) 挑最优。
        best = None
        for turn, via in COST_PROFILES:
            self.turn_cost, self.via_cost = turn, via
            cand = self._attempt(base_order)
            if best is None or (cand[0], cand[1], cand[2]) < (best[0], best[1], best[2]):
                best = cand
            if best[0] == 0:
                break
        _e, _fn, _ln, snap, summary, fails, (turn, via) = best
        self.turn_cost, self.via_cost = turn, via
        self.committed = snap
        self.failures = fails
        self.restore()

        # 第 4 步：**局部拆线重布**。整体重排（上面 3 轮）会顾此失彼——把失败网络提到最前，
        # 往往又把电源骨架挤掉。这里改成只拆「几何落在失败边包围盒里的网络」（连电源/地
        # 也只拆落在盒内的那几条）：失败网络先布，被拆的再按原顺序补回；
        # 只有失败数真的变少才留下，否则整轮回滚。
        stat_of = {s["name"]: s for s in summary}
        for _ in range(3):
            hard = [f for f in self.failures if "无通路" in f["reason"]]
            if not hard:
                break
            snap_before = copy.deepcopy(self.committed)
            stats_before = copy.deepcopy(stat_of)
            fails_before = copy.deepcopy(self.failures)
            progressed = False
            for f in hard:
                nm_fail = f["net"]
                bbox = self._edge_bbox(f["edge"])
                victims = [n for n in self.committed
                           if n != nm_fail and self.role.get(n) == "signal"
                           and self._geo_in_bbox(self.committed[n], bbox)]
                if not victims:
                    continue
                for n in victims:
                    self.committed.pop(n, None)
                self.restore()
                for n in [nm_fail] + victims:
                    self._purge_fail(n)
                    stat_of[n] = self.route_net(n)
                if not any(x["net"] == nm_fail for x in self.failures):
                    progressed = True
            if (not progressed) or len(self.failures) >= len(fails_before):
                self.committed = snap_before
                stat_of = stats_before
                self.failures = fails_before
                self.restore()
                break
        return [stat_of[nm] for nm in self.nets]

    # ---------------- 导出 ----------------
    def export(self):
        nets_out = []
        segs_F = segs_B = 0
        len_F = len_B = 0.0
        vias_total = 0
        for nm in self.nets:
            geo = self.committed.get(nm, {"segs": [], "vias": [], "stubpads": {}})
            pads = [p for p in self.pads if p["net"] == nm]
            w_net = self.width_of[self.net_index[nm]]
            seg_list = []
            for layer, a, b in geo["segs"]:
                x1 = MARGIN + a[0] * self.pitch
                y1 = MARGIN + a[1] * self.pitch
                x2 = MARGIN + b[0] * self.pitch
                y2 = MARGIN + b[1] * self.pitch
                seg_list.append({"layer": LAYER_NAME[layer],
                                 "x1": _r3(x1), "y1": _r3(y1),
                                 "x2": _r3(x2), "y2": _r3(y2),
                                 "w": round(w_net, 4)})
                ln = math.hypot(x2 - x1, y2 - y1)
                if layer == FL:
                    segs_F += 1
                    len_F += ln
                else:
                    segs_B += 1
                    len_B += ln
            # 焊盘短桩（保证焊盘中心是某条线段的端点，自验才能按 5 µm 判相接）
            for pd in geo["stubpads"].values():
                if abs(pd["ax"] - pd["x"]) > 1e-9 or abs(pd["ay"] - pd["y"]) > 1e-9:
                    seg_list.append({"layer": "F",
                                     "x1": _r3(pd["x"]), "y1": _r3(pd["y"]),
                                     "x2": _r3(pd["ax"]), "y2": _r3(pd["ay"]),
                                     "w": round(w_net, 4)})
                    segs_F += 1
                    len_F += math.hypot(pd["ax"] - pd["x"], pd["ay"] - pd["y"])
            via_list = []
            for c in geo["vias"]:
                via_list.append({"x": _r3(MARGIN + c[0] * self.pitch),
                                 "y": _r3(MARGIN + c[1] * self.pitch),
                                 "d": _r3(self.via_d)})
            vias_total += len(via_list)
            nets_out.append({
                "name": nm,
                "pads": len(pads),
                "edges": 0,
                "routed": 0,
                "failed": 0,
                "segments": seg_list,
                "vias": via_list,
            })
        return nets_out, (segs_F, segs_B, vias_total, len_F, len_B)

    def build_doc(self, summary):
        nets_out, (segs_F, segs_B, vias_total, len_F, len_B) = self.export()
        for st in summary:
            for n in nets_out:
                if n["name"] == st["name"]:
                    n["edges"] = st["edges"]
                    n["routed"] = st["routed"]
                    n["failed"] = st["failed"]
        doc = {
            "schema": SCHEMA,
            "params": {"pitch": _r3(self.pitch), "trace": _r3(self.trace),
                       "clearance": _r3(self.clearance), "via": _r3(self.via_d)},
            "nets": nets_out,
            "stats": {
                "segments_F": segs_F,
                "segments_B": segs_B,
                "vias": vias_total,
                "length_F_mm": _r3(len_F),
                "length_B_mm": _r3(len_B),
            },
            "coverage": {},
            "failures": self.failures,
        }
        doc["verify"] = verify_route(doc, self.trace, self.via_d)
        v = doc["verify"]
        fully = sum(1 for n in nets_out if n["failed"] == 0 and n["edges"] == n["routed"])
        doc["coverage"] = {
            "pads_total": len(self.pads),
            "pads_net": sum(1 for p in self.pads if p["net"]),
            "pads_connected": sum(n["pads"] for n in nets_out
                                  if v["per_net_connected"].get(n["name"])),
            "pads_nc": sum(1 for p in self.pads if not p["net"]),
            "nets_total": len(self.nets),
            "nets_fully_routed": fully,
            "length_total_mm": _r3(len_F + len_B),
        }
        doc["pass"] = bool(fully == len(self.nets) and v["foreign_shorts"] == 0
                           and v["isolated_pads"] == 0 and v["nc_touched"] == 0)
        return doc


# --------------------------------------------------------------------------- #
# 独立自验：只用 route.json 里的几何重算，不复用布线中间状态
# --------------------------------------------------------------------------- #
def verify_route(doc, trace, via_d):
    net_of_pad = {}
    for n in ns.net_table():
        for nd in n["nodes"]:
            net_of_pad[(nd["ref"], nd["pin"])] = n["name"]

    pads = []           # 已接网焊盘：(net, x, y, 半宽, 半高)
    nc_pads = []        # NC 焊盘：(ref.pin, x, y, 半宽, 半高)
    for pd in ns.pads():
        nm = net_of_pad.get((pd["ref"], pd["pin"]))
        hw, hh = float(pd["w"]) / 2, float(pd["h"]) / 2
        # 坐标按落盘口径取 3 位小数：route.json 里的线段端点就是这么写的，
        # 用未取整的中心去比会把 0.5 µm 的表示误差报成孤立焊盘
        px, py = _r3(pd["x"]), _r3(pd["y"])
        if nm:
            pads.append((nm, px, py, hw, hh))
        else:
            nc_pads.append((f'{pd["ref"]}.{pd["pin"]}', px, py, hw, hh))
    npad = len(pads)

    segs = []           # (net, layer, (x1,y1,x2,y2), 线宽)
    vias = []           # (net, x, y)
    for n in doc["nets"]:
        nm = n["name"]
        for s in n["segments"]:
            segs.append((nm, s["layer"], (s["x1"], s["y1"], s["x2"], s["y2"]),
                         float(s.get("w", trace))))
        for v in n["vias"]:
            vias.append((nm, v["x"], v["y"]))

    nseg, nvia = len(segs), len(vias)
    base_seg = npad
    base_via = npad + nseg
    dsu = DSU(base_via + nvia)

    # 1) 线段 <-> 线段（同层，距离 <= TOL）
    for i in range(nseg):
        ni_, li, ai, _wi = segs[i]
        for j in range(i + 1, nseg):
            nj_, lj, aj, _wj = segs[j]
            if li != lj:
                continue
            if _seg_seg_dist(ai, aj) <= TOL:
                dsu.union(base_seg + i, base_seg + j)

    # 2) 焊盘（F 层，接点取焊盘中心）<-> 线段
    for i in range(npad):
        _n, px, py, _hw, _hh = pads[i]
        for j in range(nseg):
            nj_, lj, aj, _wj = segs[j]
            if lj != "F":
                continue
            if _pt_seg_dist(px, py, *aj) <= TOL:
                dsu.union(i, base_seg + j)

    # 3) 过孔：桥接两层，并与落在其上的线段/焊盘相连
    for k in range(nvia):
        _n, vx, vy = vias[k]
        node = base_via + k
        for j in range(nseg):
            _nj, _lj, aj, _wj = segs[j]
            if _pt_seg_dist(vx, vy, *aj) <= TOL:
                dsu.union(node, base_seg + j)
        for i in range(npad):
            _n2, px, py, _hw2, _hh2 = pads[i]
            if math.hypot(px - vx, py - vy) <= TOL:
                dsu.union(node, i)
        for k2 in range(k + 1, nvia):
            _n3, wx, wy = vias[k2]
            if math.hypot(vx - wx, vy - wy) <= TOL:
                dsu.union(node, base_via + k2)

    # ---- 连通性判定 ----
    by_root = {}
    for i in range(npad):
        by_root.setdefault(dsu.find(i), []).append(i)

    per_net = {}
    for nm in [n["name"] for n in doc["nets"]]:
        idx = [i for i in range(npad) if pads[i][0] == nm]
        if not idx:
            per_net[nm] = False
            continue
        roots = {dsu.find(i) for i in idx}
        per_net[nm] = len(roots) == 1

    isolated_detail = []
    isolated = 0
    for nm, idx in ((m, [i for i in range(npad) if pads[i][0] == m])
                    for m in set(p[0] for p in pads)):
        groups = {}
        for i in idx:
            groups.setdefault(dsu.find(i), []).append(i)
        for g in groups.values():
            if len(g) < 2:
                isolated += 1
                isolated_detail.append({"net": nm,
                                        "pad": [round(pads[g[0]][1], 3),
                                                round(pads[g[0]][2], 3)]})

    # ---- 短路判定 ----
    shorts = 0
    # (a) 连通分量里混进了不同网络的焊盘
    for root, idx in by_root.items():
        nets = {pads[i][0] for i in idx}
        if len(nets) > 1:
            shorts += len(nets) * (len(nets) - 1) // 2
    # (b) 不同网络铜箔几何重叠（同层）
    half_tr = trace / 2.0
    for i in range(nseg):
        ni_, li, ai, wi = segs[i]
        for j in range(i + 1, nseg):
            nj_, lj, aj, wj = segs[j]
            if li != lj or ni_ == nj_:
                continue
            if _seg_seg_dist(ai, aj) < (wi + wj) / 2.0 - TOL:
                shorts += 1
    # (c) 线段压到别的网络的焊盘（F 层）
    for i in range(nseg):
        ni_, li, ai, wi = segs[i]
        if li != "F":
            continue
        for k in range(npad):
            nk, px, py, hw, hh = pads[k]
            if nk == ni_:
                continue
            if _seg_rect_dist(ai, px, py, hw, hh) < wi / 2.0 - TOL:
                shorts += 1
    # (d) 过孔与别的网络铜箔过近
    for k in range(nvia):
        nk, vx, vy = vias[k]
        for i in range(nseg):
            ni_, _li, ai, wi = segs[i]
            if ni_ == nk:
                continue
            if _pt_seg_dist(vx, vy, *ai) < via_d / 2 + wi / 2.0 - TOL:
                shorts += 1
        for m in range(npad):
            nm_, px, py, hw, hh = pads[m]
            if nm_ == nk:
                continue
            if _seg_rect_dist((vx, vy, vx, vy), px, py, hw, hh) < via_d / 2 - TOL:
                shorts += 1
        for k2 in range(k + 1, nvia):
            n2, wx, wy = vias[k2]
            if n2 != nk and math.hypot(vx - wx, vy - wy) < via_d - TOL:
                shorts += 1

    # ---- NC 焊盘不得被任何网络的铜碰到（F 层焊盘，只看同层线段与过孔） ----
    nc_touched = 0
    for _ref, nx, ny, hw, hh in nc_pads:
        hit = False
        for i in range(nseg):
            _ni, li, ai, wi = segs[i]
            if li != "F":
                continue
            if _seg_rect_dist(ai, nx, ny, hw, hh) < wi / 2.0 - TOL:
                hit = True
                break
        if not hit:
            for k in range(nvia):
                _nk, vx, vy = vias[k]
                if math.hypot(vx - nx, vy - ny) < via_d / 2 - TOL:
                    hit = True
                    break
        if hit:
            nc_touched += 1

    return {
        "per_net_connected": per_net,
        "foreign_shorts": int(shorts),
        "isolated_pads": int(isolated),
        "isolated_detail": isolated_detail,
        "nc_pads": len(nc_pads),
        "nc_touched": int(nc_touched),
    }


# --------------------------------------------------------------------------- #
def main(argv=None):
    ap = argparse.ArgumentParser(description="ATL-FC4 两层迷宫布线器")
    ap.add_argument("--out", default="work/atlas4/pcb/route", help="输出目录")
    ap.add_argument("--pitch", type=float, default=0.125)
    ap.add_argument("--trace", type=float, default=0.25)
    ap.add_argument("--clearance", type=float, default=0.25)
    ap.add_argument("--via", type=float, default=0.60)
    ap.add_argument("--power-trace", type=float, default=0.0,
                    help="电源/地线宽（缺省=与信号同宽）")
    args = ap.parse_args(argv)

    router = Router(args.pitch, args.trace, args.clearance, args.via,
                    power_trace=(args.power_trace or None))
    summary = router.run()
    doc = router.build_doc(summary)

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    fp = out / "route.json"
    fp.write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    st = doc["stats"]
    print(f"[grid] {router.nx} x {router.ny} 格 @ {args.pitch} mm")
    for n in doc["nets"]:
        print(f"[net ] {n['name']:<6} pads={n['pads']:<3} edges={n['edges']:<3} "
              f"routed={n['routed']:<3} failed={n['failed']:<2} "
              f"segs={len(n['segments']):<3} vias={len(n['vias'])}")
    print(f"[stat] F={st['segments_F']} 段 / {st['length_F_mm']} mm   "
          f"B={st['segments_B']} 段 / {st['length_B_mm']} mm   vias={st['vias']}")
    print(f"[cov ] {doc['coverage']}")
    print(f"[ver ] {doc['verify']}")
    for f in doc["failures"]:
        print(f"[FAIL] {f['net']} {f['edge']} {f['reason']}")
    print(f"[done] {fp}  pass={doc['pass']}")
    return 0 if doc["pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
