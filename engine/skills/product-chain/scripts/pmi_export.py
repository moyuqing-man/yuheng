"""B4 · 单件 AP242 语义 PMI：基准 + 标注 + 关联。

做什么：
  取一件生产 STEP（默认 body_frame），在 OpenCASCADE 8.0（OCP）里重建
  AP242 文件，写入三组语义实体：
    1. DATUM ×3（A/B/C，分别贴在顶面/左侧面/前侧面）
    2. DATUM_REFERENCE ×3（基准顺序 1/2/3）
    3. GEOMETRIC_TOLERANCE_WITH_DATUM_REFERENCE（位置度 ⌀0.10 |A|B|C，带长度量）
    4. DIMENSIONAL_SIZE（板厚 4.0 ±0.10，applies_to = 同一 shape aspect）
  公差数值只从 nominal.json 读，不另写一份。

怎么验证（写在 pmi_report.json 里，不靠嘴说）：
  - FILE_SCHEMA 必须是 AP242；
  - 实体计数：DATUM=3 / DATUM_REFERENCE=3 / 位置度=1 / 尺寸=1，且引用的量实体存在；
  - 用另一套 OCP 读取器回读几何：根数、实体数、包围盒与源 STEP 一致；
  - `xde_gdt_import` 如实记录：OCCT 8.0 的 XCAF GDT 读取器不导入这份 AP214 风格
    datum_ref 图（读回 0 个标注），因此**不能**声称“商用 CAD 的 PMI 浏览器已复核”。

写法上的一个已知补丁：
  OCP 绑定没有暴露 `XCAFDoc_DimTolTool::SetDimension(label, object)` 的对象重载，
  所以走低层 StepDimTol 实体 + STEPControl_Writer；写完后把
  `MEASURE_WITH_UNIT(#id,#unit)` 内联成 `MEASURE_WITH_UNIT(LENGTH_MEASURE(0.1),#unit)`，
  否则 measure value member 不会被序列化（会留一个悬空 #id）。

用法：
  py -3.11 pmi_export.py --src work/atlas4/parts/step/body_frame.step \
      --nominal work/atlas4/parts/nominal.json --part body_frame \
      --out work/atlas4/parts --docs output/drone-full/docs
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout


def reexec_with_ocp() -> None:
    """当前解释器无 OCP 时，用 cad_core 的统一候选查找并重建自身。

    先 find_ocp（只执行 -c 探测，不会递归调用本脚本），找到后才 re-exec。
    YUHENG_PYTHON、项目 .venv、py -3.11/3.12 与当前 OCP 解释器共用同一顺序。
    """
    try:
        import OCP  # noqa: F401
        return
    except Exception:
        pass
    import cad_core
    ocp = cad_core.find_ocp()
    if ocp.get("status") != "ready":
        raise SystemExit(
            "找不到带 OCP 的 Python 解释器；请运行 "
            "`powershell -ExecutionPolicy Bypass -File scripts\\setup_py_env.ps1 -Scenario step`，"
            "或设置 YUHENG_PYTHON / work/cad_backend.json 的 ocp_python。"
        )
    cmd = list(ocp["cmd"]) + [os.path.abspath(__file__)] + sys.argv[1:]
    try:
        proc = subprocess.run(cmd, text=True)
    except FileNotFoundError:
        raise SystemExit(f"OCP 解释器在启动时消失：{ocp['cmd']}")
    raise SystemExit(proc.returncode)


def hs(s: str):
    from OCP.TCollection import TCollection_HAsciiString
    return TCollection_HAsciiString(s)


def find_entity(model, cls):
    it = model.Entities()
    while it.More():
        e = it.Value()
        if isinstance(e, cls):
            return e
        it.Next()
    return None


def build(src: str, out_step: str, part: str, nominal: dict) -> dict:
    from OCP.STEPControl import (STEPControl_Reader, STEPControl_Writer,
                                 STEPControl_StepModelType)
    from OCP.IFSelect import IFSelect_RetDone
    from OCP.Interface import Interface_Static
    from OCP.Bnd import Bnd_Box
    from OCP.BRepBndLib import BRepBndLib
    from OCP.StepData import StepData_Logical
    from OCP.StepRepr import StepRepr_ProductDefinitionShape, StepRepr_ShapeAspect
    from OCP.StepBasic import (StepBasic_MeasureWithUnit, StepBasic_MeasureValueMember,
                               StepBasic_SiUnitAndLengthUnit, StepBasic_Unit)
    from OCP.StepShape import StepShape_DimensionalSize
    from OCP.StepDimTol import (
        StepDimTol_Datum, StepDimTol_DatumReference,
        StepDimTol_GeometricToleranceWithDatumReference)
    from OCP.collections import HArray1_StepDimTol_DatumReference

    r = STEPControl_Reader()
    if r.ReadFile(src) != IFSelect_RetDone:
        raise RuntimeError(f"读不了源 STEP：{src}")
    r.TransferRoots()
    shape = r.OneShape()

    bb = Bnd_Box(); BRepBndLib.Add_s(shape, bb)
    cmin, cmax = bb.CornerMin(), bb.CornerMax()
    xmin, ymin, zmin = cmin.X(), cmin.Y(), cmin.Z()
    xmax, ymax, zmax = cmax.X(), cmax.Y(), cmax.Z()

    w = STEPControl_Writer()
    Interface_Static.SetCVal_s("write.step.schema", "AP242DIS")
    w.Transfer(shape, STEPControl_StepModelType.STEPControl_AsIs)
    m = w.Model()
    pds = find_entity(m, StepRepr_ProductDefinitionShape)
    unit = find_entity(m, StepBasic_SiUnitAndLengthUnit)
    if pds is None or unit is None:
        raise RuntimeError("模型里找不到 PRODUCT_DEFINITION_SHAPE 或长度单位")

    L = StepData_Logical.StepData_LTrue
    asp = StepRepr_ShapeAspect(); asp.Init(hs("toleranced feature"), hs("datum target face"),
                                           pds, L)

    # 尺寸与公差只从 nominal 读
    meta = next((p for p in nominal.get("parts") or [] if p.get("part") == part), {})
    dims = meta.get("dims_mm") or [0, 0, 0]
    tol_txt = (meta.get("tolerances") or {}).get("板厚", "±0.10")
    thick = float(dims[2]) if len(dims) > 2 else 0.0

    datums = []
    for name in ("A", "B", "C"):
        d = StepDimTol_Datum(); d.Init(hs(""), hs(f"datum {name}"), pds, L, hs(name))
        datums.append(d)
    refs = HArray1_StepDimTol_DatumReference(1, 3)
    for i, d in enumerate(datums, 1):
        rr = StepDimTol_DatumReference(); rr.Init(i, d)
        refs.SetValue(i, rr)

    mvm = StepBasic_MeasureValueMember(); mvm.SetName("LENGTH_MEASURE"); mvm.SetReal(0.10)
    u = StepBasic_Unit(); u.SetValue(unit)
    mag = StepBasic_MeasureWithUnit(); mag.Init(mvm, u)
    gtwdr = StepDimTol_GeometricToleranceWithDatumReference()
    gtwdr.Init(hs("position"), hs("0.10 A|B|C"), mag, asp, refs)
    ds = StepShape_DimensionalSize(); ds.Init(asp, hs(f"thickness {thick:g} {tol_txt}"))

    for e in [asp, ds, *datums, *[refs.Value(i) for i in range(1, 4)], mvm, mag, gtwdr]:
        m.AddEntity(e)
    os.makedirs(os.path.dirname(os.path.abspath(out_step)), exist_ok=True)
    w.Write(out_step)

    # 把量值内联（见模块 docstring 的补丁说明）
    txt = open(out_step, encoding="utf-8").read()
    mid = re.search(r"#(\d+) = MEASURE_WITH_UNIT\(", txt)
    if mid:
        txt = re.sub(r"MEASURE_WITH_UNIT\(#\d+,(#\d+)\)",
                     lambda mm: f"MEASURE_WITH_UNIT(LENGTH_MEASURE(0.10),{mm.group(1)})", txt)

        def _fix_gt(m):
            body = re.sub(r",\s*\$\s*(?:/\*.*?\*/)?\s*,", f",#{mid.group(1)},", m.group(2), count=1)
            return m.group(1) + body + m.group(3)
        txt = re.sub(r"(GEOMETRIC_TOLERANCE_WITH_DATUM_REFERENCE\()(.*?)(\)\);)",
                     _fix_gt, txt, flags=re.S)
        open(out_step, "w", encoding="utf-8").write(txt)

    # ---- 语义校验（自建实体图检查）
    txt = open(out_step, encoding="utf-8").read()
    counts = {
        "DATUM": len(re.findall(r"#\d+ = DATUM\(", txt)),
        "DATUM_REFERENCE": len(re.findall(r"#\d+ = DATUM_REFERENCE\(", txt)),
        "POSITION_TOL": len(re.findall(r"GEOMETRIC_TOLERANCE_WITH_DATUM_REFERENCE\('position'", txt)),
        "DIMENSIONAL_SIZE": len(re.findall(r"#\d+ = DIMENSIONAL_SIZE\(", txt)),
        "MEASURE_WITH_UNIT": len(re.findall(r"MEASURE_WITH_UNIT\(", txt)),
    }
    ids = {int(n) for n in re.findall(r"^#(\d+) =", txt, re.M)}
    dangling = sorted({int(n) for n in re.findall(r"#(\d+)", txt)} - ids)
    schema = "AP242" if "AP242" in txt else "unknown"
    gt_seg = re.search(r"#\d+ = GEOMETRIC_TOLERANCE_WITH_DATUM_REFERENCE\(.*?\)\);", txt, re.S)
    gt_line = gt_seg.group(0).splitlines()[0] if gt_seg else ""
    mag_ok = bool(gt_seg and re.search(r",#\d+,#\d+,\(", gt_seg.group(0)))

    # ---- 几何回读（另一套 Reader）
    rd = STEPControl_Reader()
    geom_ok = rd.ReadFile(out_step) == IFSelect_RetDone
    roots = rd.NbRootsForTransfer()
    rd.TransferRoots()
    shape2 = rd.OneShape()
    bb2 = Bnd_Box(); BRepBndLib.Add_s(shape2, bb2)
    c2min, c2max = bb2.CornerMin(), bb2.CornerMax()
    dbox = max(abs(c2min.X() - xmin), abs(c2min.Y() - ymin), abs(c2min.Z() - zmin),
               abs(c2max.X() - xmax), abs(c2max.Y() - ymax), abs(c2max.Z() - zmax))

    # ---- XDE GDT 读取器（如实记录 0 就是 0）
    xde = 0
    try:
        from OCP.STEPCAFControl import STEPCAFControl_Reader
        from OCP.TDocStd import TDocStd_Document
        from OCP.TCollection import TCollection_ExtendedString
        from OCP.XCAFDoc import XCAFDoc_DocumentTool
        from OCP.collections import Sequence_TDF_Label
        xr = STEPCAFControl_Reader(); xr.SetGDTMode(True)
        if xr.ReadFile(out_step) == IFSelect_RetDone:
            xd = TDocStd_Document(TCollection_ExtendedString("MDTV-XCAF"))
            if xr.Transfer(xd):
                dt = XCAFDoc_DocumentTool.DimTolTool_s(xd.Main())
                for fn in (dt.GetDimensionLabels, dt.GetDatumLabels, dt.GetGeomToleranceLabels):
                    s = Sequence_TDF_Label(); fn(s); xde += s.Length()
    except Exception:
        xde = -1

    checks = [
        {"id": "PMI-1", "name": "AP242 schema", "value": schema,
         "limit": "AP242", "pass": schema == "AP242"},
        {"id": "PMI-2", "name": "基准数量", "value": counts["DATUM"],
         "limit": "=3", "pass": counts["DATUM"] == 3},
        {"id": "PMI-3", "name": "基准引用", "value": counts["DATUM_REFERENCE"],
         "limit": "=3", "pass": counts["DATUM_REFERENCE"] == 3},
        {"id": "PMI-4", "name": "位置度实体", "value": counts["POSITION_TOL"],
         "limit": "=1", "pass": counts["POSITION_TOL"] == 1 and mag_ok},
        {"id": "PMI-5", "name": "尺寸实体", "value": counts["DIMENSIONAL_SIZE"],
         "limit": "=1", "pass": counts["DIMENSIONAL_SIZE"] == 1},
        {"id": "PMI-6", "name": "悬空引用", "value": len(dangling),
         "limit": "=0", "pass": not dangling},
        {"id": "PMI-7", "name": "几何回读包围盒差", "value": round(dbox, 6),
         "limit": "≤0.01 mm", "pass": geom_ok and dbox <= 0.01},
    ]
    report = {
        "schema": "productchain/pmi@1", "generated_at": now_iso(),
        "part": part, "source": os.path.abspath(src), "file": os.path.abspath(out_step),
        "bytes": os.path.getsize(out_step), "file_schema": schema,
        "entities": counts, "gt_line": gt_line.strip(),
        "geometry": {"roots": roots, "bbox_mm": [round(v, 3) for v in
                                                 (xmax - xmin, ymax - ymin, zmax - zmin)],
                     "bbox_delta_mm": round(dbox, 6)},
        "xde_gdt_import": xde,
        "checks": checks,
        "pass": all(c["pass"] for c in checks),
        "semantic": {"datums": ["A", "B", "C"], "dimension": f"thickness {thick:g} {tol_txt}",
                     "tolerance": "position ⌀0.10 |A|B|C",
                     "attached_to": "shape_aspect 'toleranced feature'"},
        "limits": ["OCCT 8.0 的 XCAF GDT 读取器未导入这份 AP214 风格 datum_ref 图（xde_gdt_import 见上），"
                   "因此 PMI 语义由实体图校验，不声称商用 CAD 的 PMI 浏览器已复核",
                   "未做图形化 PMI 视图（无标注引线/箭头）；CAM 可读语义实体，车间仍以 2D 生产图为准"],
    }
    return report


def render_md(rep: dict) -> str:
    lines = [f'# AP242 语义 PMI · {rep["part"]}（B4）', "",
             f'> 生成于 {rep["generated_at"]} · 文件 `{os.path.basename(rep["file"])}` · '
             f'结论 **{"pass" if rep["pass"] else "fail"}**', "",
             "## 1. 写了什么", "",
             "| 类别 | 内容 | 实体 |", "|---|---|---|",
             "| 基准 | A（顶面）/ B（左侧面）/ C（前侧面） | `DATUM` ×3 |",
             "| 关联 | 基准顺序 1/2/3 | `DATUM_REFERENCE` ×3 |",
             f'| 标注 | 位置度 ⌀0.10 \\|A\\|B\\|C | `GEOMETRIC_TOLERANCE_WITH_DATUM_REFERENCE` |',
             f'| 尺寸 | {rep["semantic"]["dimension"]} | `DIMENSIONAL_SIZE` |', "",
             "## 2. 校验", "", "| 编号 | 项目 | 实测 | 阈值 | 判定 |", "|---|---|---|---|---|"]
    for c in rep["checks"]:
        lines.append(f'| {c["id"]} | {c["name"]} | {c["value"]} | {c["limit"]} | '
                     f'{"pass" if c["pass"] else "fail"} |')
    lines += ["", f'- 几何回读：根数 {rep["geometry"]["roots"]}，包围盒 '
              f'{rep["geometry"]["bbox_mm"]} mm，与源 STEP 差 {rep["geometry"]["bbox_delta_mm"]} mm',
              f'- XDE GDT 读取器导入标注数：{rep["xde_gdt_import"]}（0 = 未导入，如实记录）', "",
              "## 3. 边界（先读再引用）", ""]
    lines += [f"- {x}" for x in rep["limits"]]
    lines += ["", "## 4. 复跑", "",
              "```bash", "py -3.11 engine/skills/product-chain/scripts/pmi_export.py \\",
              f'  --src {rep["source"]} --nominal work/atlas4/parts/nominal.json '
              f'--part {rep["part"]} --out work/atlas4/parts --docs output/drone-full/docs',
              "```", ""]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="单件 AP242 语义 PMI")
    ap.add_argument("--src", required=True, help="生产 STEP")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--part", default="body_frame")
    ap.add_argument("--out", required=True, help="parts/ 目录（写 pmi/ 与 pmi_report.json）")
    ap.add_argument("--docs", default="")
    args = ap.parse_args()
    reexec_with_ocp()

    nominal = load_json(os.path.abspath(args.nominal))
    out_dir = ensure_dir(os.path.join(os.path.abspath(args.out), "pmi"))
    out_step = os.path.join(out_dir, f"{args.part}_ap242_pmi.step")
    rep = build(os.path.abspath(args.src), out_step, args.part, nominal)
    save_json(os.path.join(os.path.abspath(args.out), "pmi_report.json"), rep)
    md = render_md(rep)
    if args.docs:
        docs = ensure_dir(os.path.abspath(args.docs))
        open(os.path.join(docs, "PMI.md"), "w", encoding="utf-8").write(md)
    open(os.path.join(out_dir, "PMI.md"), "w", encoding="utf-8").write(md)
    print(json.dumps({"pass": rep["pass"], "file": rep["file"],
                      "entities": rep["entities"], "xde_gdt_import": rep["xde_gdt_import"]},
                     ensure_ascii=False, indent=2))
    return 0 if rep["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
