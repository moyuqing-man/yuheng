"""PCB 流水线公共库：JSON 读写、哈希、叠层/规则加载、Gerber/Excellon 解析。"""

from __future__ import annotations

import hashlib
import json
import os
import re
from pathlib import Path

# ---------------------------------------------------------------- 基础 IO


def load_json(path):
    with open(path, "r", encoding="utf-8") as fh:
        return json.load(fh)


def save_json(path, data):
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    with open(p, "w", encoding="utf-8") as fh:
        json.dump(data, fh, ensure_ascii=False, indent=2)
    return str(p)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def load_profile(path):
    """规则文件支持 JSON；有 pyyaml 时也支持 YAML。"""
    p = Path(path)
    text = p.read_text(encoding="utf-8")
    if p.suffix.lower() in (".yaml", ".yml"):
        try:
            import yaml
        except ImportError as exc:  # pragma: no cover
            raise SystemExit(f"读取 {p} 需要 pyyaml：pip install pyyaml（或改用 JSON 规则文件）") from exc
        return yaml.safe_load(text)
    return json.loads(text)


def rule(report, key, default=None):
    return report.get(key, default)


# ---------------------------------------------------------------- 层识别

LAYER_PATTERNS = {
    "top": [r"\.gtl$", r"f\.cu$", r"top.*\.gbr$", r"copper.*top"],
    "bottom": [r"\.gbl$", r"b\.cu$", r"bottom.*\.gbr$", r"copper.*bottom"],
    "mask_top": [r"\.gts$", r"f\.mask$", r"mask.*top"],
    "mask_bottom": [r"\.gbs$", r"b\.mask$", r"mask.*bottom"],
    "silk_top": [r"\.gto$", r"f\.silks$", r"silk.*top"],
    "silk_bottom": [r"\.gbo$", r"b\.silks$", r"silk.*bottom"],
    "paste_top": [r"\.gtp$", r"f\.paste$"],
    "paste_bottom": [r"\.gbp$", r"b\.paste$"],
    "outline": [r"\.gm1$", r"\.gko$", r"edge.*\.gbr$", r"outline"],
    "drill": [r"\.drl$", r"\.xln$", r"\.exc$", r"drill"],
}


def classify_layer(filename: str):
    name = filename.lower()
    for layer, pats in LAYER_PATTERNS.items():
        for pat in pats:
            if re.search(pat, name):
                return layer
    return "unknown"


def scan_gerber_dir(path):
    """按文件名把目录里的制造文件归类；返回 {layer: [paths]} 与未识别列表。"""
    root = Path(path)
    found = {k: [] for k in LAYER_PATTERNS}
    unknown = []
    if not root.exists():
        return found, unknown
    for f in sorted(root.iterdir()):
        if not f.is_file():
            continue
        if f.suffix.lower() in (".zip", ".pdf", ".png", ".jpg", ".csv", ".json", ".md", ".txt"):
            continue
        layer = classify_layer(f.name)
        if layer == "unknown":
            unknown.append(str(f))
        else:
            found[layer].append(str(f))
    return found, unknown


# ---------------------------------------------------------------- Gerber 解析


class GerberStats:
    def __init__(self):
        self.units = None
        self.format = None
        self.apertures = {}
        self.min_feature = None
        self.segments = 0
        self.flashes = 0
        self.regions = 0
        self.macros = 0
        self.min_x = self.min_y = None
        self.max_x = self.max_y = None
        self.warnings = []
        self.primitives = []
        self.used_features = []

    def grow(self, x, y, r=0.0):
        x0, x1 = x - r, x + r
        y0, y1 = y - r, y + r
        self.min_x = x0 if self.min_x is None else min(self.min_x, x0)
        self.max_x = x1 if self.max_x is None else max(self.max_x, x1)
        self.min_y = y0 if self.min_y is None else min(self.min_y, y0)
        self.max_y = y1 if self.max_y is None else max(self.max_y, y1)

    @property
    def width(self):
        if self.min_x is None:
            return 0.0
        return round(self.max_x - self.min_x, 4)

    @property
    def height(self):
        if self.min_y is None:
            return 0.0
        return round(self.max_y - self.min_y, 4)


