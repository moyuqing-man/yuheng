"""工程件几何内核：带孔 / 倒角 / 壁厚的 B-rep 与 STL（零依赖）。

为什么单独一个模块：
  上一版工程件是 12 个三角面的长方体（STL 684 B），只能验证包围盒。
  本模块把「截面 + 孔 + 挤出」变成可复算的几何：同一份面表同时喂给 STL 与 STEP，
  两条链的包围盒、体积、拓扑必须一致——不然「图纸尺寸 = STL 包围盒」这条门禁就是空话。

能表达的形状（面表本身仍是平面面；圆孔另带 circles 元数据，由 STEP 写出器写成圆柱面）：
  * 平板：任意多边形外轮廓 + 若干通孔（STL 里圆孔按 12/16/20 边形近似、腰形孔按矩形）
  * 方管：外轮廓 + 内腔贯通（壁厚），沿轴线挤出
  * 倒角：外轮廓切角（45°，平面），不做曲面圆角（TOROIDAL_SURFACE，未做）
  * 开口抽壳件：底板 + 等壁厚侧壁 + 顶圈 + 盲孔螺柱（open_tray，按打印姿态建）

边界（写进报告，别当 CAD 用）：
  * STL 的孔是 n 边形近似（格式只有三角面）；STEP 的孔是真圆柱面（CYLINDRICAL_SURFACE）
  * 只有沿挤出轴的孔；垂直于挤出轴的螺栓孔未建模（机臂端部即属此类）
  * 无曲面圆角、无拔模、无公差、无通用布尔（斜孔/侧孔/孔相交做不了）
"""

from __future__ import annotations

import json
import math
import os

EPS = 1e-9

# 产品档案里的逐件特征（PRODUCTCHAIN_PROFILE.feature_spec）；
# 未命中档案时走下面按件名写死的默认表。
_PROFILE_FEATURES = None


def _profile_features() -> dict:
    global _PROFILE_FEATURES
    if _PROFILE_FEATURES is None:
        _PROFILE_FEATURES = {}
        path = os.environ.get("PRODUCTCHAIN_PROFILE", "")
        if path and os.path.exists(path):
            try:
                with open(path, "r", encoding="utf-8-sig") as fh:
                    _PROFILE_FEATURES = json.load(fh).get("feature_spec") or {}
            except Exception:
                _PROFILE_FEATURES = {}
    return _PROFILE_FEATURES


# ---------------------------------------------------------------- 2D 轮廓

def rect(cx: float, cy: float, w: float, h: float) -> list:
    """矩形，逆时针（CCW）。"""
    x, y = w / 2.0, h / 2.0
    return [(cx - x, cy - y), (cx + x, cy - y), (cx + x, cy + y), (cx - x, cy + y)]


def chamfer_rect(w: float, h: float, c: float) -> list:
    """带 4 个 45° 倒角的矩形（CCW），倒角边长 c。c=0 时退化为矩形。"""
    if c <= 0:
        return rect(0.0, 0.0, w, h)
    x, y = w / 2.0, h / 2.0
    c = min(c, x * 0.9, y * 0.9)
    return [(-x + c, -y), (x - c, -y), (x, -y + c), (x, y - c),
            (x - c, y), (-x + c, y), (-x, y - c), (-x, -y + c)]


def circle(cx: float, cy: float, d: float, n: int = 16) -> list:
    """圆孔的 n 边形近似（CCW）。内接多边形，实际通流面积略小于同径圆。"""
    r = d / 2.0
    return [(cx + r * math.cos(2 * math.pi * k / n), cy + r * math.sin(2 * math.pi * k / n))
            for k in range(n)]


def add_ring_point(ring: list, p) -> list:
    """把点 p 插到它所在的那条边上（用于给桥接预留一个真实顶点，避免 T 形接点）。"""
    n = len(ring)
    for k in range(n):
        a, b = ring[k], ring[(k + 1) % n]
        cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
        if abs(cross) > 1e-9:
            continue
        dot = (p[0] - a[0]) * (b[0] - a[0]) + (p[1] - a[1]) * (b[1] - a[1])
        seg = (b[0] - a[0]) ** 2 + (b[1] - a[1]) ** 2
        if -1e-9 <= dot <= seg + 1e-9:
            return ring[:k + 1] + [p] + ring[k + 1:]
    return ring


def rounded_rect(w: float, h: float, r: float, seg: int = 6) -> list:
    """四角圆弧的矩形（CCW）。圆弧按 seg 段折面近似（11.25°–15° 步长），
    在 STEP / STL 里都是多段直线；圆角不做曲面（TOROIDAL_SURFACE），只有孔写圆柱面。
    """
    if r <= 0:
        return rect(0.0, 0.0, w, h)
    x, y = w / 2.0 - r, h / 2.0 - r
    centers = [(x, y, 0.0), (-x, y, 90.0), (-x, -y, 180.0), (x, -y, 270.0)]
    pts = []
    for cx, cy, a0 in centers:
        for k in range(seg + 1):
            a = math.radians(a0 + 90.0 * k / seg)
            pts.append((cx + r * math.cos(a), cy + r * math.sin(a)))
    return pts


def arc_segments(r: float, seg_max: int = 6, min_chord: float = 0.55) -> int:
    """按弦长下限反推 90° 圆弧的分段数（一步 π/(2·seg) 弧度，弦长 2r·sin(π/(4·seg))）。

    r=1.8、min_chord=0.55 时 → 5 段（弦长 0.56）；r=1.5 时 → 4 段（弦长 0.59）。
    """
    if r <= 0:
        return 2
    for seg in range(seg_max, 1, -1):
        if 2.0 * r * math.sin(math.pi / (4.0 * seg)) >= min_chord:
            return seg
    return 2


def rounded_rect_at(cx: float, cy: float, w: float, h: float, r: float, seg: int) -> list:
    """以 (cx,cy) 为中心的四角圆弧矩形（口袋用）。"""
    if r > 0:
        return [(x + cx, y + cy) for x, y in rounded_rect(w, h, r, seg)]
    return [(x + cx, y + cy) for x, y in
            [(-w / 2.0, -h / 2.0), (w / 2.0, -h / 2.0), (w / 2.0, h / 2.0), (-w / 2.0, h / 2.0)]]


def hole(cx: float, cy: float, d: float) -> list:
    """按孔径自动选边数：小孔用 12 边形（弦长 ≥0.5 mm 才过工艺最小特征），大孔用 16/20 边形。"""
    n = 12 if d < 3.0 else (16 if d < 12.0 else 20)
    return circle(cx, cy, d, n)


def poly_area(pts: list) -> float:
    """有符号面积：CCW 为正。"""
    s = 0.0
    for k in range(len(pts)):
        x1, y1 = pts[k]
        x2, y2 = pts[(k + 1) % len(pts)]
        s += x1 * y2 - x2 * y1
    return s / 2.0


def poly_centroid(pts: list) -> tuple:
    a = poly_area(pts)
    if abs(a) < EPS:
        return (sum(p[0] for p in pts) / len(pts), sum(p[1] for p in pts) / len(pts))
    cx = cy = 0.0
    for k in range(len(pts)):
        x1, y1 = pts[k]
        x2, y2 = pts[(k + 1) % len(pts)]
        cr = x1 * y2 - x2 * y1
        cx += (x1 + x2) * cr
        cy += (y1 + y2) * cr
    return (cx / (6.0 * a), cy / (6.0 * a))


def _crossings(rings, x) -> list:
    """竖直扫描线 x 与所有非竖直边的交点：[(y, 边起点, 边终点)]，按 y 升序。"""
    out = []
    for ring in rings:
        n = len(ring)
        for k in range(n):
            p, q = ring[k], ring[(k + 1) % n]
            if abs(p[0] - q[0]) < 1e-12:
                continue
            lo, hi = (p, q) if p[0] < q[0] else (q, p)
            if not (lo[0] < x < hi[0]):
                continue
            out.append((lo[1] + (hi[1] - lo[1]) * (x - lo[0]) / (hi[0] - lo[0]), lo, hi))
    out.sort(key=lambda t: t[0])
    return out


