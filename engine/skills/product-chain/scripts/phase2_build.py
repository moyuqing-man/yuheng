"""PHASE 02 交付件：PCB 首件/上电/示波器/跌落台架规程 + 关键料询价包。

为什么单独一份：
  C1/C5/D5 是**物理动作**（打样、上电、示波器、跌落、台架），软件不能替人做；
  但可以把它变成「可执行的表格 + 可机器判定的导入器」：

  - `test/pcb_testplan.md`：每条测试的方法、判据、记录字段；
  - `test/pcb_test_template.csv`：空表，现场填 measured/pass/operator/date；
  - `test/pcb_test.json`：默认全部 pending；填完用 `--import` 导入，按阈值判 pass/fail；
  - `docs/RFQ.csv`：5 个关键料的询价单（MPN / 封装 / 数量 / 要求字段）；
  - `docs/BOM_PCB.csv`：41 个器件的采购清单，未询价的一律标 `unquoted`；
  - `work/quotes.csv` 填好后 `--import` 会把真实报价写进 BOM_PCB.csv。

口径：
  - 默认 **不伪造实测**：没有 filled.csv 就全部 pending，BOM 全部 unquoted；
  - 导入时缺 supplier / price / date / source 任一项，该行拒绝入账；
  - 测试判据与 SPEC/仿真同源（纹波 50 mV、跳变 250 mV、fc 32 kHz 等）。
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import sys
from datetime import date

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

import importlib
NL = importlib.import_module(os.environ.get("PRODUCTCHAIN_NETLIST", "netlist_source"))
from pcb_build import mpn_of

# 关键料：5 个（C6）
KEY_REFS = ["U1", "U2", "U3", "U4", "U5"]
KEY_QTY = {"U1": 5, "U2": 5, "U3": 5, "U4": 10, "U5": 10}

# 参考价（未询价）：只用于量级，不用于签核
REF_PRICE = {
    "U1": 45.0, "U2": 26.0, "U3": 8.0, "U4": 3.5, "U5": 0.8,
    "J1": 1.2, "J2": 2.5, "J3": 1.8, "J4": 1.8, "J5": 1.8, "J6": 1.8, "J7": 1.8, "J8": 1.0,
    "Y1": 1.2, "L1": 1.5, "D1": 0.1, "D2": 0.15, "C3": 1.2,
}

TESTS = [
    # id, phase, name, method, criterion, unit
    ("PWR-01", "C1 首件", "目视与极性", "10× 放大镜/显微镜逐面检查", "无立碑/桥连/偏位>0.2mm/虚焊", "bool"),
    ("PWR-02", "C1 首件", "电源对地短路", "DMM 二极管档：VBAT/5V/3V3 对 GND", ">1 MΩ（无短路）", "MOhm"),
    ("PWR-03", "C1 上电", "空载输入电流", "12.0 V 限流 0.2 A 上电", "≤ 0.15 A", "A"),
    ("PWR-04", "C1 上电", "+5V 输出", "DMM 测 Cout 两端", "4.85–5.15 V", "V"),
    ("PWR-05", "C1 上电", "+3V3 输出", "DMM 测 C_d6 两端", "3.20–3.40 V", "V"),
    ("PWR-06", "C1 上电", "MCU 启动", "SWD 读 IDCODE + LED 闪烁", "IDCODE=0x2BA01477；LED 1 Hz", "bool"),
    ("PWR-07", "C1 上电", "IMU/气压计 ID", "SPI 读 WHO_AM_I / ID", "ICM-42688=0x47；DPS310=0x10", "bool"),
    ("PWR-08", "C1 上电", "USB 枚举", "USB FS 插入 PC", "识别为 STM32 DFU/串口，12 Mbps", "bool"),
    ("PWR-09", "C1 上电", "ESC PWM 四路", "示波器/逻辑分析仪测 J3–J6", "400 Hz，1000–2000 µs，四路独立", "bool"),
    ("PWR-10", "C1 上电", "MP1584 温升", "1 A 负载 10 min，热电偶/热像", "壳温 ≤ 85 °C", "C"),
    ("SCOPE-01", "C5 示波器", "输出纹波", "20 MHz BW，探针地环，Cout 两端", "≤ 50 mVpp", "mV"),
    ("SCOPE-02", "C5 示波器", "开关节点振铃", "10× 探针测 SW，20 MHz BW", "峰值 ≤ VIN+5 V，振铃 < 100 ns", "V"),
    ("SCOPE-03", "C5 示波器", "负载跳变 0.3→2.7 A", "电子负载 10 A/µs，测 Vout", "跌落 ≤ 250 mV，恢复 ≤ 300 µs", "mV"),
    ("SCOPE-04", "C5 示波器", "启动波形", "上电触发，测 Vout 与 COMP", "单调，无过冲 >5.25 V，软启动 1–2 ms", "V"),
    ("SCOPE-05", "C5 示波器", "环路 Bode（可选）", "注入 10 mV 扫频（10 Hz–500 kHz）", "fc=32 kHz±30%，PM ≥ 45°", "Hz"),
    ("DROP-01", "D5 跌落", "1.2 m 六面跌落", "混凝土地面，每面 1 次", "无裂纹/无松脱，功能正常", "bool"),
    ("DROP-02", "D5 台架", "悬停推力", "台架测力计，T/W=2 工况", "总推力 ≥ 26.5 N，四电机偏差 ≤ 5%", "N"),
    ("DROP-03", "D5 台架", "振动", "10–2000 Hz，1 g 扫频", "无结构共振失效，紧固件不松", "bool"),
    ("DROP-04", "D5 台架", "10 min 悬停", "台架悬停，记录电流/温度", "电机 ≤ 80 °C，电流漂移 ≤ 5%", "C"),
]

TEST_FIELDS = ["item_id", "phase", "name", "method", "criterion", "unit",
               "measured", "pass", "operator", "date", "note"]


def write_tests(test_dir: str, docs: str) -> dict:
    tdir = ensure_dir(test_dir)
    if docs:
        ensure_dir(docs)
    rows = []
    for tid, phase, name, method, crit, unit in TESTS:
        rows.append({"item_id": tid, "phase": phase, "name": name, "method": method,
                     "criterion": crit, "unit": unit, "measured": "", "pass": "",
                     "operator": "", "date": "", "note": ""})
    csv_path = os.path.join(tdir, "pcb_test_template.csv")
    with open(csv_path, "w", encoding="utf-8-sig", newline="") as f:
        w = csv.DictWriter(f, fieldnames=TEST_FIELDS)
        w.writeheader()
        w.writerows(rows)
    # 已有实测记录时保留 measured/pass/operator/date/note，只刷新测试定义
    old_path = os.path.join(tdir, "pcb_test.json")
    old = load_json(old_path) if os.path.exists(old_path) else {}
    old_by_id = {it.get("item_id"): it for it in old.get("items", [])}
    for r in rows:
        o = old_by_id.get(r["item_id"])
        if o:
            for k in ("measured", "pass", "operator", "date", "note"):
                r[k] = o.get(k, "")
    npass = sum(1 for i in rows if i.get("pass") == "pass")
    nfail = sum(1 for i in rows if i.get("pass") == "fail")
    payload = {"schema": "productchain/pcbtest@1", "generated_at": now_iso(),
               "items": rows, "summary": {"total": len(rows), "pass": npass, "fail": nfail,
                                          "pending": len(rows) - npass - nfail},
               "note": "默认全部 pending；现场填 pcb_test_template.csv 后用 --import 导入"}
    save_json(old_path, payload)
    md = render_tests(payload)
    with open(os.path.join(tdir, "pcb_testplan.md"), "w", encoding="utf-8") as f:
        f.write(md)
    if docs:
        with open(os.path.join(docs, "PCB_TEST.md"), "w", encoding="utf-8") as f:
            f.write(md)
    return payload


def render_tests(p: dict) -> str:
    lines = ["# PCB 首件 / 上电 / 示波器 / 跌落台架规程（PHASE 02）", "",
             f"> schema `productchain/pcbtest@1` · 生成于 {p['generated_at']}", "",
             "> 软件不能代替打样、上电、示波器与跌落；本表把每步变成可执行记录，",
             "> 默认全部 `pending`，现场填 `pcb_test_template.csv` 后导入判定。", "",
             "## 记录表", "",
             "| 编号 | 阶段 | 项目 | 方法 | 判据 | 单位 |", "|---|---|---|---|---|---|"]
    for it in p["items"]:
        lines.append(f'| {it["item_id"]} | {it["phase"]} | {it["name"]} | '
                     f'{it["method"]} | {it["criterion"]} | {it["unit"]} |')
    lines += ["", "## 导入方法", "",
              "1. 复制 `test/pcb_test_template.csv` 为 `test/pcb_test_filled.csv`；",
              "2. 填 `measured`（数值或 true/false）、`operator`、`date`；",
              "3. 运行 `python engine/skills/product-chain/scripts/phase2_build.py "
              "--import-test test/pcb_test_filled.csv --test test --docs docs`；",
              "4. 任一 fail 会写进 `pcb_test.json`，**不会**自动改成 pass。",
              "", "## 边界", "",
              "- 判据与仿真同源（纹波 50 mV、跳变 250 mV、fc 32 kHz ±30%）；",
              "- 没有实物板时全部 pending，这是事实，不是失败；",
              "- 跌落/振动只给判据，安全与场地由执行人负责。"]
    return "\n".join(lines) + "\n"


def parse_measured(raw: str, unit: str):
    s = (raw or "").strip()
    if not s:
        return None
    if s.lower() in ("true", "false"):
        return s.lower() == "true"
    try:
        return float(s)
    except ValueError:
        return None


def judge(item: dict, value) -> bool | None:
    """按 item_id 的数值阈值判定；bool 直接取；未知判据返回 None。"""
    tid = item["item_id"]
    if value is None:
        return None
    if isinstance(value, bool):
        return value
    limits = {
        "PWR-02": (">", 1.0), "PWR-03": ("<=", 0.15), "PWR-04": ("range", (4.85, 5.15)),
        "PWR-05": ("range", (3.20, 3.40)), "PWR-10": ("<=", 85.0),
        "SCOPE-01": ("<=", 50.0), "SCOPE-03": ("<=", 250.0),
        "SCOPE-05": ("range", (32e3 * 0.7, 32e3 * 1.3)),
        "DROP-02": (">=", 26.5), "DROP-04": ("<=", 80.0),
    }
    if tid not in limits:
        return None
    op, lim = limits[tid]
    if op == "range":
        lo, hi = lim
        return lo <= value <= hi
    return value >= lim if op == ">=" else (value <= lim if op == "<=" else value > lim)


def import_tests(csv_path: str, test_dir: str, docs: str) -> dict:
    tdir = ensure_dir(test_dir)
    if docs:
        ensure_dir(docs)
    base = load_json(os.path.join(tdir, "pcb_test.json")) or {"items": []}
    by_id = {it["item_id"]: it for it in base.get("items", [])}
    with open(csv_path, "r", encoding="utf-8-sig", newline="") as f:
        for r in csv.DictReader(f):
            tid = (r.get("item_id") or "").strip()
            if tid not in by_id:
                continue
            it = by_id[tid]
            it["measured"] = (r.get("measured") or "").strip()
            it["operator"] = (r.get("operator") or "").strip()
            it["date"] = (r.get("date") or "").strip()
            it["note"] = (r.get("note") or "").strip()
            val = parse_measured(it["measured"], it["unit"])
            res = judge(it, val)
            it["pass"] = "" if res is None else ("pass" if res else "fail")
    items = base.get("items", [])
    npass = sum(1 for i in items if i.get("pass") == "pass")
    nfail = sum(1 for i in items if i.get("pass") == "fail")
    base["summary"] = {"total": len(items), "pass": npass, "fail": nfail,
                       "pending": len(items) - npass - nfail}
    base["imported_at"] = now_iso()
    base["import_source"] = os.path.abspath(csv_path)
    save_json(os.path.join(tdir, "pcb_test.json"), base)
    if docs:
        with open(os.path.join(docs, "PCB_TEST.md"), "w", encoding="utf-8") as f:
            f.write(render_tests(base))
    return base


def write_bom_pcb(docs: str, work: str) -> dict:
    ensure_dir(docs)
    quotes = {}
    qpath = os.path.join(work, "quotes.csv")
    if os.path.exists(qpath):
        with open(qpath, "r", encoding="utf-8-sig", newline="") as f:
            for r in csv.DictReader(f):
                mpn = (r.get("mpn") or "").strip()
                need = ["supplier", "price_cny", "date", "source"]
                if not mpn or any(not (r.get(k) or "").strip() for k in need):
                    continue
                try:
                    price = float(r["price_cny"])
                except ValueError:
                    continue
                quotes[mpn] = {"supplier": r["supplier"].strip(), "price_cny": price,
                               "date": r["date"].strip(), "source": r["source"].strip(),
                               "moq": r.get("moq", ""), "lead_time": r.get("lead_time", "")}

    rows = []
    for c in NL.COMPONENTS:
        ref, mpn = c["ref"], mpn_of(c)
        q = quotes.get(mpn)
        price = q["price_cny"] if q else REF_PRICE.get(ref, 0.05)
        rows.append({
            "ref": ref, "value": c["value"], "mpn": mpn, "footprint": c["footprint"],
            "qty": KEY_QTY.get(ref, 1), "unit_price_cny": f"{price:.4f}",
            "ext_price_cny": f"{price * KEY_QTY.get(ref, 1):.2f}",
            "quote_status": "quoted" if q else "unquoted",
            "supplier": q["supplier"] if q else "",
            "quote_date": q["date"] if q else "",
            "quote_source": q["source"] if q else "",
            "moq": q["moq"] if q else "",
            "lead_time": q["lead_time"] if q else "",
            "note": "" if q else "参考价（未询价）",
        })
    path = os.path.join(docs, "BOM_PCB.csv")
    with open(path, "w", encoding="utf-8-sig", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(rows[0].keys()))
        w.writeheader()
        w.writerows(rows)

    key_rows = [r for r in rows if r["ref"] in KEY_REFS]
    rfq = os.path.join(docs, "RFQ.csv")
    with open(rfq, "w", encoding="utf-8-sig", newline="") as f:
        w = csv.DictWriter(f, fieldnames=["ref", "mpn", "footprint", "qty", "target_price_cny",
                                          "need_supplier", "need_price", "need_moq",
                                          "need_lead_time", "need_date", "need_source"])
        w.writeheader()
        for r in key_rows:
            w.writerow({"ref": r["ref"], "mpn": r["mpn"], "footprint": r["footprint"],
                        "qty": r["qty"], "target_price_cny": f'{REF_PRICE.get(r["ref"], 0):.2f}',
                        "need_supplier": "是", "need_price": "是", "need_moq": "是",
                        "need_lead_time": "是", "need_date": "是", "need_source": "是"})

    quoted = sum(1 for r in rows if r["quote_status"] == "quoted")
    md = ["# 关键料询价与 BOM（PHASE 02 · C6）", "",
          f"> 生成于 {now_iso()}；5 个关键料：{', '.join(KEY_REFS)}", "",
          f"- `docs/RFQ.csv`：询价单（{len(key_rows)} 行）",
          f"- `docs/BOM_PCB.csv`：{len(rows)} 个器件，quoted {quoted} / unquoted {len(rows) - quoted}",
          "- 未询价的一律 `参考价（未询价）`，不得当真实报价使用。", "",
          "## 询价导入", "",
          "把供应商回复整理成 `work/quotes.csv`：",
          "",
          "```csv",
          "mpn,supplier,price_cny,moq,lead_time,date,source",
          "STM32F405RGT6,立创商城,42.50,1,3天,2026-12-15,https://item.szlcsc.com/...",
          "```",
          "",
          "缺 supplier / price / date / source 任一项的行会被拒绝（不静默入账）。",
          "", "## 关键料清单", "",
          "| 位号 | MPN | 封装 | 数量 | 参考价 | 状态 |", "|---|---|---|---|---|---|"]
    for r in key_rows:
        md.append(f'| {r["ref"]} | {r["mpn"]} | {r["footprint"]} | {r["qty"]} | '
                  f'{r["unit_price_cny"]} | {r["quote_status"]} |')
    with open(os.path.join(docs, "QUOTE.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(md) + "\n")
    return {"bom_rows": len(rows), "quoted": quoted, "unquoted": len(rows) - quoted,
            "key_rows": len(key_rows), "bom": path, "rfq": rfq}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="PHASE 02：测试规程 + 询价包")
    ap.add_argument("--work", default="", help="pcb 工作目录（找 quotes.csv）")
    ap.add_argument("--docs", default="", help="交付 docs 目录")
    ap.add_argument("--test", default="", help="交付 test 目录")
    ap.add_argument("--out", default="", help="phase2.json")
    ap.add_argument("--import-test", default="", help="导入填好的测试 CSV")
    args = ap.parse_args()

    if args.import_test:
        payload = import_tests(args.import_test, args.test, args.docs)
        print(json.dumps({"imported": True, "summary": payload["summary"]}, ensure_ascii=False))
        return 0

    tests = write_tests(args.test, args.docs) if args.test else {"summary": {}}
    bom = write_bom_pcb(args.docs, args.work) if args.docs else {}
    payload = {"schema": "productchain/phase2@1", "generated_at": now_iso(),
               "tests": tests.get("summary"), "bom": bom,
               "note": "物理测试默认 pending；报价默认 unquoted"}
    if args.out:
        save_json(args.out, payload)
    print(json.dumps({"tests": tests.get("summary"), "bom": {
        k: bom.get(k) for k in ("bom_rows", "quoted", "unquoted", "key_rows")}},
        ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