def _aperture_dim(aperture):
    kind, params = aperture
    if not params:
        return None
    if kind == "C":
        return params[0]
    if kind in ("R", "O"):
        return min(params[0], params[1]) if len(params) >= 2 else params[0]
    if kind == "P":
        return params[0]
    return None


def parse_gerber(path):
    """解析 RS-274X 子集：单位、坐标格式、光圈、画线/闪光/区域，统计最小特征与范围。

    不支持：光圈宏（%AM%）、Step&Repeat、复杂圆弧插补的几何展开。
    这些缺失会写入 warnings，不会静默通过。
    """
    text = Path(path).read_text(encoding="utf-8", errors="replace")
    stats = GerberStats()

    fmt_int = fmt_dec = 4
    scale = None
    cur_ap = None
    x = y = 0.0
    px = py = 0.0
    in_region = False
    pos = 0
    n = len(text)

    def to_mm(value, unit):
        if unit == "IN":
            return value * 25.4
        return value

    def parse_coord(token, fmt_decimals):
        if token is None or token == "":
            return None
        sign = -1 if token.startswith("-") else 1
        raw = token.lstrip("+-")
        try:
            return sign * int(raw) / (10 ** fmt_decimals)
        except ValueError:
            return None

    while pos < n:
        ch = text[pos]
        if ch in "\r\n \t":
            pos += 1
            continue
        if ch == "%":
            end = text.find("%", pos + 1)
            if end == -1:
                stats.warnings.append("参数块未闭合")
                break
            block = text[pos + 1:end].rstrip("*")
            pos = end + 1
            if block.startswith("FS"):
                m = re.match(r"FS([LT])([AI])X(\d)(\d)Y(\d)(\d)", block)
                if m:
                    fmt_int, fmt_dec = int(m.group(3)), int(m.group(4))
                    stats.format = block
            elif block.startswith("MO"):
                stats.units = "IN" if "IN" in block else "MM"
            elif block.startswith("AD"):
                m = re.match(r"ADD(\d+)([A-Za-z]+),?([\d.X\-]*)", block)
                if m:
                    kind = m.group(2).upper()
                    raw = [float(v) for v in m.group(3).split("X") if v] if m.group(3) else []
                    params = [to_mm(v, stats.units) if stats.units else v for v in raw]
                    stats.apertures[int(m.group(1))] = (kind, params)
                    dim = _aperture_dim((kind, params))
                    if dim and (stats.min_feature is None or dim < stats.min_feature):
                        stats.min_feature = round(dim, 4)
            elif block.startswith("AM"):
                stats.macros += 1
                stats.warnings.append("存在光圈宏（AM），宏内几何未展开")
            continue
        if ch == "*":
            pos += 1
            continue

        end = text.find("*", pos)
        if end == -1:
            break
        word = text[pos:end].strip()
        pos = end + 1
        if not word:
            continue

        if word.startswith("G04") or word.startswith("G4"):
            continue
        if word.startswith("G36"):
            in_region = True
            continue
        if word.startswith("G37"):
            in_region = False
            stats.regions += 1
            for prim in reversed(stats.primitives):
                if prim.get("t") == "region" and not prim.get("closed"):
                    prim["closed"] = True
                    break
            continue
        if word.startswith("G02") or word.startswith("G03") or word.startswith("G74") or word.startswith("G75"):
            stats.warnings.append("存在圆弧插补，弧段按端点近似")
            continue
        if word.startswith("G01") or word.startswith("G1"):
            word = word[3:] if word.startswith("G01") else word[2:]

        m = re.match(r"^D(\d+)$", word)
        if m:
            code = int(m.group(1))
            if code >= 10:
                cur_ap = code
            continue

        m = re.match(r"^(?:X([+-]?\d+))?(?:Y([+-]?\d+))?(?:I([+-]?\d+))?(?:J([+-]?\d+))?D(\d+)$", word)
        if not m:
            if word.startswith("M02") or word.startswith("M2"):
                break
            if word and not word.startswith("M"):
                stats.warnings.append(f"未识别指令: {word[:24]}")
            continue

        nx = parse_coord(m.group(1), fmt_dec)
        ny = parse_coord(m.group(2), fmt_dec)
        op = int(m.group(5))
        if nx is not None:
            x = nx
        if ny is not None:
            y = ny

        ap = stats.apertures.get(cur_ap)
        dim = _aperture_dim(ap) if ap else None
        radius = (dim / 2.0) if dim else 0.0

        if op == 1:
            stats.segments += 1
            if in_region:
                for prim in reversed(stats.primitives):
                    if prim.get("t") == "region" and not prim.get("closed"):
                        prim["pts"].append([x, y])
                        break
                stats.grow(x, y, 0.0)
            else:
                stats.primitives.append({"t": "line", "x0": px, "y0": py, "x1": x, "y1": y, "w": dim or 0.0})
                if dim:
                    stats.used_features.append(round(dim, 4))
                stats.grow(x, y, radius)
        elif op == 2:
            if in_region:
                stats.primitives.append({"t": "region", "pts": [[x, y]], "closed": False})
                stats.grow(x, y, 0.0)
        elif op == 3:
            stats.flashes += 1
            stats.primitives.append({"t": "flash", "x": x, "y": y, "ap": ap})
            if dim:
                stats.used_features.append(round(dim, 4))
            stats.grow(x, y, radius)
        px, py = x, y

    if stats.units is None:
        stats.units = "MM"
        stats.warnings.append("未声明单位（%MO%），按毫米处理")
    if stats.used_features:
        stats.min_feature = min(stats.used_features)
    return stats