def _seg_cross(a, b, c, d) -> bool:
    def orient(p, q, r):
        v = (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
        if abs(v) < 1e-12:
            return 0
        return 1 if v > 0 else -1
    o1, o2, o3, o4 = orient(a, b, c), orient(a, b, d), orient(c, d, a), orient(c, d, b)
    return o1 * o2 < 0 and o3 * o4 < 0


def _bridged_poly(outer: list, holes: list) -> list:
    """把每个孔用一条桥接边接到当前多边形上（历史实现，多孔环形排布时表现好）。

    允许锚点落在已插入的孔环上；单孔或孔位分散时结果正确，但 4 角对称孔会
    选到另一个孔的环上，产生自交（由 triangulate 的覆盖率校验拦下）。
    """
    poly = list(outer)
    rings = [list(h) for h in holes]
    while rings:
        rings.sort(key=lambda h: -max(p[0] for p in h))
        hole = rings.pop(0)
        hi = max(range(len(hole)), key=lambda i: hole[i][0])
        ring = hole[hi:] + hole[:hi]
        h = ring[0]
        best = None
        for i, p in enumerate(poly):
            if p[0] < h[0] - 1e-9:
                continue
            bad = False
            for loop in [poly] + rings:
                n = len(loop)
                for k in range(n):
                    c, d = loop[k], loop[(k + 1) % n]
                    if c in (h, p) or d in (h, p):
                        continue
                    if _seg_cross(h, p, c, d):
                        bad = True
                        break
                if bad:
                    break
            if bad:
                continue
            dist = (p[0] - h[0]) ** 2 + (p[1] - h[1]) ** 2
            if best is None or dist < best[0]:
                best = (dist, i)
        i = best[1] if best else max(range(len(poly)), key=lambda k: poly[k][0])
        p = poly[i]
        poly = poly[:i + 1] + ring + [ring[0], p] + poly[i + 1:]
    return poly


def _bridged_outer(outer: list, holes: list) -> list:
    """把每个孔用一条桥接边接到**原始外轮廓的顶点**上，返回合并后的点列（含重复点）。

    旧实现允许桥到「已插入的任意点」：孔多且靠近角部时，后一个孔会把桥接到前一个孔的
    环上，拼出自交多边形，耳切随后中断（面缺块 → 网格不水密、体积偏小）。
    这里把锚点限定为外轮廓顶点，并做可见性检查（不穿越外轮廓、已放置的孔环与已建桥），
    保证结果是简单多边形；孔环仍只使用原有顶点，所以侧壁与顶/底面依旧逐顶点共享。
    """
    outer_ring = list(outer)
    rings = [list(h) for h in holes]
    rings.sort(key=lambda h: -max(p[0] for p in h))
    placed: list = []
    bridges: list = []
    anchors: dict = {i: [] for i in range(len(outer_ring))}

    def visible(h, p, others) -> bool:
        for loop in [outer_ring] + placed + others:
            n = len(loop)
            for k in range(n):
                c, d = loop[k], loop[(k + 1) % n]
                if c in (h, p) or d in (h, p):
                    continue
                if _seg_cross(h, p, c, d):
                    return False
        for c, d in bridges:
            if c in (h, p) or d in (h, p):
                continue
            if _seg_cross(h, p, c, d):
                return False
        return True

    for idx, hole in enumerate(rings):
        hi = max(range(len(hole)), key=lambda i: hole[i][0])
        ring = hole[hi:] + hole[:hi]
        h = ring[0]
        rest = rings[idx + 1:]
        best = None
        for need_x in (True, False):
            for i, p in enumerate(outer_ring):
                if need_x and p[0] < h[0] - 1e-9:
                    continue
                if not visible(h, p, rest):
                    continue
                dist = (p[0] - h[0]) ** 2 + (p[1] - h[1]) ** 2
                if best is None or dist < best[0]:
                    best = (dist, i)
            if best:
                break
        i = best[1] if best else max(range(len(outer_ring)), key=lambda k: outer_ring[k][0])
        anchors[i].append(ring)
        placed.append(ring)
        bridges.append((h, outer_ring[i]))

    poly: list = []
    for i, p in enumerate(outer_ring):
        poly.append(p)
        for ring in anchors[i]:
            poly.extend(ring)
            poly.append(ring[0])
            poly.append(p)
    return poly


def _bridged_near(outer: list, holes: list) -> list:
    """把每个孔桥接到「所有可见顶点中最近的一个」（不限 x≥孔顶）。

    旧规则强制锚点在孔的最右顶点右侧，左右对称的双槽/四角孔会被迫跨过对面孔，
    桥接失败后耳切中断。放开方向限制、取最近可见锚点即可得到简单多边形。
    """
    poly = list(outer)
    rings = [list(h) for h in holes]
    while rings:
        rings.sort(key=lambda h: -max(p[0] for p in h))
        hole = rings.pop(0)
        hi = max(range(len(hole)), key=lambda i: hole[i][0])
        ring = hole[hi:] + hole[:hi]
        h = ring[0]
        cand = []
        for i, p in enumerate(poly):
            bad = False
            for loop in [poly] + rings:
                n = len(loop)
                for k in range(n):
                    c, d = loop[k], loop[(k + 1) % n]
                    if c in (h, p) or d in (h, p):
                        continue
                    if _seg_cross(h, p, c, d):
                        bad = True
                        break
                if bad:
                    break
            if not bad:
                cand.append(((p[0] - h[0]) ** 2 + (p[1] - h[1]) ** 2, i))
        if not cand:
            return poly + [q for r in rings for q in r]
        cand.sort()
        i = cand[0][1]
        p = poly[i]
        poly = poly[:i + 1] + ring + [ring[0], p] + poly[i + 1:]
    return poly


def _earclip(poly: list) -> list:
    """耳切：只使用已存在的顶点，不新造点，因此与侧壁共享顶点、网格天然水密。"""
    pts = list(poly)
    tris = []
    eps = 1e-9
    guard = 0
    while len(pts) > 3 and guard < 40000:
        guard += 1
        n = len(pts)
        cut = False
        for i in range(n):
            a, b, c = pts[i - 1], pts[i], pts[(i + 1) % n]
            # 桥接边产生的重复点：去掉一份不影响边界（另一份仍在环上，侧壁边不会丢）
            if a == b or b == c:
                if pts.count(b) > 1:
                    pts.pop(i)
                    cut = True
                    break
                continue
            cr = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
            if cr <= eps:
                continue
            inside = False
            for p in pts:
                if p in (a, b, c):
                    continue
                s1 = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
                s2 = (c[0] - b[0]) * (p[1] - b[1]) - (c[1] - b[1]) * (p[0] - b[0])
                s3 = (a[0] - c[0]) * (p[1] - c[1]) - (a[1] - c[1]) * (p[0] - c[0])
                if s1 > eps and s2 > eps and s3 > eps:
                    inside = True
                    break
            if inside:
                continue
            tris.append((a, b, c))
            pts.pop(i)
            cut = True
            break
        if not cut:
            # 兜底：只允许去掉「重复点」，原轮廓顶点一个都不能丢（丢了侧壁边就单边 → 不水密）
            removed = False
            for i in range(len(pts)):
                if pts.count(pts[i]) > 1:
                    pts.pop(i)
                    removed = True
                    break
            if not removed:
                break
    if len(pts) == 3:
        tris.append((pts[0], pts[1], pts[2]))
    return tris


def _clip_convex(poly: list, clip: list) -> list:
    """Sutherland–Hodgman：用凸多边形 clip 裁 poly（都按 CCW）。"""
    out = list(poly)
    n = len(clip)
    for i in range(n):
        a, b = clip[i], clip[(i + 1) % n]
        if not out:
            return []
        inp, out = out, []

        def side(p):
            return (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])

        def inter(p, q):
            d1, d2 = side(p), side(q)
            t = d1 / (d1 - d2) if abs(d1 - d2) > 1e-15 else 0.0
            return (p[0] + t * (q[0] - p[0]), p[1] + t * (q[1] - p[1]))

        for k in range(len(inp)):
            p, q = inp[k], inp[(k + 1) % len(inp)]
            if side(q) >= -1e-12:
                if side(p) < -1e-12:
                    out.append(inter(p, q))
                out.append(q)
            elif side(p) >= -1e-12:
                out.append(inter(p, q))
    return out


def outline(outer: list, holes: list) -> list:
    """侧壁要用的外轮廓（纯耳切方案下就是原样，保留接口便于以后换算法）。"""
    return list(outer)


def triangulate(outer: list, holes: list) -> list:
    """外轮廓 + 孔 → 三角面（平面坐标，CCW）。

    桥接 + 耳切：三角面只用环上已有点，不新造点，与侧壁逐顶点对齐。
    （网格分解方案在薄壁件上会引入非顶点交点，改成耳切后 9 件全部水密。）
    多孔面在耳切覆盖率不足时退回「中心扇形」兜底：抽壳件的内腔底面是
    「矩形 − 四角螺柱圆」，对中心星形，扇形与边界边逐条对应，仍然不新造边界点。
    """
    o = list(outer) if poly_area(outer) > 0 else list(reversed(outer))
    hs = [list(h) if poly_area(h) < 0 else list(reversed(h)) for h in holes]
    expect = poly_area(o) + sum(poly_area(h) for h in hs)
    last = []
    for bridge in (_bridged_poly, _bridged_outer, _bridged_near):
        tris = _earclip(bridge(o, [list(h) for h in hs]))
        last = tris
        if _covers(tris, expect):
            return tris
    fan = _fan(o, hs)
    if _covers(fan, expect):
        return fan
    raise ValueError(f"带孔面三角化失败：面积 {expect:.3f} mm²，三种桥接均未覆盖")


