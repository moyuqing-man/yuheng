"""DFM / 成本估算（零依赖，纯算术 + 工艺规则表）。

口径说明（写进报告，别当成报价）：
  - 结构件成本 = 材料 + 加工（CNC 按包围盒体积标价，SLS 按克重）
  - 加工费单价取长三角小批量常见区间中值，只用于“量级判断”，不是询价结果
  - PCB 按双层板面积计价 + 工程费均摊，未含元器件
  - 一切单价都标 unquoted=true；真实报价必须拿 Gerber/STEP 去询

判据分两组：
  DFM  —— 可制造性（硬判定：最小特征、长厚比、拼板、PCB DFM 违规）
  COST —— 成本与起订量（信息项，不阻塞交付）
"""

from __future__ import annotations

import argparse
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import load_json, quote_probe, utf8_stdout
from sim_common import dump, finish, head, info_row, row, summarize, table

# 工艺表：单价为「未询价」的量级值
PROCESS = {
    "cnc_aluminum": {"label": "CNC 6061-T6", "material_cny_g": 0.035,
                     "machining_cny_cm3": 1.80, "setup_cny": 15.0,
                     "min_feature_mm": 1.0, "max_slender": 60.0,
                     "moq": 1, "lead_days": 5},
    "sls": {"label": "SLS PA12", "material_cny_g": 1.20,
            "machining_cny_cm3": 0.0, "setup_cny": 8.0,
            "min_feature_mm": 0.8, "max_slender": 15.0,
            "moq": 1, "lead_days": 3},
}
PCB = {"cny_cm2": 0.11, "eng_fee_cny": 50.0, "panel_moq": 5, "lead_days": 3,
       "min_board_mm": 10.0, "max_board_mm": 250.0, "rail_mm": 5.0}
SHEETS = [(100.0, 80.0), (130.0, 100.0), (150.0, 120.0), (200.0, 150.0)]


def part_cost(p: dict, qty: int) -> dict:
    proc = PROCESS.get(p.get("process"), PROCESS["cnc_aluminum"])
    vol_cm3 = float(p.get("volume_mm3") or 0.0) / 1000.0
    mass_g = float(p.get("mass_g") or 0.0)
    material = mass_g * proc["material_cny_g"]
    machining = vol_cm3 * proc["machining_cny_cm3"]
    unit = material + machining + proc["setup_cny"] / max(qty, 1)
    return {"part": p["part"], "label": p.get("label"), "process": proc["label"],
            "material_cny": round(material, 2), "machining_cny": round(machining, 2),
            "setup_share_cny": round(proc["setup_cny"] / max(qty, 1), 2),
            "unit_cny": round(unit, 2), "lead_days": proc["lead_days"], "moq": proc["moq"]}