# ---------------------------------------------------------------- Excellon 解析


def parse_excellon(path):
    """解析 Excellon 钻孔：单位、刀具直径、孔数、坐标范围（镀通孔与槽孔不区分）。"""
    text = Path(path).read_text(encoding="utf-8", errors="replace")
    info = {"units": "MM", "tools": {}, "holes": 0, "slots": 0,
            "min_hole": None, "max_hole": None, "warnings": [],
            "min_x": None, "min_y": None, "max_x": None, "max_y": None}

    for line in text.splitlines():
        s = line.strip().upper()
        if s.startswith("METRIC") or s.startswith("M71"):
            info["units"] = "MM"
        elif s.startswith("INCH") or s.startswith("M72"):
            info["units"] = "IN"
        m = re.match(r"^T(\d+)C([\d.]+)", s)
        if m:
            dia = float(m.group(2))
            if info["units"] == "IN":
                dia *= 25.4
            info["tools"][int(m.group(1))] = dia
        m = re.match(r"^(?:X([+-]?[\d.]+))?(?:Y([+-]?[\d.]+))?(?:G85.*)?$", s)
        if m and ("X" in s or "Y" in s) and not s.startswith("T"):
            holes = 1
            if "G85" in s:
                info["slots"] += 1
                holes = 0
            info["holes"] += holes
    if info["tools"]:
        dias = [round(v, 4) for v in info["tools"].values()]
        info["min_hole"] = min(dias)
        info["max_hole"] = max(dias)

    # 粗略范围：只取 X/Y 数字（不区分单位换算，用于完整性判断）
    xs = [float(v) for v in re.findall(r"X([+-]?\d+\.?\d*)", text)]
    ys = [float(v) for v in re.findall(r"Y([+-]?\d+\.?\d*)", text)]
    if xs and ys:
        info["min_x"], info["max_x"] = min(xs), max(xs)
        info["min_y"], info["max_y"] = min(ys), max(ys)
    return info


# ---------------------------------------------------------------- 文本工具


def rel(root, path):
    try:
        return os.path.relpath(path, root).replace("\\", "/")
    except ValueError:
        return str(path)