def _covers(tris: list, expect: float) -> bool:
    """三角化是否**无重叠、无缺口**：有符号面积与绝对面积都要等于环面积。"""
    signed = sum((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
                 for a, b, c in tris) / 2.0
    absolute = sum(abs((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]))
                   for a, b, c in tris) / 2.0
    tol = 1e-6 * max(1.0, abs(expect))
    return abs(signed - expect) <= tol and abs(absolute - expect) <= tol


def _fan(outer: list, holes: list) -> list:
    """以区域中心为扇心，把每个环的每条边连成一个三角形（只在星形区域有效）。

    三角形统一转成 CCW；孔环是 CW，贡献负面积，正好扣掉孔。
    """
    c = poly_centroid(outer)
    out = []
    for ring in [outer] + holes:
        n = len(ring)
        for k in range(n):
            a, b = ring[k], ring[(k + 1) % n]
            tri_s = (a[0] - c[0]) * (b[1] - c[1]) - (a[1] - c[1]) * (b[0] - c[0])
            if abs(tri_s) < 1e-12:
                continue
            # 保持环绕向：外环 CCW 贡献正面积、孔环 CW 贡献负面积（此前统一翻成 CCW
            # 会把孔也加进面积，_covers 必失败）；扇形只适用于星形区域，由 _covers 兜底校验。
            out.append((c, a, b))
    return out


# ---------------------------------------------------------------- 3D 实体

def prism(outer: list, holes: list, t: float, z0: float = 0.0, name: str = "",
          circles: list | None = None) -> dict:
    """沿 +Z 挤出厚度 t 的实体：外轮廓 + 通孔。返回面表、三角面、体积与包围盒。

    circles：与 holes 中「真圆孔」对应的 [{cx,cy,r}]，只用于 STEP 写真圆柱面；
    STL 仍用多边形（STL 格式只有三角面，这是格式限制，不是精度偷懒）。
    """
    z1 = z0 + t
    ring = outline(outer, holes)          # 网格线已落成真实顶点，侧壁与顶/底面共用
    verts = []
    idx = {}

    def vid(p):
        key = (round(p[0], 6), round(p[1], 6), round(p[2], 6))
        if key not in idx:
            idx[key] = len(verts)
            verts.append(key)
        return idx[key]

    # 顶/底（带孔）三角化
    tris = []
    for a, b, c in triangulate(ring, holes):
        tris.append((vid((a[0], a[1], z1)), vid((b[0], b[1], z1)), vid((c[0], c[1], z1))))
        tris.append((vid((a[0], a[1], z0)), vid((c[0], c[1], z0)), vid((b[0], b[1], z0))))

    # 侧壁：每个环一圈四边形（顶点只取环上的点，与顶/底面共享，故水密）
    for r, outward in [(ring, True)] + [(h, False) for h in holes]:
        n = len(r)
        for k in range(n):
            p, q = r[k], r[(k + 1) % n]
            b0, b1 = vid((p[0], p[1], z0)), vid((q[0], q[1], z0))
            t0, t1 = vid((p[0], p[1], z1)), vid((q[0], q[1], z1))
            if outward:
                tris.append((b0, b1, t1))
                tris.append((b0, t1, t0))
            else:
                tris.append((b0, t1, b1))
                tris.append((b0, t0, t1))

    vol = (poly_area(outer) - sum(poly_area(h) for h in holes)) * t
    if vol < 0:
        tris = [(c, b, a) for a, b, c in tris]
        vol = -vol

    # STEP 用的面表：顶面（外环 CCW + 孔环 CW）、底面（反向）、侧壁四边形
    def ring3(ring, z, ccw=True):
        r = list(ring)
        if (poly_area(ring) > 0) != ccw:
            r = list(reversed(r))
        return [(x, y, z) for x, y in r]

    top = [ring3(ring, z1, True)] + [ring3(h, z1, False) for h in holes]
    bottom = [ring3(ring, z0, False)] + [ring3(h, z0, True) for h in holes]
    faces = [{"loops": top}, {"loops": bottom}]
    for r0, is_hole in [(ring, False)] + [(h, True) for h in holes]:
        r = ring3(r0, z0, True) if not is_hole else ring3(r0, z0, False)
        n = len(r)
        for k in range(n):
            p, q = r[k], r[(k + 1) % n]
            faces.append({"loops": [[(p[0], p[1], z0), (q[0], q[1], z0),
                                     (q[0], q[1], z1), (p[0], p[1], z1)]]})

    lo = [min(v[i] for v in verts) for i in range(3)]
    hi = [max(v[i] for v in verts) for i in range(3)]
    circles = list(circles or [])
    exact = None
    if circles:
        # 解析体积：外轮廓面积 − 真圆孔 πr² − 其余（矩形槽）多边形面积
        rect_area = sum(poly_area(h) for j, h in enumerate(holes)
                        if j not in set(_circle_hole_index(holes, circles)))
        exact = (poly_area(outer if poly_area(outer) > 0 else list(reversed(outer)))
                 - sum(math.pi * c["r"] ** 2 for c in circles) - rect_area) * t
    return {"name": name, "verts": verts, "tris": tris, "faces": faces,
            "volume_mm3": vol, "volume_exact_mm3": exact,
            "circles": circles, "z0": z0, "z1": z1,
            "lo": lo, "hi": hi,
            "profile_area": poly_area(outer) - sum(poly_area(h) for h in holes),
            "features": {"outer_sides": len(outer), "holes": len(holes),
                         "hole_sides": [len(h) for h in holes], "thickness_mm": t}}


def _circle_hole_index(holes: list, circles: list) -> list:
    """找出哪些孔是多边形近似圆（按外接半径与顶点数匹配），用于解析体积扣减。"""
    idx = []
    for c in circles:
        r = c["r"]
        for j, h in enumerate(holes):
            if j in idx:
                continue
            if abs(poly_area(h) - math.pi * r * r) / (math.pi * r * r) < 0.05:
                idx.append(j)
                break
    return idx


def tube(length: float, size: float, wall: float, chamfer: float = 0.0) -> dict:
    """方管：外轮廓 size×size（45° 倒角）、内腔 (size-2·wall)²，沿世界 X 挤出。"""
    outer = chamfer_rect(size, size, chamfer)
    inner = chamfer_rect(size - 2.0 * wall, size - 2.0 * wall, max(chamfer - wall, 0.0))
    g = prism(outer, [inner], length, 0.0, "tube")
    # 局部 Z（长度）→ 世界 X；局部 X → 世界 Y；局部 Y → 世界 Z
    def m(p):
        return (p[2] - length / 2.0, p[0], p[1])
    return _remap(g, m)


def _newell3(loop) -> tuple:
    n = [0.0, 0.0, 0.0]
    for k in range(len(loop)):
        a, b = loop[k], loop[(k + 1) % len(loop)]
        n[0] += (a[1] - b[1]) * (a[2] + b[2])
        n[1] += (a[2] - b[2]) * (a[0] + b[0])
        n[2] += (a[0] - b[0]) * (a[1] + b[1])
    return tuple(v / 2.0 for v in n)


def _face(loops, outward) -> dict:
    """外环法向对齐 outward；内环（孔）一律反向，符合「面孔」的绕向约定。"""
    n = _newell3(loops[0])
    if n[0] * outward[0] + n[1] * outward[1] + n[2] * outward[2] < 0:
        loops = [list(reversed(l)) for l in loops]
    return {"loops": [list(loops[0])] + [list(reversed(l)) for l in loops[1:]]}


