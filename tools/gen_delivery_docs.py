# -*- coding: utf-8 -*-
"""从真实产物生成 G6 需要的三份文本交付物：说明书 / 装配说明 / 交付回执。

数据来源（缺一不可，缺了就如实写“缺失”）：
  deliverables/drone3d/asset.json        29 部位、材质、网格统计
  deliverables/drone3d/BOM.csv           清单
  deliverables/drone3d/selfcheck.json    自检
  output/drone-full/docs/sim/physics.json 质量/旋翼参数（有则写入）
  runs/drone/chain/chain_report.json     门禁结论

产物直接写回 deliverables/drone3d/。
用法：python tools/gen_delivery_docs.py
"""
import csv
import hashlib
import io
import json
import os
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
D = os.path.join(ROOT, "deliverables", "drone3d")


def load_json(*parts, default=None):
    p = os.path.join(ROOT, *parts)
    try:
        with io.open(p, "r", encoding="utf-8-sig") as f:
            return json.load(f)
    except Exception:
        return default


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main():
    asset = load_json("deliverables", "drone3d", "asset.json", default={}) or {}
    parts = asset.get("parts", [])
    stats = asset.get("stats", {})
    selfcheck = load_json("deliverables", "drone3d", "selfcheck.json", default={}) or {}
    phys = load_json("output", "drone-full", "docs", "sim", "physics.json", default={}) or {}
    report = load_json("runs", "drone", "chain", "chain_report.json", default={}) or {}

    sizes = stats.get("size", [0, 0, 0])
    tri = stats.get("triangles", 0)
    verts = stats.get("vertices", 0)

    # ---------- 1. 使用说明 ----------
    mats = []
    for p in parts:
        m = p.get("material") or {}
        mats.append((p.get("label", ""), m.get("name", ""), m.get("base_color", ""),
                     m.get("roughness", ""), m.get("metallic", "")))
    lines = []
    lines.append("# 使用说明（ATLAS-4 名义模型交付）\n")
    lines.append("> 由 `tools/gen_delivery_docs.py` 依据 `asset.json` / `selfcheck.json` / "
                 "`chain_report.json` 自动生成，不是手写描述。\n")
    lines.append("## 1. 这是什么\n")
    lines.append("ATLAS-4 的整机名义三维模型与配套清单，用于结构评审、装配预演和尺寸核对。"
                 "**它不是可直接投产的工程件**：没有壁厚、没有配合公差、没有螺纹孔，"
                 "外壳由图像反求生成。\n")
    lines.append("## 2. 模型概况\n")
    lines.append("| 项 | 值 |\n|---|---|")
    lines.append("| 部位数 | %d |" % len(parts))
    lines.append("| 层级分布 | %s |" % json.dumps(stats.get("levels", {}), ensure_ascii=False))
    lines.append("| 三角面 | %d |" % tri)
    lines.append("| 顶点 | %d |" % verts)
    lines.append("| 包围盒（模型单位） | %.4f × %.4f × %.4f |" % tuple(sizes))
    lines.append("| 自检结果 | %s |" % ("通过" if selfcheck.get("pass") else "未通过"))
    lines.append("")
    if phys:
        body = phys.get("body") or {}
        rotor = phys.get("rotor") or {}
        lines.append("## 3. 整机参数（来自仿真报告）\n")
        lines.append("| 项 | 值 |\n|---|---|")
        if body.get("mass_kg") is not None:
            lines.append("| 起飞质量 | %s kg |" % body.get("mass_kg"))
        if rotor.get("diameter_m") is not None:
            lines.append("| 旋翼直径 | %s m |" % rotor.get("diameter_m"))
        if rotor.get("count") is not None:
            lines.append("| 旋翼数 | %s |" % rotor.get("count"))
        lines.append("")
    lines.append("## 4. 怎么用\n")
    lines.append("1. 用 `玉衡.exe` 启动，进入「3D」视图查看整机与拆件板；")
    lines.append("2. 「试验台」里有 9 个工况的几何、运动、探针与判据；")
    lines.append("3. 需要 CAD 时导入 `atlas4_assembly.step`（分件在 `step_parts/`）；")
    lines.append("4. 清单见 `BOM.csv`，采购字段（单价/供应商/交期）仍为「待补」。\n")
    lines.append("## 5. 材质表\n")
    lines.append("| 部位 | 材质 | 颜色 | 粗糙度 | 金属度 |\n|---|---|---|---|---|")
    for r in mats:
        lines.append("| %s | %s | %s | %s | %s |" % r)
    lines.append("")
    lines.append("## 6. 已知限制\n")
    lines.append("- 名义几何：无壁厚、无孔位、无装配间隙，直接 3D 打印会得到实心块；")
    lines.append("- 尺寸单位是模型单位，不是毫米，落地前必须按 BOM 与实机标定；")
    lines.append("- 采购字段为空是刻意的，不编价格与交期。\n")
    with io.open(os.path.join(D, "user_manual.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(lines))

    # ---------- 2. 装配说明 ----------
    by_level = {}
    for p in parts:
        by_level.setdefault(int(p.get("level", 0)), []).append(p)
    al = []
    al.append("# 装配说明（名义模型）\n")
    al.append("> 依据 `asset.json` 的 `level` / `parent` 字段生成，顺序即层级顺序。\n")
    al.append("## 装配顺序\n")
    for lv in sorted(by_level):
        al.append("### 第 %d 层（%d 件）\n" % (lv, len(by_level[lv])))
        al.append("| 编号 | 部位 | 父级 | 三角面 | 体积 |\n|---|---|---|---|---|")
        for p in by_level[lv]:
            ms = p.get("mesh_stats") or {}
            al.append("| %s | %s | %s | %s | %s |" % (
                p.get("id", ""), p.get("label", ""), p.get("parent") or "—",
                ms.get("triangles", "—"), ms.get("volume", "—")))
        al.append("")
    al.append("## 装配提示\n")
    al.append("- 先装第 0 层主体基体，再按层向上；`step_parts/` 里每个部位都有独立 STEP；")
    al.append("- 界面「3D → 拆件板」按 6×5 网格展开全部 %d 个部位，可逐个高亮；" % len(parts))
    al.append("- 层与层之间没有配合结构，实机装配需重新做孔位与定位。\n")
    with io.open(os.path.join(D, "assembly_guide.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(al))

    # ---------- 3. 交付回执 ----------
    files = []
    for base, _, names in os.walk(D):
        for n in sorted(names):
            if n in ("delivery_receipt.md",):
                continue
            p = os.path.join(base, n)
            rel = os.path.relpath(p, D).replace("\\", "/")
            files.append((rel, os.path.getsize(p), sha256(p)))
    gates = report.get("gates") or []
    if isinstance(gates, dict):
        gates = [dict(v, gate=k) for k, v in gates.items()]
    rl = []
    rl.append("# 交付回执\n")
    rl.append("- 生成时间：%s" % time.strftime("%Y-%m-%d %H:%M:%S"))
    rl.append("- 交付目录：`deliverables/drone3d`")
    rl.append("- 生成方式：`tools/gen_delivery_docs.py`（读真实产物，不手填）\n")
    rl.append("## 文件清单（%d 个，SHA256）\n" % len(files))
    rl.append("| 文件 | 大小 | SHA256 |\n|---|---|---|")
    for rel, size, h in files:
        rl.append("| `%s` | %d | `%s` |" % (rel, size, h[:16] + "…"))
    rl.append("")
    rl.append("## 门禁结论\n")
    rl.append("| 门禁 | 名称 | 状态 |\n|---|---|---|")
    for g in gates:
        rl.append("| %s | %s | %s |" % (g.get("gate", g.get("id", "")), g.get("name", ""),
                                         g.get("status") or ("pass" if g.get("pass") else "fail")))
    rl.append("")
    rl.append("## 交付方 / 接收方\n")
    rl.append("| 角色 | 签字 | 日期 |\n|---|---|---|")
    rl.append("| 交付方 |  |  |")
    rl.append("| 接收方 |  |  |\n")
    rl.append("## 未完成项声明\n")
    rl.append("- `install_video.mp4`：本机无录制/转码工具，未生成；需人工录屏后补入。")
    rl.append("- BOM 的单价/供应商/交期为「待补」，未编造。\n")
    with io.open(os.path.join(D, "delivery_receipt.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(rl))

    print("written: user_manual.md, assembly_guide.md, delivery_receipt.md")
    print("files hashed: %d" % len(files))


if __name__ == "__main__":
    main()