def panel_util(board: list) -> dict:
    """在几档标准拼板上做整数排布，取利用率最高的那档（含 5 mm 工艺边）。"""
    bw, bh = float(board[0]), float(board[1])
    best = {"sheet": None, "cols": 0, "rows": 0, "count": 0, "util": 0.0}
    for sw, sh in SHEETS:
        pitch_w, pitch_h = bw + 2 * PCB["rail_mm"], bh + 2 * PCB["rail_mm"]
        cols, rows = int(sw // pitch_w), int(sh // pitch_h)
        if cols == 0 or rows == 0:
            continue
        count = cols * rows
        util = count * bw * bh / (sw * sh)
        if util > best["util"]:
            best = {"sheet": [sw, sh], "cols": cols, "rows": rows,
                    "count": count, "util": round(util, 3)}
    return best


def build(nominal: dict, pcb: dict) -> tuple:
    parts = nominal.get("parts") or []
    board = (pcb.get("board") or {}).get("board_mm") or [60.0, 45.0]
    checks = []

    # ---------------- DFM ----------------
    min_feature = min(min(p["dims_mm"]) for p in parts) if parts else 0.0
    need = max(PROCESS.get(p.get("process"), PROCESS["cnc_aluminum"])["min_feature_mm"]
               for p in parts) if parts else 1.0
    checks.append(row(
        "DFM-1", "DFM", "结构件最小特征尺寸", "t_min = min(dims)", f"min(dims) = {min_feature} mm",
        min_feature, "mm", f">= {need} mm（刀具半径 / 打印最小壁厚）",
        min_feature >= need, "hard",
        ["dims_mm 是名义包围盒，不含孔、圆角与拔模；实际薄壁可能更薄"],
        "nominal.json parts[].dims_mm + PROCESS 表"))

    slender = []
    for p in parts:
        d = sorted(p["dims_mm"])
        lim = PROCESS.get(p.get("process"), PROCESS["cnc_aluminum"])["max_slender"]
        slender.append((p["part"], d[-1] / max(d[0], 1e-6), lim))
    worst = max(slender, key=lambda x: x[1] / x[2]) if slender else ("—", 0.0, 1.0)
    checks.append(row(
        "DFM-2", "DFM", "最大长厚比（薄壁颤振 / 装夹）",
        "k = L / t_min", f"{worst[0]}: {worst[1]:.1f} / 上限 {worst[2]:.0f}",
        worst[1], "—", f"<= {worst[2]:.0f}（本工艺经验上限）",
        worst[1] <= worst[2], "hard",
        ["按包围盒最长边/最短边估算，未考虑加强筋与夹具"],
        "nominal.json parts[] + PROCESS 表"))

    bw, bh = float(board[0]), float(board[1])
    size_ok = (PCB["min_board_mm"] <= bw <= PCB["max_board_mm"]
               and PCB["min_board_mm"] <= bh <= PCB["max_board_mm"])
    checks.append(row(
        "DFM-3", "DFM", "板尺寸与工艺边", "10 <= w,h <= 250 且各留 5 mm 工艺边",
        f"{bw:g} × {bh:g} mm，加边后 {bw + 2 * PCB['rail_mm']:g} × {bh + 2 * PCB['rail_mm']:g} mm",
        1 if size_ok else 0, "bool", "在标准拼板可加工范围内", size_ok, "hard",
        ["未做拼板 CAM，V-cut / 邮票孔形式待定"], "pcb_build.json board.board_mm"))

    viol = pcb.get("dfm_violations") or []
    checks.append(row(
        "DFM-4", "DFM", "PCB DFM 违规数", "count(dfm_violations)", f"{len(viol)} 条",
        len(viol), "条", "= 0", len(viol) == 0, "hard",
        ["pcb_build.py 的 DFM 只覆盖线宽/间距/孔环/外形，未覆盖阻抗与叠层"],
        "pcb_build.json dfm_violations"))

    util = panel_util(board)
    checks.append(row(
        "DFM-5", "DFM", "拼板利用率", "η = n·A_board / A_sheet",
        f"{util['count']} 片 / {util['sheet']} → {util['util'] * 100:.1f}%",
        util["util"] * 100.0, "%", ">= 60%（低于此值板厂会加价）",
        util["util"] >= 0.60, "soft",
        ["只做矩形整数排布，未考虑阴阳拼与异形拼板"],
        "pcb_build.json board.board_mm + SHEETS 档位"))

    comps = int((pcb.get("board") or {}).get("components") or 0)
    density = comps / max(bw * bh / 100.0, 1e-6)
    checks.append(row(
        "DFM-6", "DFM", "元件面密度", "ρ = N / A", f"{comps} 个 / {bw * bh / 100:.1f} cm²",
        density, "个/cm²", "<= 1.5 个/cm²（手工返修可及）",
        density <= 1.5, "soft",
        ["只数元件个数，未看 0402/0.4 mm 间距等高密度细节"],
        "pcb_build.json board.components"))

    # ---------------- COST ----------------
    one = [part_cost(p, 1) for p in parts]
    ten = [part_cost(p, 10) for p in parts]
    unit_one = sum(c["unit_cny"] for c in one)
    unit_ten = sum(c["unit_cny"] for c in ten)
    checks.append(info_row(
        "COST-1", "COST", "自制结构件单件合计", round(unit_one, 2), "CNY",
        "、".join(f'{c["part"]} {c["unit_cny"]}' for c in one),
        ["单价 = 材料 + 加工 + 装夹基础费；未含表面处理、公差加严与运费"],
        "nominal.json 质量/体积 + PROCESS 表"))

    pcb_area = bw * bh / 100.0
    pcb_unit = pcb_area * PCB["cny_cm2"] + PCB["eng_fee_cny"] / PCB["panel_moq"]
    checks.append(info_row(
        "COST-2", "COST", "PCB 板单片（5 片起）", round(pcb_unit, 2), "CNY",
        f"{pcb_area:.1f} cm² × ¥{PCB['cny_cm2']}/cm² + 工程费 ¥{PCB['eng_fee_cny']:.0f}/5",
        ["双层 1.6 mm 沉金，未含元器件与 SMT；拼板越满越便宜"],
        "pcb_build.json board.board_mm + PCB 价目表"))

    checks.append(info_row(
        "COST-3", "COST", "10 件小批量单件合计", round(unit_ten, 2), "CNY",
        f"装夹费摊到 10 件后由 ¥{unit_one:.2f} 降到 ¥{unit_ten:.2f}",
        ["只摊装夹费，未考虑批量折扣与刀具磨损"],
        "PROCESS 表"))

    checks.append(info_row(
        "COST-4", "COST", "自制件 + PCB 整机合计", round(unit_one + pcb_unit, 2), "CNY",
        f"结构件 ¥{unit_one:.2f} + PCB 板 ¥{pcb_unit:.2f}",
        ["外购件（标准件/电子件/电池等）合计见 docs/BOM.csv，这里不重复计"],
        "本次计算"))

    checks.append(info_row(
        "COST-5", "COST", "起订量与交期", max(c["lead_days"] for c in one) if one else 0, "天",
        f"结构件 MOQ 1 件、交期 {max(c['lead_days'] for c in one) if one else 0} 天；"
        f"PCB MOQ {PCB['panel_moq']} 片、交期 {PCB['lead_days']} 天",
        ["交期按常规排产估，加急另计"], "PROCESS 表 + PCB 价目表"))

    quote = quote_probe()
    checks.append(info_row(
        "COST-6", "COST", "报价渠道状态", 0 if quote["status"] == "configured" else 1, "state",
        f'status={quote["status"]}；provider={quote.get("provider") or "未配置"}；'
        f'transport={quote.get("transport") or "—"}',
        ["接口只读本地配置，不发网络请求；不会自动登录或下单",
         "填 work/quote_config.json（provider / transport / endpoint / api_key / login）后重跑生效"],
        "pc_core.quote_probe"))

    payload_meta = {
        "process": PROCESS, "pcb": PCB,
        "parts": one, "parts_qty10": ten,
        "panel": util, "unquoted": True, "quote": quote_probe(),
    }
    return checks, payload_meta


def render(checks, meta) -> str:
    lines = head("DFM 与成本估算", "productchain/dfm@1", [
        "本报告是**规则表 + 算术**，不是报价单：所有单价 `unquoted=true`。",
        "结构件尺寸来自名义包围盒，真实可制造性还要看孔位、圆角、公差与装夹方案。",
        "PCB 只引用 pcb_build.py 的 DFM 结论，未做阻抗、叠层与 SMT 可焊性校核。",
    ])
    lines += ["## 1. 判据表", ""] + table(checks)
    lines += ["", "## 2. 逐件成本（单件 / 10 件）", "",
              "| 零件 | 工艺 | 材料 | 加工 | 装夹分摊 | 单件合计 | 10 件单价 |",
              "|---|---|---|---|---|---|---|"]
    for a, b in zip(meta["parts"], meta["parts_qty10"]):
        lines.append(f'| {a["label"]} | {a["process"]} | ¥{a["material_cny"]} | '
                     f'¥{a["machining_cny"]} | ¥{a["setup_share_cny"]} | '
                     f'¥{a["unit_cny"]} | ¥{b["unit_cny"]} |')
    p = meta["panel"]
    lines += ["", "## 3. 拼板", "",
              f'- 最优档位 {p["sheet"]} mm，{p["cols"]}×{p["rows"]} = {p["count"]} 片，'
              f'利用率 {p["util"] * 100:.1f}%。',
              "- 低于 60% 时板厂通常按最小面积计价，实际单价会高于按面积算的值。",
              "", "## 4. 报价接口（留口子，未联网）", "",
              f'- 状态：`{meta["quote"]["status"]}`；配置文件：'
              f'`{meta["quote"].get("config_path") or "未创建"}`。',
              "- 需要填的字段：" + "、".join(f"`{k}`" for k in meta["quote"]["fields_required"]) + "。",
              "- 模板：`work/quote_config.example.json`；填好后重跑本脚本，成本项会带上真实渠道。",
              "- **本链路不会自动登录或下单**：淘宝/1688 需要扫码的，一律交回人来授权。",
              "", "## 5. 明确没做的事", "",
              "- 没有询价：所有单价是量级值，正式报价必须拿 Gerber 与 STEP 去问。",
              "- 没有 CAM 与工艺排程：拼板形式、V-cut、阻抗叠层均未出图。",
              "- 没有良率与报废率模型：小批量按全检、无返工计。"]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="DFM 与成本估算")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    nominal = load_json(args.nominal)
    pcb = load_json(args.pcb)
    checks, meta = build(nominal, pcb)
    summary = summarize(checks, measured=False, note="规则表 + 算术，未询价、未打样")
    payload = {"schema": "productchain/dfm@1",
               "inputs": {"board_mm": (pcb.get("board") or {}).get("board_mm"),
                          "part_count": len(nominal.get("parts") or [])},
               **meta, "checks": checks, "summary": summary}
    finish(args.out, "dfm", payload, render(checks, meta), args.docs)
    print(dump({"summary": summary, "unit_cny": payload["parts"] and
                sum(c["unit_cny"] for c in payload["parts"])}))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())