def tube_cross_holes(length: float, size: float, wall: float, chamfer: float,
                     hole_d: float, hole_xs: list, seg: int = 12) -> dict:
    """方管 + 垂直于管轴的通孔（第二个挤出方向）。

    几何 = 外箱 − 内腔（通长） − N 个竖孔（只穿上下壁）。
    平台限制：孔必须落在「不与内腔侧壁相交」的范围内（|y| + r ≤ size/2 − wall），
    机臂 W=21、壁厚 1.6、孔在中心线 → 余量 7.3 mm，满足。
    """
    hy = hz = size / 2.0
    hb = size / 2.0 - wall
    outer2 = chamfer_rect(size, size, chamfer)
    bore2 = chamfer_rect(size - 2.0 * wall, size - 2.0 * wall, max(chamfer - wall, 0.0))
    holes2 = [circle(x, 0.0, hole_d, seg) for x in hole_xs]
    a_hole = poly_area(circle(0.0, 0.0, hole_d, seg))

    verts, idx = [], {}

    def vid(p):
        key = (round(p[0], 6), round(p[1], 6), round(p[2], 6))
        if key not in idx:
            idx[key] = len(verts)
            verts.append(key)
        return idx[key]

    def add_tris2d(tris2d, map3):
        for a, b, c in tris2d:
            tris.append((vid(map3(*a)), vid(map3(*b)), vid(map3(*c))))

    tris, faces = [], []

    def add_tri(p0, p1, p2, outward):
        u = (p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2])
        v = (p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2])
        n = (u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0])
        if n[0] * outward[0] + n[1] * outward[1] + n[2] * outward[2] < 0:
            p1, p2 = p2, p1
        tris.append((vid(p0), vid(p1), vid(p2)))

    def add_face2d(rect2d, holes2d, map3, outward):
        for a, b, c in triangulate(rect2d, holes2d):
            add_tri(map3(a), map3(b), map3(c), outward)

    def unit2(y, z):
        d = math.sqrt(y * y + z * z) or 1.0
        return (0.0, y / d, z / d)

    # 外顶 / 外底：倒角后平顶只剩 y ∈ ±(hy−倒角)，边界必须与侧壁顶点一致
    y_flat = hy - chamfer
    top_rect = [(0.0, -y_flat), (length, -y_flat), (length, y_flat), (0.0, y_flat)]
    bore_rect = [(0.0, -hb), (length, -hb), (length, hb), (0.0, hb)]

    # 外顶 / 外底（带竖孔）
    for z, out in ((hz, (0.0, 0.0, 1.0)), (-hz, (0.0, 0.0, -1.0))):
        faces.append(_face([[(x, y, z) for x, y in top_rect]]
                           + [[(x, y, z) for x, y in h] for h in holes2], out))
        add_face2d(top_rect, holes2, lambda t, z=z: (t[0], t[1], z), out)

    # 内腔顶 / 底（同一批竖孔穿过）
    for z, out in ((hb, (0.0, 0.0, -1.0)), (-hb, (0.0, 0.0, 1.0))):
        faces.append(_face([[(x, y, z) for x, y in bore_rect]]
                           + [[(x, y, z) for x, y in h] for h in holes2], out))
        add_face2d(bore_rect, holes2, lambda t, z=z: (t[0], t[1], z), out)

    # 两端环面（外轮廓 − 内腔）
    for x, out in ((0.0, (-1.0, 0.0, 0.0)), (length, (1.0, 0.0, 0.0))):
        faces.append(_face([[(x, y, z) for y, z in outer2]]
                           + [[(x, y, z) for y, z in bore2]], out))
        add_face2d(outer2, [bore2], lambda t, x=x: (x, t[0], t[1]), out)

    # 外壁（法向朝外）/ 内腔壁（法向朝腔内 = 材料外侧）
    # 注意：z=±hz 的平顶/平底已由带孔的矩形面代替，这里跳过，避免同一块面出两次
    for ring, inward, flat_z in ((outer2, False, hz), (bore2, True, hb)):
        n = len(ring)
        for k in range(n):
            (y0, z0), (y1, z1) = ring[k], ring[(k + 1) % n]
            if abs(z0 - z1) < 1e-9 and abs(abs(z0) - flat_z) < 1e-9:
                continue
            ym, zm = (y0 + y1) / 2.0, (z0 + z1) / 2.0
            d = math.sqrt(ym * ym + zm * zm) or 1.0
            out = unit2(-ym / d, -zm / d) if inward else unit2(ym / d, zm / d)
            quad = [(0.0, y0, z0), (0.0, y1, z1), (length, y1, z1), (length, y0, z0)]
            faces.append(_face([quad], out))
            add_tri(quad[0], quad[1], quad[2], out)
            add_tri(quad[0], quad[2], quad[3], out)

    # 竖孔孔壁：上下各一段（每段高 = wall），法向指向孔轴
    for cx, ring in zip(hole_xs, holes2):
        nn = len(ring)
        for z0, z1 in ((hb, hz), (-hz, -hb)):
            for k in range(nn):
                p, q = ring[k], ring[(k + 1) % nn]
                mx, my = (p[0] + q[0]) / 2.0 - cx, (p[1] + q[1]) / 2.0
                d = math.sqrt(mx * mx + my * my) or 1.0
                out = (-mx / d, -my / d, 0.0)
                quad = [(p[0], p[1], z0), (q[0], q[1], z0), (q[0], q[1], z1), (p[0], p[1], z1)]
                faces.append(_face([quad], out))
                add_tri(quad[0], quad[1], quad[2], out)
                add_tri(quad[0], quad[2], quad[3], out)

    vol = ((poly_area(outer2) - poly_area(bore2)) * length
           - len(hole_xs) * 2.0 * a_hole * wall)
    if volume({"verts": verts, "tris": tris}) < 0:
        tris = [(c, b, a) for a, b, c in tris]
        faces = [{"loops": [list(reversed(l)) for l in f["loops"]]} for f in faces]

    lo = [min(v[i] for v in verts) for i in range(3)]
    hi = [max(v[i] for v in verts) for i in range(3)]
    return {"name": "tube_cross", "verts": verts, "tris": tris, "faces": faces,
            "volume_mm3": vol, "lo": lo, "hi": hi,
            "profile_area": poly_area(outer2) - poly_area(bore2),
            "features": {"outer_sides": len(outer2), "holes": len(hole_xs),
                         "hole_sides": [seg] * len(hole_xs), "thickness_mm": wall,
                         "cross_hole_d_mm": hole_d,
                         "cross_hole_axes": "Z（垂直于管轴）"}}


