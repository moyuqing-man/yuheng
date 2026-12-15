"""product-chain 共享库：路径、JSON、几何、STL、SVG 工程图、素材表。

只依赖标准库（Pillow 可选，用于装配动画 GIF）。
所有数值都要能说清来源：图像像素 → 名义毫米，靠 SCALE_MM_PER_PX 换算，并在产物里写明是假设。
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import struct
from datetime import datetime, timezone

# 轮距 360 mm / 图像宽 1851 px；图像测量只给比例，绝对尺寸是声明值
SCALE_MM_PER_PX = 360.0 / 1851.0

MATERIALS = {
    "6061-t6": {"label": "铝合金 6061-T6", "E": 68900, "rho": 2700, "Sy": 276, "cte": 23.6,
               "max_temp_C": 150},
    "7075-t6": {"label": "铝合金 7075-T6", "E": 71700, "rho": 2810, "Sy": 503, "cte": 23.4,
               "max_temp_C": 120},
    "pa12": {"label": "PA12 尼龙", "E": 1700, "rho": 1010, "Sy": 48, "cte": 100.0,
             "max_temp_C": 80},
    "pc": {"label": "PC 聚碳酸酯", "E": 2400, "rho": 1200, "Sy": 60, "cte": 65.0,
           "max_temp_C": 115},
}

# 工程件表：spec 节点 ↔ 上游标注件 ↔ 工艺 ↔ 材料 ↔ 名义尺寸规则
ENGINEERING_PARTS = [
    {"spec_node": "STR-111", "part": "body_frame", "label": "底盘承接板", "source": "M1",
     "process": "cnc_aluminum", "material": "6061-t6", "section": "plate", "thickness_mm": 4.0},
    {"spec_node": "STR-112", "part": "battery_tray", "label": "电池仓框", "source": "M1.2",
     "process": "cnc_aluminum", "material": "6061-t6", "section": "plate", "thickness_mm": 4.0,
     "depth_mm": 60.0},
    {"spec_node": "STR-113", "part": "arm_fl", "label": "左前机臂", "source": "M2.1",
     "process": "cnc_aluminum", "material": "6061-t6", "section": "square", "side_mm": 21.0},
    {"spec_node": "STR-114", "part": "arm_fr", "label": "右前机臂", "source": "M2.2",
     "process": "cnc_aluminum", "material": "6061-t6", "section": "square", "side_mm": 21.0},
    {"spec_node": "STR-115", "part": "arm_rl", "label": "左后机臂", "source": "M2.3",
     "process": "cnc_aluminum", "material": "6061-t6", "section": "square", "side_mm": 21.0},
    {"spec_node": "STR-116", "part": "arm_rr", "label": "右后机臂", "source": "M2.4",
     "process": "cnc_aluminum", "material": "6061-t6", "section": "square", "side_mm": 21.0},
    {"spec_node": "STR-117", "part": "leg_left", "label": "左起落架腿", "source": "M5.1",
     "process": "sls", "material": "pa12", "section": "plate", "thickness_mm": 8.0},
    {"spec_node": "STR-118", "part": "leg_right", "label": "右起落架腿", "source": "M5.2",
     "process": "sls", "material": "pa12", "section": "plate", "thickness_mm": 8.0},
    {"spec_node": "STR-119", "part": "gimbal_bracket", "label": "云台支架", "source": "M4.1",
     "process": "cnc_aluminum", "material": "6061-t6", "section": "plate", "thickness_mm": 8.0},
]


# ---------------------------------------------------------------- 产品档案（多产品）
# PRODUCTCHAIN_PROFILE 指向一份 JSON 时，用档案覆盖零件表 / 比例 / 材料；
# 不设该变量时保持 Atlas-4 默认档案，旧链行为完全不变。
PROFILE = None
_profile_path = os.environ.get("PRODUCTCHAIN_PROFILE", "")
if _profile_path and os.path.exists(_profile_path):
    try:
        with open(_profile_path, "r", encoding="utf-8-sig") as _fh:
            PROFILE = json.load(_fh)
    except Exception:
        PROFILE = None
if PROFILE:
    if PROFILE.get("scale_mm_per_px"):
        SCALE_MM_PER_PX = float(PROFILE["scale_mm_per_px"])
    MATERIALS.update(PROFILE.get("materials") or {})
    if PROFILE.get("engineering_parts"):
        ENGINEERING_PARTS = PROFILE["engineering_parts"]


def utf8_stdout() -> None:
    import sys
    for s in (sys.stdout, sys.stderr):
        try:
            s.reconfigure(encoding="utf-8")
        except Exception:
            pass


def now_iso() -> str:
    return datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")


def ensure_dir(path: str) -> str:
    if path:
        os.makedirs(path, exist_ok=True)
    return path


def load_json(path: str):
    with open(path, "r", encoding="utf-8-sig") as f:
        return json.load(f)


def save_json(path: str, data) -> None:
    ensure_dir(os.path.dirname(os.path.abspath(path)) or ".")
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False, indent=2)
        f.write("\n")


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def tool_probe() -> dict:
    """探测 CAD / 仿真工具是否可用；结论写进产物，不在文档里手写“没有”。"""
    import importlib.util
    import shutil

    modules = ["cadquery", "OCP", "steputils", "build123d", "trimesh", "gmsh", "meshio",
               "pyvista", "ngspice", "manifold3d", "cadquery_ocp"]
    bins = ["FreeCADCmd", "freecadcmd", "FreeCAD", "openscad", "kicad-cli", "blender",
            "gmsh", "ccx", "calculix", "simpleFoam", "elmersolver", "ngspice", "ffmpeg"]
    mod = {m: bool(importlib.util.find_spec(m)) for m in modules}
    exe = {b: shutil.which(b) for b in bins}
    return {
        "checked_at": now_iso(),
        "python_modules": mod,
        "executables": {k: (v or "") for k, v in exe.items()},
        "available_modules": [k for k, v in mod.items() if v],
        "available_executables": [k for k, v in exe.items() if v],
        "conclusion": ("存在可用 CAD 内核" if any(mod.get(m) for m in ("cadquery", "OCP", "build123d"))
                       or any(exe.get(b) for b in ("FreeCADCmd", "freecadcmd", "openscad"))
                       else "无 CAD 内核：改为自建 STEP B-rep 写出器（平面 + 圆柱面）"),
    }


# --------------------------------------------------------------------- 几何


def box_mesh(dx: float, dy: float, dz: float):
    """以原点为中心的长方体；12 三角面，外向法向，水密流形。"""
    x, y, z = dx / 2.0, dy / 2.0, dz / 2.0
    v = [(-x, -y, -z), (x, -y, -z), (x, y, -z), (-x, y, -z),
         (-x, -y, z), (x, -y, z), (x, y, z), (-x, y, z)]
    quads = [(0, 3, 2, 1), (4, 5, 6, 7), (0, 1, 5, 4),
             (1, 2, 6, 5), (2, 3, 7, 6), (3, 0, 4, 7)]
    faces = []
    for a, b, c, d in quads:
        faces.append((a, b, c))
        faces.append((a, c, d))
    return v, faces


def write_stl_binary(path: str, verts, faces) -> None:
    ensure_dir(os.path.dirname(os.path.abspath(path)))
    with open(path, "wb") as f:
        f.write(b"atlas4 nominal part".ljust(80, b" "))
        f.write(struct.pack("<I", len(faces)))
        for a, b, c in faces:
            pa, pb, pc = verts[a], verts[b], verts[c]
            u = [pb[i] - pa[i] for i in range(3)]
            w = [pc[i] - pa[i] for i in range(3)]
            n = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2],
                 u[0] * w[1] - u[1] * w[0]]
            ln = math.sqrt(sum(k * k for k in n)) or 1.0
            n = [k / ln for k in n]
            f.write(struct.pack("<3f", *n))
            for p in (pa, pb, pc):
                f.write(struct.pack("<3f", *p))
            f.write(struct.pack("<H", 0))


def view_svg(part: dict, dims, out_path: str, notes=None) -> None:
    """三视图 + 名义尺寸（mm）。不是 GB 标准图框，明确标注“名义尺寸草图”。

    notes：制造注记（公差等级、表面处理、去毛刺等），逐行画在图下方。
    """
    L, W, T = dims
    s = 2.4  # px per mm
    pad, gap, text_h = 60, 46, 58
    notes = list(notes or [])
    w = int(max(L, W) * s + 2 * pad)
    h = int((T + W + gap) * s + 2 * pad + 3 * text_h + 18 * len(notes))
    rows = []
    rows.append(f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" '
                f'viewBox="0 0 {w} {h}">')
    rows.append('<rect width="100%" height="100%" fill="#0f1115"/>')
    rows.append('<g stroke="#5ad1ff" fill="none" stroke-width="1.6">')

    def rect(x, y, ww, hh):
        rows.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{ww:.1f}" height="{hh:.1f}"/>')

    def dim_h(x1, x2, y, label):
        rows.append(f'<line x1="{x1:.1f}" y1="{y:.1f}" x2="{x2:.1f}" y2="{y:.1f}" '
                    f'stroke="#f5a623" stroke-dasharray="4 3"/>')
        rows.append(f'<text x="{(x1 + x2) / 2:.1f}" y="{y - 6:.1f}" fill="#f5a623" '
                    f'stroke="none" font-size="13" text-anchor="middle">{label}</text>')

    def dim_v(y1, y2, x, label):
        rows.append(f'<line x1="{x:.1f}" y1="{y1:.1f}" x2="{x:.1f}" y2="{y2:.1f}" '
                    f'stroke="#f5a623" stroke-dasharray="4 3"/>')
        rows.append(f'<text x="{x + 6:.1f}" y="{(y1 + y2) / 2:.1f}" fill="#f5a623" '
                    f'stroke="none" font-size="13">{label}</text>')

    y0 = pad + 20
    # 正视：L × W
    rect(pad, y0, L * s, W * s)
    dim_h(pad, pad + L * s, y0 - 14, f"L={L:.1f}")
    dim_v(y0, y0 + W * s, pad + L * s + 18, f"W={W:.1f}")

    y1 = y0 + W * s + gap + 24
    # 侧视：L × T
    rect(pad, y1, L * s, max(T * s, 6))
    dim_v(y1, y1 + max(T * s, 6), pad + L * s + 18, f"T={T:.1f}")

    y2 = y1 + max(T * s, 6) + gap + 24
    # 俯视：W × T
    rect(pad, y2, W * s, max(T * s, 6))
    dim_h(pad, pad + W * s, y2 - 14, f"W={W:.1f}")

    rows.append('</g>')
    rows.append(f'<text x="{pad}" y="{pad - 22}" fill="#e8eaf0" font-size="17" '
                f'font-family="Consolas,monospace">{part["label"]} · {part["part"]} · '
                f'名义尺寸草图（非 STEP / 非 GB 图框）</text>')
    rows.append(f'<text x="{pad}" y="{h - 34}" fill="#8b93a7" font-size="13">'
                f'工艺 {part["process"]} · 材料 {part["material"]} · 来自标注件 {part["source"]} · '
                f'比例 {SCALE_MM_PER_PX:.4f} mm/px</text>')
    for i, note in enumerate(notes):
        y = h - 34 - 18 * (len(notes) - i)
        rows.append(f'<text x="{pad}" y="{y}" fill="#c9ff2e" font-size="12" '
                    f'font-family="Consolas,monospace">注 {i + 1}：{note}</text>')
    rows.append('</svg>')
    ensure_dir(os.path.dirname(os.path.abspath(out_path)))
    with open(out_path, "w", encoding="utf-8") as f:
        f.write("\n".join(rows))


def dimension_from_parts(project: dict, source: str, spec: dict) -> tuple:
    """按标注件的轴向像素尺寸 × 比例得到名义长宽，第三维按工艺名义厚度/边长。"""
    part = next((p for p in project["parts"] if p["id"] == source), None)
    if not part:
        raise SystemExit(f"标注件不存在: {source}")
    ext = (part.get("geometry") or {}).get("axis_extent_px") or [100, 100]
    a = round(float(ext[0]) * SCALE_MM_PER_PX, 1)
    b = round(float(ext[1]) * SCALE_MM_PER_PX, 1)
    if spec["section"] == "square":
        side = float(spec.get("side_mm", 21.0))
        return (max(a, b), side, side)
    depth = float(spec.get("depth_mm") or b)
    return (a, depth, float(spec["thickness_mm"]))


def mass_g(dims, material: str) -> float:
    vol_mm3 = dims[0] * dims[1] * dims[2]
    rho = MATERIALS[material]["rho"]
    return round(vol_mm3 * rho / 1e6, 2)


def quote_probe(config_path: str = "") -> dict:
    """报价查询接口状态：只读本地配置，不发任何网络请求。

    设计成“可填但默认空”：没有报价渠道时如实写 unconfigured，
    绝不假装查过淘宝/1688 的价格。用户填好 MCP / API / 登录信息后再跑。
    """
    candidates = [config_path] if config_path else []
    candidates += [os.environ.get("PRODUCTCHAIN_QUOTE_CONFIG", ""),
                   os.path.join("work", "quote_config.json")]
    found = next((c for c in candidates if c and os.path.exists(c)), "")
    required = ["provider", "transport", "endpoint", "api_key", "login"]
    if not found:
        return {"status": "unconfigured", "config_path": None, "provider": None,
                "transport": None, "fields_required": required,
                "note": "未配置报价渠道：DFM 成本只能用规则表量级值（unquoted=true）。"
                        "复制 work/quote_config.example.json 填好后重跑即可接入。"}
    try:
        cfg = load_json(found)
    except Exception as exc:               # 配置写坏也要给出可读结论
        return {"status": "invalid", "config_path": found, "error": str(exc)[:200],
                "fields_required": required,
                "note": "配置文件不是合法 JSON，按未配置处理。"}
    missing = [k for k in required if not str(cfg.get(k) or "").strip()]
    return {"status": "configured" if not missing else "partial",
            "config_path": found,
            "provider": cfg.get("provider"),
            "transport": cfg.get("transport"),
            "endpoint": cfg.get("endpoint"),
            "api_key_present": bool(str(cfg.get("api_key") or "").strip()),
            "login_present": bool(str(cfg.get("login") or "").strip()),
            "missing": missing,
            "fields_required": required,
            "note": "已读到配置。本链路**仍然不会自动下单或登录**，"
                    "只把参数交给调用方（MCP server / CLI）；真实询价需要用户在场授权。"}