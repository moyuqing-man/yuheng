"""F2 · 首件检验（FAI）模板：关键尺寸 + 实测值 + 判定。

为什么要有它：件做出来了，没有“合格判定”的证据链，等于没做。
本脚本不伪造实测值：`measured` 一律留空、`verdict=pending`，
执行人按表填写后再由 `--check` 判是否可放行。

覆盖面：
  1. 9 个工程件：外形尺寸 / 孔数与孔位 / 质量
  2. 8 个可打印外壳：外形尺寸 / 壁厚 / 质量
  3. 飞控板：外形 / 板厚 / 短路 / 电源轨 / 纹波 / IMU 零偏
  4. 整机：重量 / 四脚共面 / 桨向 / 螺钉扭矩

用法（chain.py 会自动调；也可单独跑）：
  python fai_build.py --nominal work/atlas4/parts/nominal.json \
    --print work/atlas4/print/print_report.json --pcb work/atlas4/pcb/pcb_build.json \
    --test work/atlas4/test --docs output/drone-full/docs
  python fai_build.py ... --check work/atlas4/test/fai_filled.csv   # 填完后判定
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pc_core
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

_PROFILE = pc_core.PROFILE or {}
_IS_ROTOR = (not _PROFILE) or (_PROFILE.get("sku") in ("atlas4", ""))

HEADER = ["item_id", "category", "part", "characteristic", "nominal", "tolerance",
          "unit", "method", "sample", "measured", "verdict", "evidence"]

CATEGORY_NOTE = {
    "工程件": "CNC/SLS 件按图纸名义值 + ISO 2768-m 检验；关键孔位按 ±0.05。",
    "打印件": "FDM 件按打印报告的外形与壁厚；质量按打印密度估算，允许 ±5%。",
    "主控板": "打样 5 片；首片全检，其余抽检电源轨与纹波。",
    "整机": "装配后整机检查；未称重、未校准不得进入后续测试。",
}


def f(v, nd=1) -> str:
    try:
        return f"{float(v):.{nd}f}"
    except Exception:
        return str(v)


def row(i, cat, part, char, nominal, tol, unit, method, evidence="") -> dict:
    return {"item_id": f"FAI-{i:03d}", "category": cat, "part": part,
            "characteristic": char, "nominal": nominal, "tolerance": tol,
            "unit": unit, "method": method, "sample": "首件",
            "measured": "", "verdict": "pending", "evidence": evidence}


def build(nom: dict, pr: dict, pcb: dict, netcheck: dict | None) -> list:
    rows: list = []
    i = 1
    for p in nom.get("parts") or []:
        dims = p.get("dims_mm") or []
        tol = (p.get("tolerances") or {}).get("关键孔距") or "ISO 2768-m"
        rows.append(row(i, "工程件", p["part"], "外形 L×W×T",
                        "×".join(f(x, 1) for x in dims), tol, "mm", "数显卡尺 / 三坐标",
                        f'parts/{p["part"]}/gate-report.json')); i += 1
        if p.get("hole_count"):
            rows.append(row(i, "工程件", p["part"], "孔数与孔位",
                            f'{p["hole_count"]} 孔（{p.get("hole_basis", "assumed")}）',
                            "±0.05（孔位）", "个/mm", "卡尺 + 销规 / 三坐标",
                            "work/atlas4/parts/nominal.json")); i += 1
        if p.get("mass_g"):
            rows.append(row(i, "工程件", p["part"], "质量",
                            f(p["mass_g"], 1), "±5%", "g", "电子秤（0.1 g）",
                            "work/atlas4/parts/nominal.json")); i += 1

    for p in pr.get("parts") or []:
        dims = p.get("dims_mm") or []
        rows.append(row(i, "打印件", p["part"], "外形 L×W×H",
                        "×".join(f(x, 1) for x in dims), "±0.3（FDM）", "mm",
                        "数显卡尺", f'print/gates/{p["part"]}/gate-report.json')); i += 1
        rows.append(row(i, "打印件", p["part"], "壁厚（1% 分位）",
                        f(p.get("wall_p01_mm"), 2), "≥1.2（设计 1.8）", "mm",
                        "超声测厚 / 切片剖切", f'print/gates/{p["part"]}/gate-report.json')); i += 1
        rows.append(row(i, "打印件", p["part"], "质量",
                        f(p.get("mass_g"), 1), "±5%", "g", "电子秤（0.1 g）",
                        "work/atlas4/print/print_report.json")); i += 1

    board = (pcb.get("board") or {})
    bm = board.get("board_mm") or [60.0, 45.0]
    rows.append(row(i, "主控板", "pcb", "外形 L×W", "×".join(f(x, 1) for x in bm),
                    "±0.2", "mm", "卡尺", "pcb/pcb_build.json")); i += 1
    rows.append(row(i, "主控板", "pcb", "板厚", "1.6", "±0.16（10%）", "mm",
                    "千分尺", "pcb/pcb_build.json")); i += 1
    rows.append(row(i, "主控板", "pcb", "VCC–GND 电阻", ">10", "不短路", "kΩ",
                    "万用表（断电）", "docs/NETCHECK.md")); i += 1
    rows.append(row(i, "主控板", "pcb", "5V / 3.3V 电源轨", "5.0 / 3.3", "±5%", "V",
                    "万用表（限流 0.5 A）", "docs/TUTORIAL.md")); i += 1
    rows.append(row(i, "主控板", "pcb", "3.3V 纹波", "50", "≤50", "mVpp",
                    "示波器 20 MHz 带宽限制", "docs/TUTORIAL.md")); i += 1
    if _IS_ROTOR:
        rows.append(row(i, "主控板", "pcb", "IMU 零偏（静止 60 s）", "2.0", "≤2", "°/s",
                        "地面站日志", "docs/TUTORIAL.md")); i += 1
    if netcheck:
        c = netcheck.get("counts") or {}
        rows.append(row(i, "主控板", "pcb", "孤立焊盘 / 跨网短接",
                        f'{c.get("isolated_pads", 0)} / {len(netcheck.get("shorts") or [])}',
                        "=0", "个", "Gerber 连通性 + 网表比对", "docs/sim/netcheck_report.json")); i += 1

    _fai_assembly = _PROFILE.get("fai_assembly")
    if isinstance(_fai_assembly, list) and _fai_assembly:
        for it in _fai_assembly:
            rows.append(row(i, "整机", it.get("part", "assembly"), it.get("characteristic", ""),
                            it.get("nominal", ""), it.get("tolerance", ""), it.get("unit", "—"),
                            it.get("method", "按装配说明检验"), it.get("evidence", ""))); i += 1
    elif _IS_ROTOR:
        rows.append(row(i, "整机", "assembly", "整机重量", "1350", "≤1350", "g",
                        "电子秤", "docs/BOM.csv")); i += 1
        rows.append(row(i, "整机", "assembly", "四脚共面", "0.5", "≤0.5", "mm",
                        "平台 + 塞尺", "docs/ASSEMBLY.md")); i += 1
        rows.append(row(i, "整机", "assembly", "桨向（对角同向）", "CW/CCW 正确", "全对", "—",
                        "无桨测试 + 目视", "docs/TUTORIAL.md")); i += 1
        rows.append(row(i, "整机", "assembly", "紧固螺钉扭矩", "1.2", "0.9–1.4", "N·m",
                        "扭矩起子", "docs/ASSEMBLY.md")); i += 1
    else:
        rows.append(row(i, "整机", "assembly", "紧固螺钉扭矩", "0.9", "0.9±0.1", "N·m",
                        "扭矩扳手", "docs/ASSEMBLY.md")); i += 1
        rows.append(row(i, "整机", "assembly", "装配基准面贴合", "0.15", "≤0.15", "mm",
                        "平台 + 塞尺", "docs/ASSEMBLY.md")); i += 1
    return rows


def summarize(rows: list) -> dict:
    cats: dict = {}
    for r in rows:
        c = cats.setdefault(r["category"], {"total": 0, "pending": 0, "pass": 0, "fail": 0})
        c["total"] += 1
        c[r["verdict"]] = c.get(r["verdict"], 0) + 1
    return {"total": len(rows),
            "pending": sum(1 for r in rows if r["verdict"] == "pending"),
            "pass": sum(1 for r in rows if r["verdict"] == "pass"),
            "fail": sum(1 for r in rows if r["verdict"] == "fail"),
            "by_category": cats,
            "status": "template" if all(r["verdict"] == "pending" for r in rows) else "recorded",
            "releasable": bool(rows) and all(r["verdict"] == "pass" for r in rows)}


def write_csv(path: str, rows: list) -> None:
    ensure_dir(os.path.dirname(os.path.abspath(path)))
    with open(path, "w", encoding="utf-8-sig", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=HEADER)
        w.writeheader()
        w.writerows(rows)


def render_md(rows: list, summary: dict) -> str:
    lines = ["# 首件检验（FAI）模板与判定规则（F2）", "",
             f"> 生成于 {now_iso()} · 条目 {summary['total']} · 状态 **{summary['status']}**", "",
             "这份表**没有实测值**：`measured` 留空、`verdict=pending`。"
             "首件做出来后逐行填写，全行 `pass` 才允许放行（`releasable=true`）。", "",
             "## 1. 怎么用", "",
             "1. 复制 `test/fai_template.csv` 为 `test/fai_filled.csv`（不要改模板）。",
             "2. 按 `method` 列测量，`measured` 填数值；`verdict` 填 `pass` / `fail` / `rework`。",
             "3. 任一行 `fail` 或 `rework`，整批不得放行；返工后重测该行并记录。",
             "4. 表内 `evidence` 指向判据来源；判据变了要同步改模板，不许只改记录。", "",
             "## 2. 条目", ""]
    cat_order = ["工程件", "打印件", "主控板", "整机"]
    for cat in cat_order:
        items = [r for r in rows if r["category"] == cat]
        if not items:
            continue
        lines += [f"### {cat}（{len(items)} 项）", "", f'> {CATEGORY_NOTE.get(cat, "")}', "",
                  "| 编号 | 件号 | 检验项 | 名义值 | 公差 | 单位 | 方法 |",
                  "|---|---|---|---|---|---|---|"]
        for r in items:
            lines.append(f'| {r["item_id"]} | {r["part"]} | {r["characteristic"]} | '
                         f'{r["nominal"]} | {r["tolerance"]} | {r["unit"]} | {r["method"]} |')
        lines.append("")
    lines += ["## 3. 放行规则", "",
              "- **尺寸**：全部落在公差带内；超差但可返工的记 `rework`，返工后重测。",
              "- **电气**：短路、电源轨超差、纹波超限任一项 `fail`，整板不入装配。",
              "- **打印件**：壁厚 <1.2 mm 或翘曲导致装配干涉判 `fail`，调切片参数后重打。",
              "- **整机**：重量 >1.35 kg 或四脚不共面 >0.5 mm 不得进入系留测试。", "",
              "## 4. 签字", "",
              "| 角色 | 姓名 | 日期 | 结论 |", "|---|---|---|---|",
              "| 检验员 |  |  |  |", "| 复核 |  |  |  |", "| 放行 |  |  |  |", ""]
    return "\n".join(lines) + "\n"


def check_filled(template_rows: list, filled_path: str) -> dict:
    """用填好的 CSV 判定；缺行/缺值/结论非法都算 fail。"""
    filled = {}
    with open(filled_path, "r", encoding="utf-8-sig", newline="") as fh:
        for r in csv.DictReader(fh):
            filled[r["item_id"]] = r
    errors = []
    for t in template_rows:
        r = filled.get(t["item_id"])
        if not r:
            errors.append(f'{t["item_id"]} 缺记录')
            continue
        if not (r.get("measured") or "").strip():
            errors.append(f'{t["item_id"]} measured 为空')
        if (r.get("verdict") or "").strip() not in ("pass", "fail", "rework"):
            errors.append(f'{t["item_id"]} verdict 非法：{r.get("verdict")}')
    extra = sorted(set(filled) - {t["item_id"] for t in template_rows})
    bad = [t["item_id"] for t in template_rows
           if filled.get(t["item_id"], {}).get("verdict") != "pass"]
    return {"pass": not errors and not bad, "errors": errors,
            "not_pass": bad, "extra_rows": extra,
            "filled": len(filled), "total": len(template_rows)}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="生成 FAI 模板并判定填写结果")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--print", dest="print_report", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--netcheck", default="", help="netcheck_report.json（可选）")
    ap.add_argument("--test", required=True, help="test/ 输出目录")
    ap.add_argument("--docs", default="", help="交付包 docs/ 目录")
    ap.add_argument("--check", default="", help="填好的 CSV；给了就只判定")
    args = ap.parse_args()

    test_dir = ensure_dir(os.path.abspath(args.test))
    nom = load_json(os.path.abspath(args.nominal))
    pr = load_json(os.path.abspath(args.print_report))
    pcb = load_json(os.path.abspath(args.pcb))
    net = load_json(os.path.abspath(args.netcheck)) if args.netcheck and os.path.exists(
        os.path.abspath(args.netcheck)) else None
    rows = build(nom, pr, pcb, net)

    template_csv = os.path.join(test_dir, "fai_template.csv")
    write_csv(template_csv, rows)
    summary = summarize(rows)
    payload = {"schema": "productchain/fai@1", "generated_at": now_iso(),
               "template": template_csv, "items": rows, "summary": summary,
               "rules": {"release": "全部 pass 才放行",
                         "pending": "模板态：实测值未填，不得声称已检验",
                         "source": "nominal.json / print_report.json / pcb_build.json / netcheck"}}
    save_json(os.path.join(test_dir, "fai.json"), payload)
    if args.docs:
        docs = ensure_dir(os.path.abspath(args.docs))
        with open(os.path.join(docs, "FAI.md"), "w", encoding="utf-8") as fh:
            fh.write(render_md(rows, summary))

    result = {"pass": True, "items": len(rows), "status": summary["status"],
              "template": template_csv}
    if args.check:
        chk = check_filled(rows, os.path.abspath(args.check))
        result = {"pass": chk["pass"], **chk, "template": template_csv}
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if result["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