def open_tray(w: float, h: float, height: float, wall: float = 1.6, floor_t: float = 1.6,
              fillet: float = 0.0, bosses: list | None = None, seg: int = 16,
              name: str = "tray", floor_holes: list | None = None,
              inner_fillet: float | None = None) -> dict:
    """开口朝上的抽壳件（按**打印姿态**建，开口朝 +Z）：底板 + 等壁厚侧壁 + 顶圈 + 螺柱。

    与 prism 的区别：prism 是「实心板 + 通孔」，本函数是「掏出内腔」的薄壁件，
    体积、壁厚与首层接触面都由面表直接给出，可被 partgate 的壁厚射线与悬垂判据复核。

    bosses: [{"cx","cy","od","hole_d","top_z","through"}]；
      through=False（默认）：从螺柱顶面往下打的**盲孔**，孔底落在底板顶面（外观面完整）；
      through=True：孔一直穿到底面（沉台/过孔螺柱），此时底板对应位置不再有材料。
    floor_holes: [{"ring": [...]}] 或 [{"cx","cy","d"}]，底板上的通孔/长槽（穿底板，不进侧壁）。
    inner_fillet：内腔四角半径，默认 fillet−wall；按弦长自动减段，避免 <0.5 mm 折边。

    面表全部是平面面（圆孔为 n 边形），所以 STEP 走通用 solid_brep，不需要圆柱面特例。
    """
    if fillet <= 0 and (bosses or floor_holes):
        fillet = wall + 1.6
    wall_t = float(wall)
    if fillet > 0:
        fillet = max(fillet, wall + 1.6)
    inner_r = max(fillet - wall, 0.0) if inner_fillet is None else max(inner_fillet, 0.0)
    seg_r = arc_segments(inner_r)
    outer = rounded_rect(w, h, fillet, arc_segments(fillet)) if fillet > 0 else rect(0.0, 0.0, w, h)
    inner = (rounded_rect(w - 2.0 * wall, h - 2.0 * wall, inner_r, seg_r)
             if inner_r > 0 else rect(0.0, 0.0, w - 2.0 * wall, h - 2.0 * wall))
    bs = [dict(b) for b in (bosses or [])]
    for b in bs:
        b["ring"] = circle(b["cx"], b["cy"], b["od"], seg)
        b["hole"] = circle(b["cx"], b["cy"], b["hole_d"], seg)
        b["top_z"] = min(float(b.get("top_z", height - 1.0)), height)
        b["through"] = bool(b.get("through", False))
    fhs = []
    for fh in (floor_holes or []):
        ring = fh.get("ring") or circle(fh["cx"], fh["cy"], fh["d"], seg)
        fhs.append({"ring": ring, "area": poly_area(ring)})

    verts, idx = [], {}

    def vid(p):
        key = (round(p[0], 6), round(p[1], 6), round(p[2], 6))
        if key not in idx:
            idx[key] = len(verts)
            verts.append(key)
        return idx[key]

    tris, faces = [], []

    def add_tri(p0, p1, p2, outward):
        u = (p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2])
        v = (p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2])
        n = (u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0])
        if n[0] * outward[0] + n[1] * outward[1] + n[2] * outward[2] < 0:
            p1, p2 = p2, p1
        tris.append((vid(p0), vid(p1), vid(p2)))

    def add_face2d(loops2d, z, outward):
        loops3 = [[(x, y, z) for x, y in loop] for loop in loops2d]
        faces.append(_face(loops3, outward))
        for a, b, c in triangulate(loops2d[0], loops2d[1:]):
            add_tri((a[0], a[1], z), (b[0], b[1], z), (c[0], c[1], z), outward)

    def wall(ring2d, z0, z1, outward_fn):
        n = len(ring2d)
        for k in range(n):
            p, q = ring2d[k], ring2d[(k + 1) % n]
            out = outward_fn(p, q)
            quad = [(p[0], p[1], z0), (q[0], q[1], z0), (q[0], q[1], z1), (p[0], p[1], z1)]
            faces.append(_face([quad], out))
            add_tri(quad[0], quad[1], quad[2], out)
            add_tri(quad[0], quad[2], quad[3], out)

    def ccw_outward(p, q):
        """CCW 外环：边 p→q 的外法向（右侧）为 (dy, -dx)。"""
        dx, dy = q[0] - p[0], q[1] - p[1]
        d = math.sqrt(dx * dx + dy * dy) or 1.0
        return (dy / d, -dx / d, 0.0)

    def ccw_inward(p, q):
        """CCW 环的内法向（左侧）为 (-dy, dx)：内腔壁与孔壁都指向空腔。"""
        dx, dy = q[0] - p[0], q[1] - p[1]
        d = math.sqrt(dx * dx + dy * dy) or 1.0
        return (-dy / d, dx / d, 0.0)

    # 底板（贴床面，法向 -Z；底板通孔/长槽 + 过孔螺柱的孔都是内环）
    add_face2d([outer] + [b["hole"] for b in bs if b["through"]]
               + [fh["ring"] for fh in fhs], 0.0, (0.0, 0.0, -1.0))
    # 外壁、内壁
    wall(outer, 0.0, height, ccw_outward)
    wall(inner, floor_t, height, ccw_inward)
    # 顶圈（外环 − 内腔）
    add_face2d([outer, inner], height, (0.0, 0.0, 1.0))
    # 内腔底面（带螺柱外圆孔 + 底板通孔）
    add_face2d([inner] + [b["ring"] for b in bs] + [fh["ring"] for fh in fhs],
               floor_t, (0.0, 0.0, 1.0))
    # 底板通孔/长槽的孔壁（贯穿 0..floor_t）
    for fh in fhs:
        wall(fh["ring"], 0.0, floor_t, ccw_inward)
    # 螺柱：外壁 + 顶环 + 孔壁（盲孔/通孔两种）+ 盲孔底
    for b in bs:
        wall(b["ring"], floor_t, b["top_z"], ccw_outward)
        add_face2d([b["ring"], b["hole"]], b["top_z"], (0.0, 0.0, 1.0))
        if b["through"]:
            wall(b["hole"], 0.0, b["top_z"], ccw_inward)
        else:
            wall(b["hole"], floor_t, b["top_z"], ccw_inward)
            add_face2d([b["hole"]], floor_t, (0.0, 0.0, 1.0))

    vol = (poly_area(outer) * height - poly_area(inner) * (height - floor_t)
           + sum((poly_area(b["ring"]) - poly_area(b["hole"])) * (b["top_z"] - floor_t)
                 for b in bs)
           - sum(fh["area"] * floor_t for fh in fhs)
           - sum(poly_area(b["hole"]) * floor_t for b in bs if b["through"]))
    if volume({"verts": verts, "tris": tris}) < 0:
        tris = [(c, b, a) for a, b, c in tris]
        faces = [{"loops": [list(reversed(l)) for l in f["loops"]]} for f in faces]
        vol = -vol

    lo = [min(v[i] for v in verts) for i in range(3)]
    hi = [max(v[i] for v in verts) for i in range(3)]
    return {"name": name, "verts": verts, "tris": tris, "faces": faces,
            "volume_mm3": vol, "volume_exact_mm3": vol, "circles": [],
            "lo": lo, "hi": hi, "profile_area": poly_area(outer),
            "features": {"outer_sides": len(outer),
                         "holes": len(bs) + len(fhs),
                         "hole_sides": [seg] * len(bs) + [len(fh["ring"]) for fh in fhs],
                         "thickness_mm": wall_t, "floor_mm": floor_t,
                         "height_mm": height, "wall_mm": wall_t,
                         "boss_count": len(bs), "floor_hole_count": len(fhs),
                         "through_bosses": sum(1 for b in bs if b["through"]),
                         "boss_od_mm": (bs[0]["od"] if bs else None),
                         "pilot_mm": (bs[0]["hole_d"] if bs else None),
                         "struct_t_mm": floor_t, "shell": "tray",
                         "inner_radius_mm": inner_r}}


def _bbox(ring: list) -> tuple:
    xs = [p[0] for p in ring]
    ys = [p[1] for p in ring]
    return (min(xs), min(ys), max(xs), max(ys))


def _bbox_overlap(a: list, b: list, pad: float = 0.0) -> bool:
    xa0, ya0, xa1, ya1 = _bbox(a)
    xb0, yb0, xb1, yb1 = _bbox(b)
    return not (xa1 + pad <= xb0 or xb1 + pad <= xa0 or ya1 + pad <= yb0 or yb1 + pad <= ya0)


def _point_in_poly(p, ring: list) -> bool:
    x, y = p
    inside = False
    n = len(ring)
    for k in range(n):
        x1, y1 = ring[k]
        x2, y2 = ring[(k + 1) % n]
        if (y1 > y) != (y2 > y):
            if x < (x2 - x1) * (y - y1) / (y2 - y1) + x1:
                inside = not inside
    return inside


def pocketed_plate(outer: list, holes: list, pockets: list, t: float, floor_t: float,
                   name: str = "pocket", circles: list | None = None) -> dict:
    """单面减重口袋板：外轮廓 + 上表面若干**盲口袋**（深 t−floor_t）+ 贯穿全厚的孔。

    与 prism 的区别：prism 是等厚实心板；本函数的承力带（口袋之间的筋）保持全厚 t，
    口袋只挖掉上表面一层。口袋与孔必须互不相交（本函数按包围盒+包含关系硬判，
    相交直接抛错，不生成自交实体）。

    口袋件走通用面表（多腔体），STEP 里孔壁是多边形，不再是 CYLINDRICAL_SURFACE。
    """
    pockets = [list(p) for p in pockets]
    for i, pk in enumerate(pockets):
        if poly_area(pk) < 0:
            pockets[i] = list(reversed(pk))
    if poly_area(outer) < 0:
        outer = list(reversed(outer))
    for pk in pockets:
        for h in holes:
            if _bbox_overlap(pk, h, 0.0):
                raise ValueError(f"{name}: 口袋与孔/槽相交（包围盒重叠），请调整口袋位置")
        for q in pockets:
            if q is not pk and _bbox_overlap(pk, q, 0.0):
                raise ValueError(f"{name}: 两个口袋包围盒重叠")
        if not all(_point_in_poly(p, outer) for p in pk):
            raise ValueError(f"{name}: 口袋超出外轮廓")
    if t - floor_t <= 0:
        raise ValueError(f"{name}: 口袋深度必须为正（t={t}, floor_t={floor_t}）")

    verts, idx = [], {}

    def vid(p):
        key = (round(p[0], 6), round(p[1], 6), round(p[2], 6))
        if key not in idx:
            idx[key] = len(verts)
            verts.append(key)
        return idx[key]

    tris, faces = [], []

    def add_tri(p0, p1, p2, outward):
        u = (p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2])
        v = (p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2])
        n = (u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0])
        if n[0] * outward[0] + n[1] * outward[1] + n[2] * outward[2] < 0:
            p1, p2 = p2, p1
        tris.append((vid(p0), vid(p1), vid(p2)))

    def add_face2d(loops2d, z, outward):
        loops3 = [[(x, y, z) for x, y in loop] for loop in loops2d]
        faces.append(_face(loops3, outward))
        for a, b, c in triangulate(loops2d[0], loops2d[1:]):
            add_tri((a[0], a[1], z), (b[0], b[1], z), (c[0], c[1], z), outward)

    def wall(ring2d, z0, z1, outward_fn):
        n = len(ring2d)
        for k in range(n):
            p, q = ring2d[k], ring2d[(k + 1) % n]
            out = outward_fn(p, q)
            quad = [(p[0], p[1], z0), (q[0], q[1], z0), (q[0], q[1], z1), (p[0], p[1], z1)]
            faces.append(_face([quad], out))
            add_tri(quad[0], quad[1], quad[2], out)
            add_tri(quad[0], quad[2], quad[3], out)

    def ccw_outward(p, q):
        dx, dy = q[0] - p[0], q[1] - p[1]
        d = math.sqrt(dx * dx + dy * dy) or 1.0
        return (dy / d, -dx / d, 0.0)

    def ccw_inward(p, q):
        dx, dy = q[0] - p[0], q[1] - p[1]
        d = math.sqrt(dx * dx + dy * dy) or 1.0
        return (-dy / d, dx / d, 0.0)

    z_floor = t - floor_t
    # 底面（法向 -Z，带贯穿孔）
    add_face2d([outer] + holes, 0.0, (0.0, 0.0, -1.0))
    # 外壁（全高）
    wall(outer, 0.0, t, ccw_outward)
    # 上表面（外轮廓 − 口袋 − 贯穿孔）
    add_face2d([outer] + pockets + holes, t, (0.0, 0.0, 1.0))
    # 口袋底 + 口袋壁
    for pk in pockets:
        add_face2d([pk], z_floor, (0.0, 0.0, 1.0))
        wall(pk, z_floor, t, ccw_inward)
    # 贯穿孔壁（0..t）
    for h in holes:
        wall(h, 0.0, t, ccw_inward)

    vol = (poly_area(outer) * t - sum(poly_area(pk) * (t - z_floor) for pk in pockets)
           - sum(poly_area(h) * t for h in holes))
    if volume({"verts": verts, "tris": tris}) < 0:
        tris = [(c, b, a) for a, b, c in tris]
        faces = [{"loops": [list(reversed(l)) for l in f["loops"]]} for f in faces]
        vol = -vol

    lo = [min(v[i] for v in verts) for i in range(3)]
    hi = [max(v[i] for v in verts) for i in range(3)]
    return {"name": name, "verts": verts, "tris": tris, "faces": faces,
            "volume_mm3": vol, "volume_exact_mm3": vol, "circles": [],
            "lo": lo, "hi": hi, "profile_area": poly_area(outer),
            "features": {"outer_sides": len(outer), "holes": len(holes),
                         "hole_sides": [len(h) for h in holes],
                         "thickness_mm": t, "floor_mm": floor_t,
                         "pocket_count": len(pockets), "pocket_depth_mm": t - z_floor,
                         "struct_t_mm": floor_t, "shell": "pocket"}}


def trapezoid(cx: float, cy: float, bottom_w: float, top_w: float, h: float) -> list:
    """梯形（CCW）：底边 bottom_w、顶边 top_w、高 h，中心 (cx, cy)。榫头/燕尾槽截面。"""
    y0, y1 = cy - h / 2.0, cy + h / 2.0
    return [(cx - bottom_w / 2.0, y0), (cx + bottom_w / 2.0, y0),
            (cx + top_w / 2.0, y1), (cx - top_w / 2.0, y1)]


def counterbore_plate(w: float, h: float, t: float, features: list | None = None,
                      chamfer: float = 0.0, fillet: float = 0.0,
                      name: str = "plate", seg: int = 16) -> dict:
    """平板 + 通孔 / 沉头孔 / 多边形通槽（沉头孔大径段从顶面 z=t 往下 cb_depth）。

    features:
      {"type": "through_hole", "cx", "cy", "d"}            通孔（贯穿 t）
      {"type": "counterbore", "cx", "cy", "d", "cb_d", "cd"} 沉头孔：小径 d 贯穿，大径 cb_d 深 cd
      {"type": "slot", "ring": [...]}                      任意多边形通槽（如卡扣窗/燕尾槽）
    顶面在 z=t、底面在 z=0；面表全为平面面，沿用 open_tray/pocketed_plate 的 B-rep 约定。
    """
    features = list(features or [])
    if chamfer > 0:
        outer = chamfer_rect(w, h, chamfer)
    elif fillet > 0:
        outer = rounded_rect(w, h, fillet, arc_segments(fillet))
    else:
        outer = rect(0.0, 0.0, w, h)
    holes, cbs, slots = [], [], []
    for f in features:
        ty = f.get("type", "through_hole")
        if ty == "counterbore":
            d, cd, cbd = float(f["d"]), float(f["cb_d"]), float(f["cb_depth"])
            if cd <= 0 or cd >= t:
                raise ValueError(f"{name}: 沉头深度必须在 (0, {t}) 内")
            if cbd <= d:
                raise ValueError(f"{name}: 沉头孔径必须大于穿孔径")
            cbs.append({"cx": f["cx"], "cy": f["cy"], "d": d, "cb_d": cd,
                        "cb_depth": cbd, "cb_ring": circle(f["cx"], f["cy"], cd, seg),
                        "ring": circle(f["cx"], f["cy"], d, seg)})
        elif ty == "slot":
            slots.append(list(f["ring"]))
        elif ty in ("through_hole", "screw_hole", "pin_hole", "pin", "interference_bore"):
            holes.append({"cx": f["cx"], "cy": f["cy"], "d": float(f["d"]),
                          "ring": circle(f["cx"], f["cy"], float(f["d"]), seg)})
        else:
            raise ValueError(f"{name}: 不支持的板特征类型 {ty}")
    top_holes = [c["cb_ring"] for c in cbs] + [h["ring"] for h in holes] + slots
    bot_holes = [c["ring"] for c in cbs] + [h["ring"] for h in holes] + slots

    verts, idx = [], {}

    def vid(p):
        key = (round(p[0], 6), round(p[1], 6), round(p[2], 6))
        if key not in idx:
            idx[key] = len(verts)
            verts.append(key)
        return idx[key]

    tris, faces = [], []

    def add_tri(p0, p1, p2, outward):
        u = (p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2])
        v = (p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2])
        n = (u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0])
        if n[0] * outward[0] + n[1] * outward[1] + n[2] * outward[2] < 0:
            p1, p2 = p2, p1
        tris.append((vid(p0), vid(p1), vid(p2)))

    def add_face2d(loops2d, z, outward):
        loops3 = [[(x, y, z) for x, y in loop] for loop in loops2d]
        faces.append(_face(loops3, outward))
        for a, b, c in triangulate(loops2d[0], loops2d[1:]):
            add_tri((a[0], a[1], z), (b[0], b[1], z), (c[0], c[1], z), outward)

    def wall(ring2d, z0, z1, outward_fn):
        n = len(ring2d)
        for k in range(n):
            p, q = ring2d[k], ring2d[(k + 1) % n]
            out = outward_fn(p, q)
            quad = [(p[0], p[1], z0), (q[0], q[1], z0), (q[0], q[1], z1), (p[0], p[1], z1)]
            faces.append(_face([quad], out))
            add_tri(quad[0], quad[1], quad[2], out)
            add_tri(quad[0], quad[2], quad[3], out)

    def ccw_outward(p, q):
        dx, dy = q[0] - p[0], q[1] - p[1]
        d = math.sqrt(dx * dx + dy * dy) or 1.0
        return (dy / d, -dx / d, 0.0)

    def ccw_inward(p, q):
        dx, dy = q[0] - p[0], q[1] - p[1]
        d = math.sqrt(dx * dx + dy * dy) or 1.0
        return (-dy / d, dx / d, 0.0)

    add_face2d([outer] + bot_holes, 0.0, (0.0, 0.0, -1.0))
    wall(outer, 0.0, t, ccw_outward)
    add_face2d([outer] + top_holes, t, (0.0, 0.0, 1.0))
    for h in holes:
        wall(h["ring"], 0.0, t, ccw_inward)
    for s in slots:
        wall(s, 0.0, t, ccw_inward)
    for c in cbs:
        z_cb = t - c["cb_depth"]
        wall(c["cb_ring"], z_cb, t, ccw_inward)
        add_face2d([c["cb_ring"], c["ring"]], z_cb, (0.0, 0.0, 1.0))
        wall(c["ring"], 0.0, z_cb, ccw_inward)

    vol = (poly_area(outer) * t
           - sum(poly_area(c["cb_ring"]) * c["cb_depth"]
                 + poly_area(c["ring"]) * (t - c["cb_depth"]) for c in cbs)
           - sum(poly_area(h["ring"]) for h in holes) * t
           - sum(poly_area(s) for s in slots) * t)
    if volume({"verts": verts, "tris": tris}) < 0:
        tris = [(c, b, a) for a, b, c in tris]
        faces = [{"loops": [list(reversed(l)) for l in f["loops"]]} for f in faces]
        vol = -vol

    lo = [min(v[i] for v in verts) for i in range(3)]
    hi = [max(v[i] for v in verts) for i in range(3)]
    return {"name": name, "verts": verts, "tris": tris, "faces": faces,
            "volume_mm3": vol, "volume_exact_mm3": vol, "circles": [],
            "lo": lo, "hi": hi, "profile_area": poly_area(outer),
            "features": {"outer_sides": len(outer),
                         "holes": len(holes) + len(cbs) + len(slots),
                         "hole_sides": [seg] * (len(holes) + len(cbs))
                                       + [len(s) for s in slots],
                         "thickness_mm": t, "counterbore_count": len(cbs),
                         "slot_count": len(slots)}}


def _remap(g: dict, fn) -> dict:
    verts = [fn(v) for v in g["verts"]]
    lo = [min(v[i] for v in verts) for i in range(3)]
    hi = [max(v[i] for v in verts) for i in range(3)]
    g = dict(g)
    g["verts"] = verts
    g["faces"] = [{"loops": [[fn(p) for p in loop] for loop in f["loops"]]} for f in g["faces"]]
    g["lo"] = lo
    g["hi"] = hi
    return g


def translate(g: dict, dx: float, dy: float, dz: float) -> dict:
    return _remap(g, lambda p: (p[0] + dx, p[1] + dy, p[2] + dz))


def mesh(g: dict) -> tuple:
    """STL 用：(顶点表, 三角面索引)，三角面已按外向 CCW。"""
    return g["verts"], g["tris"]


def bbox(g: dict) -> tuple:
    return g["lo"], g["hi"]


def volume(g: dict) -> float:
    """用发散定理独立复算体积（不信任 prism 里的解析式）。"""
    v = 0.0
    for a, b, c in g["tris"]:
        pa, pb, pc = g["verts"][a], g["verts"][b], g["verts"][c]
        v += (pa[0] * (pb[1] * pc[2] - pb[2] * pc[1])
              - pa[1] * (pb[0] * pc[2] - pb[2] * pc[0])
              + pa[2] * (pb[0] * pc[1] - pb[1] * pc[0])) / 6.0
    return v


# ---------------------------------------------------------------- 各件特征

def feature_spec(part: str, dims: list, process: str = "") -> dict:
    """特征的唯一事实源：外轮廓、孔、槽、圆角半径。名义网格与 CAD 生产件都读它。

    这里的数字是**设计假设**（按机臂/四角/云台安装位排布，未与真实机架孔距核对），
    写进 each-part 报告；CAD 侧只负责把这些特征变成真曲面，不另编一套尺寸。

    fillet：
      top_bottom_mm — 顶/底周圈圆角半径（CAD 里是圆柱面 + 圆环面，不是折面）
      corner_radius_mm — 竖向四角半径（凸圆角）
      inner_radius_mm — 内腔/槽的凹圆角半径（CNC 内圆角下限 1.5）
    """
    L, W, T = float(dims[0]), float(dims[1]), float(dims[2])
    prof = _profile_features().get(part)
    if prof:
        spec = json.loads(json.dumps(prof))
        spec["part"] = part
        spec["dims_mm"] = [L, W, T]
        spec.setdefault("tube", None)
        spec.setdefault("holes", [])
        spec.setdefault("slots", [])
        spec.setdefault("cross_holes_x", [])
        spec.setdefault("outline", {"shape": "rect", "corner_radius_mm": 0.0, "segments": 4})
        spec.setdefault("fillet", {"top_bottom_mm": 0.0, "corner_radius_mm": 0.0,
                                   "inner_radius_mm": 1.5})
        return spec
    spec = {"part": part, "kind": "plate", "dims_mm": [L, W, T],
            "outline": {"shape": "rect", "corner_radius_mm": 0.0, "segments": 4},
            "holes": [], "slots": [], "cross_holes_x": [],
            "fillet": {"top_bottom_mm": 1.0, "corner_radius_mm": 0.0,
                       "inner_radius_mm": 1.5},
            "tube": None}

    if part == "body_frame":
        for k in range(12):
            cx = 78.0 * math.cos(2 * math.pi * k / 12)
            cy = 34.0 * math.sin(2 * math.pi * k / 12)
            spec["holes"].append({"cx": cx, "cy": cy, "d": 2.5 if k % 3 == 0 else 3.4,
                                  "kind": "tap_drill" if k % 3 == 0 else "through"})
        spec["holes"].append({"cx": 0.0, "cy": 0.0, "d": 10.0, "kind": "through"})
        spec["outline"] = {"shape": "rounded_rect", "corner_radius_mm": 2.0, "segments": 4}
        spec["fillet"].update({"top_bottom_mm": 1.0, "corner_radius_mm": 2.0})
        # 底盘保持 4 mm 实心：当前坠落工况板应力 151.6 MPa，按 1/t² 抽壳到 1.6 mm 约 947 MPa，
# 远超 184 MPa 许用（SF 1.5）→ 必须先加筋或换 7075-T6；口径见 链路与断点说明 §31
        return spec

    if part == "battery_tray":
        for sx in (-1, 1):
            for sy in (-1, 1):
                spec["holes"].append({"cx": sx * (L / 2 - 7.0), "cy": sy * (W / 2 - 7.0),
                                      "d": 3.4, "kind": "through"})
        for sx in (-1, 1):
            spec["slots"].append({"cx": sx * L * 0.18, "cy": 0.0, "w": 16.0, "h": 6.0,
                                  "r": 1.5, "kind": "strap_slot"})
        spec["outline"] = {"shape": "rounded_rect", "corner_radius_mm": 3.4, "segments": 4}
        spec["fillet"].update({"top_bottom_mm": 1.0, "corner_radius_mm": 3.4})
        # 电池仓框：开口朝上的浅盘（底板 1.6 + 侧壁 1.6），4 个过孔螺柱 + 2 条绑带槽
        spec["shell"] = {"kind": "tray", "wall_mm": 1.6, "floor_mm": 1.6,
                         "corner_radius_mm": 3.4, "inner_radius_mm": 1.8, "segments": 4,
                         "bosses": [{"cx": sx * (L / 2 - 7.0), "cy": sy * (W / 2 - 7.0),
                                     "od": 7.0, "hole_d": 3.4, "top_z": T, "through": True}
                                    for sx in (-1, 1) for sy in (-1, 1)],
                         "slots": [{"cx": sx * L * 0.18, "cy": 0.0, "w": 16.0, "h": 6.0}
                                   for sx in (-1, 1)]}
        return spec

    if part.startswith("arm"):
        spec.update({"kind": "tube", "dims_mm": [L, W, T],
                     "cross_holes_x": [9.0, L - 9.0],
                     "tube": {"side_mm": W, "wall_mm": 1.6, "chamfer_mm": 1.0,
                              "cross_hole_d_mm": 3.2,
                              "outer_radius_mm": 0.6, "inner_radius_mm": 1.5},
                     "fillet": {"top_bottom_mm": 0.0, "corner_radius_mm": 0.6,
                                "inner_radius_mm": 1.5}})
        return spec

    if part.startswith("leg"):
        for sy in (-1, 1):
            spec["holes"].append({"cx": 0.0, "cy": sy * (W / 2 - 9.0), "d": 3.4,
                                  "kind": "through"})
        spec["holes"].append({"cx": 0.0, "cy": 0.0, "d": 6.0, "kind": "through"})
        spec["outline"] = {"shape": "chamfer_rect", "chamfer_mm": 1.5,
                           "corner_radius_mm": 0.0, "segments": 4}
        spec["fillet"].update({"top_bottom_mm": 1.0, "corner_radius_mm": 0.0})
        # 起落架腿：两条减重口袋（底厚 3.0），孔位保持全厚承力
        py_out = W / 2.0 - 14.0
        spec["shell"] = {"kind": "pocket", "floor_mm": 3.0, "segments": 2,
                         "pockets": [{"cx": 0.0, "cy": sy * (5.0 + py_out) / 2.0,
                                      "w": L - 5.0, "h": py_out - 5.0, "r": 2.0}
                                     for sy in (-1, 1)],
                         "keep_full_thickness": "两端安装孔与中心减重孔周围保持 8 mm 全厚"}
        return spec

    if part == "gimbal_bracket":
        for sx in (-1, 1):
            for sy in (-1, 1):
                spec["holes"].append({"cx": sx * (L / 2 - 7.0), "cy": sy * (W / 2 - 7.0),
                                      "d": 3.2, "kind": "through"})
        spec["holes"].append({"cx": 0.0, "cy": 0.0, "d": 20.0, "kind": "through"})
        spec["outline"] = {"shape": "rounded_rect", "corner_radius_mm": 4.0, "segments": 4}
        spec["fillet"].update({"top_bottom_mm": 1.0, "corner_radius_mm": 4.0})
        # 云台支架：浅盘（底板 3.0 + 侧壁 2.5），4 个过孔螺柱 + 中心 φ20 过孔
        spec["shell"] = {"kind": "tray", "wall_mm": 2.5, "floor_mm": 3.0,
                         "corner_radius_mm": 4.0, "inner_radius_mm": 1.5, "segments": 16,
                         "bosses": [{"cx": sx * (L / 2 - 7.0), "cy": sy * (W / 2 - 7.0),
                                     "od": 7.0, "hole_d": 3.2, "top_z": T, "through": True}
                                    for sx in (-1, 1) for sy in (-1, 1)],
                         "floor_holes": [{"cx": 0.0, "cy": 0.0, "d": 20.0}]}
        return spec

    return spec


def build(part: str, dims: list, process: str) -> dict:
    """名义网格：按 feature_spec 生成「截面 + 孔 + 挤出」实体（零依赖回退链）。

    CAD 生产件（cad_fillet_export.py）读同一份 feature_spec，但会用真圆角曲面；
    这里保持多边形近似，两者包围盒一致，体积差写进报告。
    """
    spec = feature_spec(part, dims, process)
    L, W, T = spec["dims_mm"]

    if spec["kind"] == "tube":
        tube = spec["tube"]
        g = tube_cross_holes(L, tube["side_mm"], tube["wall_mm"], tube["chamfer_mm"],
                             tube["cross_hole_d_mm"], spec["cross_holes_x"])
        return translate(g, -L / 2.0, 0.0, 0.0)

    holes = [hole(h["cx"], h["cy"], h["d"]) for h in spec["holes"]]
    circles = [{"cx": h["cx"], "cy": h["cy"], "r": h["d"] / 2.0} for h in spec["holes"]]
    holes += [rect(s["cx"], s["cy"], s["w"], s["h"]) for s in spec["slots"]]
    if spec["outline"]["shape"] == "chamfer_rect":
        outer = chamfer_rect(L, W, spec["outline"]["chamfer_mm"])
    elif spec["outline"]["shape"] == "rounded_rect":
        outer = rounded_rect(L, W, spec["outline"]["corner_radius_mm"],
                             spec["outline"].get("segments", 4))
    else:
        outer = rect(0.0, 0.0, L, W)

    shell = spec.get("shell") or {}
    if shell.get("kind") == "tray":
        # 抽壳件：孔在底板/螺柱上，外壳由 open_tray 生成（不是 prism + 通孔）
        floor_holes = [{"cx": s["cx"], "cy": s["cy"],
                        "ring": rect(s["cx"], s["cy"], s["w"], s["h"])}
                       for s in shell.get("slots", [])]
        floor_holes += [{"cx": h["cx"], "cy": h["cy"], "d": h["d"]}
                        for h in shell.get("floor_holes", [])]
        g = open_tray(L, W, T, wall=shell["wall_mm"], floor_t=shell["floor_mm"],
                      fillet=shell["corner_radius_mm"], bosses=shell.get("bosses"),
                      floor_holes=floor_holes,
                      inner_fillet=shell.get("inner_radius_mm"), name=part)
        g["features"]["fillet_r_mm"] = shell["corner_radius_mm"]
        g["features"]["fillet_segments"] = spec["outline"].get("segments", 4)
        return g

    if shell.get("kind") == "pocket":
        pockets = [rounded_rect_at(p["cx"], p["cy"], p["w"], p["h"],
                                   p.get("r", 0.0), shell.get("segments", 2))
                   for p in shell.get("pockets", [])]
        g = pocketed_plate(outer, holes, pockets, T, shell["floor_mm"], part)
        if spec["outline"]["shape"] == "rounded_rect":
            g = _with_fillet(g, spec["outline"]["corner_radius_mm"],
                             spec["outline"].get("segments", 4))
        return g

    g = prism(outer, holes, T, 0.0, part, circles=circles)
    if spec["fillet"]["corner_radius_mm"] > 0:
        g = _with_fillet(g, spec["fillet"]["corner_radius_mm"],
                         spec["outline"].get("segments", 4))
    return g


def _with_fillet(g: dict, r: float, seg: int) -> dict:
    g["features"]["fillet_r_mm"] = r
    g["features"]["fillet_segments"] = seg
    return g


def describe(g: dict) -> list:
    """把特征写成中文，进 nominal.json 与图纸注记。"""
    f = g["features"]
    out = []
    if f["holes"]:
        kinds = {}
        for n in f["hole_sides"]:
            kinds[n] = kinds.get(n, 0) + 1
        desc = "、".join(f"{n} 边形孔 ×{c}" if n > 4 else f"矩形槽 ×{c}" for n, c in kinds.items())
        out.append(f'通孔 {f["holes"]} 个（{desc}）')
        if f.get("cross_hole_axes"):
            out.append(f'孔轴 {f["cross_hole_axes"]}，φ{f["cross_hole_d_mm"]:g}（穿上下壁）')
    if f.get("fillet_r_mm"):
        out.append(f'四角 R{f["fillet_r_mm"]:g} 圆角（{f["fillet_segments"]} 段折面近似）')
    elif f["outer_sides"] > 4:
        out.append(f'外轮廓 {f["outer_sides"]} 边形（含 45° 倒角）')
    if f.get("shell") == "tray":
        out.append(f'开口抽壳：底板 {f["floor_mm"]:g} mm + 侧壁 {f["wall_mm"]:g} mm，'
                   f'内腔深 {f["height_mm"] - f["floor_mm"]:g} mm')
        if f.get("boss_count"):
            out.append(f'螺柱 ×{f["boss_count"]}（φ{f["boss_od_mm"]:g} / '
                       f'{"过孔" if f.get("through_bosses") else "盲孔"} '
                       f'φ{f["pilot_mm"]:g}，做到顶圈）')
        if f.get("floor_hole_count"):
            out.append(f'底板通孔/长槽 ×{f["floor_hole_count"]}（穿底板 {f["floor_mm"]:g} mm）')
    if f.get("pocket_count"):
        out.append(f'单面减重口袋 ×{f["pocket_count"]}（深 {f["pocket_depth_mm"]:g} mm，'
                   f'余底厚 {f["floor_mm"]:g} mm）')
    if f.get("shell") == "tray":
        out.append(f'底板 {f["floor_mm"]:g} mm / 侧壁 {f["wall_mm"]:g} mm（等壁厚抽壳）')
    elif f.get("pocket_count"):
        out.append(f'总厚 {f["thickness_mm"]:g} mm（承力带全厚，口袋区余底 '
                   f'{f["floor_mm"]:g} mm）')
    else:
        out.append(f'板厚/壁厚 {f["thickness_mm"]:g} mm')
    return out


if __name__ == "__main__":
    # 自检：平板 + 一个孔，体积与解析式一致；三角化面积守恒
    g = prism(chamfer_rect(100.0, 50.0, 2.0), [circle(0.0, 0.0, 5.0)], 4.0, 0.0, "selftest")
    a_poly = poly_area(chamfer_rect(100.0, 50.0, 2.0)) - poly_area(circle(0.0, 0.0, 5.0))
    tri_area = 0.0
    for a, b, c in triangulate(chamfer_rect(100.0, 50.0, 2.0), [circle(0.0, 0.0, 5.0)]):
        tri_area += abs((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])) / 2.0
    print({"profile_area": round(g["profile_area"], 4), "analytic": round(a_poly, 4),
           "tri_area": round(tri_area, 4), "volume": round(g["volume_mm3"], 3),
           "volume_by_mesh": round(volume(g), 3),
           "bbox": [[round(x, 3) for x in g["lo"]], [round(x, 3) for x in g["hi"]]],
           "faces": len(g["faces"]), "tris": len(g["tris"])})
    ok = (abs(tri_area - a_poly) <= 1e-6 * abs(a_poly)
          and abs(abs(volume(g)) - g["volume_mm3"]) <= 1e-9 * abs(g["volume_mm3"]))
    print("selftest", "PASS" if ok else "FAIL")
    raise SystemExit(0 if ok else 1)
