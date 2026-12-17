"""A6 · spec gap 登记：每条 gap 补 owner / 关闭判据 / 关联门禁，并在 G8 校验。

背景：`spec/atlas4/spec.v2.json` 的 `gaps` 里有 14 个节点（STR-14…TST-141），
但原文只有一句“这是 gap”，没有负责人、没有关闭判据、没挂门禁。改版时最容易漏。
本脚本把「谁负责、做到什么算关闭、由哪道门判」写成一份可校验的登记册，
由 `chain.py` 的 G8 读取：14 条缺一条、字段为空、门禁号不存在，G8 直接 fail。

关键口径：**登记完整 ≠ gap 已关闭**。
  - `closed`   ：有产物且判据全过（当前 0 条）
  - `partial`  ：有产物/有判据，但只覆盖一部分（如二维 FE、解析仿真、未实测）
  - `open`     ：只有判据或只有方案，没有可判产物
G8 判的是“无无主 gap”，不是“gap 全清零”；真实状态照实写，不许把 open 改成 closed。

用法：
  python gap_register.py --spec spec/atlas4/spec.v2.json --out work/atlas4 \
      --docs output/drone-full/docs --spec-out spec/atlas4
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

KNOWN_GATES = {f"G{i}" for i in range(0, 14)}
STATUS_ENUM = {"closed", "partial", "open"}

# 登记表：id → owner / 关闭判据 / 关联门禁 / 当前状态 / 证据
BINDINGS = {
    "STR-14": {
        "owner": "仿真负责人（结构/热/电磁/气动）",
        "criteria": "结构、热、电磁、气动四个 L3 专项各有一份可复算报告（公式+代入值+阈值）；"
                    "未做的求解器能力（三维实体 FE / RANS / 全波）必须逐条写明",
        "gate": "G11", "status": "partial",
        "evidence": ["work/atlas4/sim/sim_report.json", "work/atlas4/sim/SIMULATION.md"],
        "note": "四类专项已拆分并出报告，但仍是解析估算 + 二维有限元 + BEMT。",
    },
    "STR-141": {
        "owner": "结构仿真（FEM）",
        "criteria": "二维 FE（Hermite 梁 + 12 自由度板）与闭式解互证，网格收敛性自检通过；"
                    "三维实体网格、孔边应力集中、接触/塑性明确列为未做",
        "gate": "G11", "status": "partial",
        "evidence": ["work/atlas4/sim/fem_report.json", "work/atlas4/sim/FEM.md"],
        "note": "梁点载对 PL³/3EI、板挠度级数解已互证；不是三维实体有限元。",
    },
    "STR-142": {
        "owner": "热设计",
        "criteria": "集总热阻给出 MOS 结温与舱内温升，并写清自然对流假设；"
                    "热-电耦合（Tj 回灌 Rds_on）未做时必须在报告与 open_items 同时标注",
        "gate": "G11", "status": "partial",
        "evidence": ["work/atlas4/sim/sim_report.json"],
        "note": "结温 75.6 ℃ 为独立计算，未回灌器件参数。",
    },
    "STR-143": {
        "owner": "EMC",
        "criteria": "腔模谐振、孔径屏蔽、共模发射三项有算例与限值比对；允许“措施后通过”，"
                    "但必须 measured=false，且不得声称暗室通过",
        "gate": "G11", "status": "partial",
        "evidence": ["work/atlas4/sim/emc_report.json", "work/atlas4/sim/EMC.md"],
        "note": "29.0 dB 衰减为估算，无暗室实测。",
    },
    "STR-144": {
        "owner": "气动",
        "criteria": "BEMT + 涡管给出悬停转速、FM、电功率，并与 0D 动量理论对照；"
                    "RANS/LES 与叶型实测明确列为未做",
        "gate": "G11", "status": "partial",
        "evidence": ["work/atlas4/sim/cfd_report.json", "work/atlas4/sim/CFD.md"],
        "note": "名义极曲线，无实测桨数据。",
    },
    "MFG-14": {
        "owner": "工艺 / 供应链",
        "criteria": "DFM 规则表给出违规数与成本量级，并标 unquoted=true；"
                    "模具、SMT 产线、良率与认证只到方案层时必须逐项列出",
        "gate": "G11", "status": "partial",
        "evidence": ["work/atlas4/sim/dfm_report.json", "work/atlas4/sim/DFM.md",
                     "work/atlas4/sim/mold_report.json"],
        "note": "成本为规则表量级值，未询价；上壳已出模具可行性示意，其余外观件未出模具图。",
    },
    "MFG-141": {
        "owner": "工艺 / 合规",
        "criteria": "注塑模具（分型/拔模/收缩）、SMT 产线、无线电型号核准、锂电运输四条路径"
                    "各写清所需文件、责任方与未完成项",
        "gate": "G11 / F3", "status": "partial",
        "evidence": ["output/drone-full/docs/MOLD.md",
                     "work/atlas4/sim/mold_report.json",
                     "work/atlas4/sim/mold_feasibility.svg",
                     "output/drone-full/docs/COMPLIANCE.md"],
        "note": "注塑路径已出上壳可行性示意（分型/拔模/收缩/合模力）；"
                "SMT 产线节拍、无线电型号核准、锂电运输文件仍未做。",
    },
    "TST-11": {
        "owner": "硬件测试",
        "criteria": "上电、电源轨、纹波、IMU 自检四步均有判据与记录表；"
                    "FAI 模板覆盖关键尺寸与实测值；实物未执行时状态只能是 pending",
        "gate": "G7 / G10", "status": "partial",
        "evidence": ["work/atlas4/test/functional_test.json",
                     "output/drone-full/test/fai_template.csv"],
        "note": "13 项已执行（主机/静态），5 项实物测试 pending。",
    },
    "TST-111": {
        "owner": "硬件测试",
        "criteria": "限流 100 mA 上电、5 V/3.3 V ±5%、3.3 V 纹波 ≤50 mV、IMU 零偏记录，"
                    "每步有失败处理；记录表区分 executed / pending",
        "gate": "G7", "status": "partial",
        "evidence": ["work/atlas4/test/functional_test.json",
                     "work/atlas4/test/FUNCTIONAL_TEST.md"],
        "note": "步骤与阈值已写；实物未上电。",
    },
    "TST-13": {
        "owner": "试飞 / 数据",
        "criteria": "主观评分表（抖动/噪声/手感）与客观日志指标（振动 RMS/温升/电流峰值）"
                    "各有 5 级量表与阈值；无实机数据时标 no_data",
        "gate": "G7 / F2", "status": "partial",
        "evidence": ["work/atlas4/test/functional_test.json",
                     "output/drone-full/test/fai_template.csv"],
        "note": "指标与阈值已定，无试飞数据。",
    },
    "TST-131": {
        "owner": "持证飞手",
        "criteria": "试飞员评分表模板：抖动、噪声、手感各 1–5 分 + 备注；至少 3 名飞手、"
                    "同一架次条件；未执行时表内为空并标 pending",
        "gate": "F2 / G7", "status": "open",
        "evidence": ["output/drone-full/test/fai_template.csv"],
        "note": "只有模板，未组织试飞。",
    },
    "TST-132": {
        "owner": "数据 / 固件",
        "criteria": "日志采集项（振动 RMS、温升、电流峰值）给出采样率、阈值与判定规则；"
                    "无实机日志时写 no_data，不得用仿真值冒充",
        "gate": "G7", "status": "open",
        "evidence": ["work/atlas4/test/FUNCTIONAL_TEST.md"],
        "note": "无实机日志；固件只跑主机测试。",
    },
    "TST-14": {
        "owner": "试飞",
        "criteria": "悬停 5 min、低电返航、失控保护三项有前置检查、场地要求、判据与中止条件；"
                    "未试飞时只写“地面判据”，不得写“已试飞”",
        "gate": "G7 / F5", "status": "partial",
        "evidence": ["work/atlas4/test/functional_test.json",
                     "output/drone-full/docs/TUTORIAL.md"],
        "note": "地面判据与红线已写；空中测试未执行。",
    },
    "TST-141": {
        "owner": "持证飞手",
        "criteria": "悬停 5 min、低电返航、失控保护各有记录表与通过阈值；"
                    "未执行时保持 pending，并由 FAI/功能测试台账引用",
        "gate": "G7 / F5", "status": "open",
        "evidence": ["work/atlas4/test/fai_template.csv"],
        "note": "未试飞；5 项 pending 里含悬停与返航。",
    },
}

# 产品档案可整表覆盖登记册：PRODUCTCHAIN_GAP_BINDINGS 指向 JSON 时按 id 合并
_BIND_OVERRIDE = os.environ.get("PRODUCTCHAIN_GAP_BINDINGS", "")
if _BIND_OVERRIDE and os.path.exists(_BIND_OVERRIDE):
    try:
        with open(_BIND_OVERRIDE, "r", encoding="utf-8-sig") as _fh:
            _EXTRA = json.load(_fh)
        if isinstance(_EXTRA, dict):
            BINDINGS.update(_EXTRA)
    except Exception:
        pass


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _read_json_if_exists(path: str):
    try:
        return load_json(path) if os.path.isfile(path) else None
    except Exception:
        return None


def build_firmware_readiness(firmware_dir) -> dict:
    """从各 target 的 latest 完整报告生成四项独立 readiness。

    不把主机测试、visual、real_flash 或 hardware_boot 相互替代；缺少 fwlab
    时四项均为 open。此结构是附加字段，不改变原 14 条 spec gap 的 summary。
    """
    fw = os.path.abspath(os.fspath(firmware_dir))
    fwlab = os.path.join(fw, "fwlab")
    latest = _read_json_if_exists(os.path.join(fwlab, "latest.json")) or {}
    entries = latest.get("targets") if isinstance(latest, dict) else None
    entries = entries if isinstance(entries, dict) else {}
    reports = []
    for target_id in sorted(entries):
        summary = entries[target_id]
        if not isinstance(summary, dict) or not isinstance(summary.get("report_path"), str):
            continue
        # 只允许 latest 相对路径位于 fwlab 内；损坏/越界路径直接忽略为无证据。
        rel = summary["report_path"].replace("\\", "/")
        parts = rel.split("/")
        if not rel or rel.startswith("/") or ".." in parts or (len(rel) > 1 and rel[1] == ":"):
            continue
        doc = _read_json_if_exists(os.path.join(fwlab, *parts))
        if isinstance(doc, dict):
            reports.append((target_id, doc))

    sim_reports = [(tid, doc) for tid, doc in reports if doc.get("mode") == "simulate"]
    flash_reports = [(tid, doc) for tid, doc in reports if doc.get("mode") == "flash"]
    sim_pass = []
    blocked = []
    failed = []
    for tid, doc in sim_reports:
        error = doc.get("error") if isinstance(doc.get("error"), dict) else {}
        if (doc.get("verdict") == "pass" and doc.get("executed") is True
                and doc.get("evidence_level") == "instruction_simulation"):
            sim_pass.append(tid)
        elif doc.get("verdict") == "blocked" or error.get("code") in {
            "FW_TOOL_MISSING", "FW_PLATFORM_UNVERIFIED", "FW_IMAGE_UNLOADABLE",
        }:
            blocked.append(f"{tid}:{error.get('code') or doc.get('verdict')}")
        else:
            failed.append(f"{tid}:{error.get('code') or doc.get('verdict') or 'invalid'}")
    if sim_pass and not (blocked or failed):
        sim_status = "partial"  # 多 target 时由 G7 required_targets 决定是否全部通过。
    elif blocked:
        sim_status = "blocked"
    elif failed:
        sim_status = "open"
    else:
        sim_status = "open"
    sim_reason = (
        f"pass={sim_pass}; blocked={blocked}; failed={failed}"
        if reports else "未找到 fwlab latest/完整报告；不得把主机 13/13 当作目标机仿真"
    )

    flash_pass, boot_pass = [], []
    for tid, doc in flash_reports:
        real = doc.get("real_flash") if isinstance(doc.get("real_flash"), dict) else {}
        boot = doc.get("hardware_boot") if isinstance(doc.get("hardware_boot"), dict) else {}
        if doc.get("executed") is True and real.get("write_pass") is True \
                and real.get("verify_pass") is True:
            flash_pass.append(tid)
            if real.get("reset_pass") is True and boot.get("pass") is True \
                    and isinstance(boot.get("markers"), list) and boot.get("markers"):
                boot_pass.append(tid)

    simulated_scopes, uncovered = [], []
    for _, doc in sim_reports + flash_reports:
        scope = doc.get("scope") if isinstance(doc.get("scope"), dict) else {}
        if isinstance(scope.get("simulated"), list):
            simulated_scopes.extend(str(x) for x in scope["simulated"])
        if isinstance(scope.get("not_covered"), list):
            uncovered.extend(str(x) for x in scope["not_covered"])
    if uncovered and any(
        isinstance(doc.get("scope"), dict) and doc["scope"].get("simulated")
        for _, doc in sim_reports
    ):
        peripheral_status = "partial"
        peripheral_reason = "已有 CPU/内存/UART 等模型；仍未覆盖: " + ", ".join(sorted(set(uncovered))[:12])
    elif any("imu" in str(x).lower() or "esc" in str(x).lower() for x in uncovered):
        peripheral_status = "blocked"
        peripheral_reason = "报告明确列出未建模外设: " + ", ".join(sorted(set(uncovered))[:12])
    else:
        peripheral_status = "open"
        peripheral_reason = "没有可确认的 IMU/电源/PWM 等外设模型或实测证据"

    common = {"gate": "G7", "source": "work/<product>/firmware/fwlab/latest.json"}
    return {
        "simulation": {
            **common, "status": sim_status, "passed_targets": sim_pass,
            "blocked_or_failed": blocked + failed,
            # 独立 readiness 不知道产品 required_targets；全量结论由 G7 stats 给出。
            "all_required_pass": None,
            "reason": sim_reason,
            "closure_criteria": "G7 required_targets 中每个 target 均有当前源码/镜像绑定、"
                                 "UART 标记齐全且 scope 覆盖 required_scope 的 simulate pass",
        },
        "real_flash": {
            **common, "status": "closed" if flash_pass else "open",
            "passed_targets": flash_pass,
            "reason": ("写入与读回校验通过: " + ", ".join(flash_pass))
                      if flash_pass else "无真实 flash 写入+verify 通过证据；未执行不等于失败",
            "closure_criteria": "目标板识别匹配、封装脚位核查完成，real_flash.write_pass/"
                                 "verify_pass=true 且绑定同一镜像哈希与原始日志",
        },
        "hardware_boot": {
            **common, "status": "closed" if boot_pass else "open",
            "passed_targets": boot_pass,
            "reason": (
                "独立启动日志/标记通过: " + ", ".join(boot_pass)
                if boot_pass else
                "无硬件启动日志和自检标记；real_flash 成功不自动关闭本项"
            ),
            "closure_criteria": "真实烧录/reset 后由串口正文确认约定启动与自测标记，"
                                 "hardware_boot.pass=true 且日志哈希有效",
        },
        "peripheral_model": {
            **common, "status": peripheral_status,
            "simulated": sorted(set(simulated_scopes)),
            "not_covered": sorted(set(uncovered)),
            "reason": peripheral_reason,
            "closure_criteria": "IMU、气压/电源、ESC/PWM、USB 等按产品必需范围分别建立并验证模型；"
                                 "未建模项必须保持 open/blocked，不得以 CPU/UART pass 替代",
        },
    }


def render_md(reg: dict) -> str:
    lines = ["# spec gap 登记册（A6）", "",
             f"> 生成于 {reg['generated_at']} · 源 `{os.path.basename(reg['spec'])}` · "
             f"sha256 `{reg['spec_sha256'][:16]}…`", "",
             "口径：**登记完整 ≠ gap 已关闭**。`partial` 表示有产物/有判据但只覆盖一部分；"
             "`open` 表示只有判据或只有方案。G8 判的是“无无主 gap”。", "",
             "| 编号 | 标题 | 负责人 | 关闭判据 | 关联门禁 | 状态 |",
             "|---|---|---|---|---|---|"]
    for g in reg["gaps"]:
        lines.append(f'| {g["id"]} | {g["title"]} | {g["owner"]} | {g["criteria"]} | '
                     f'{g["gate"]} | {g["status"]} |')
    s = reg["summary"]
    lines += ["", "## 汇总", "",
              f'- 条目：{s["total"]}（closed {s["closed"]} / partial {s["partial"]} / open {s["open"]}）',
              f'- 有 owner：{s["with_owner"]}/{s["total"]} · 有判据：{s["with_criteria"]}/{s["total"]} · '
              f'有门禁：{s["with_gate"]}/{s["total"]}',
              f'- G8 判定：**{"pass" if s["pass"] else "fail"}**'
              + ("" if s["pass"] else f'（{"; ".join(s["errors"])}）'),
              "", "## 登记不等于关闭", ""]
    for g in reg["gaps"]:
        if g["note"]:
            lines.append(f'- **{g["id"]}**：{g["note"]}')
    readiness = reg.get("firmware_readiness") or {}
    if readiness:
        lines += ["", "## 固件证据分层（不改变上述 spec gap 汇总）", ""]
        for key, label in (("simulation", "指令仿真"), ("real_flash", "真实烧录"),
                           ("hardware_boot", "硬件启动"), ("peripheral_model", "外设模型")):
            item = readiness.get(key) or {}
            lines.append(f'- **{label} / {item.get("status", "open")}**：'
                         f'{item.get("reason", "")} 关闭判据：{item.get("closure_criteria", "")}')
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="spec gap 登记与 G8 校验")
    ap.add_argument("--spec", required=True)
    ap.add_argument("--out", required=True, help="work/<name> 目录（写 gap_register.json）")
    ap.add_argument("--docs", default="", help="文档目录（写 GAPS.md）")
    ap.add_argument("--spec-out", default="", help="spec 仓库目录（写 gaps.v1.json）")
    args = ap.parse_args()

    spec_path = os.path.abspath(args.spec)
    spec = load_json(spec_path)
    gap_ids = [str(g) for g in (spec.get("gaps") or [])]
    nodes = {str(n.get("id")): n for n in (spec.get("nodes") or []) if isinstance(n, dict)}
    errors = []
    rows = []
    for gid in gap_ids:
        b = BINDINGS.get(gid)
        node = nodes.get(gid) or {}
        if not b:
            errors.append(f"{gid} 没有登记（无主 gap）")
            rows.append({"id": gid, "title": node.get("title"), "owner": "", "criteria": "",
                         "gate": "", "status": "open", "note": "缺登记", "evidence": []})
            continue
        owner = (b.get("owner") or "").strip()
        criteria = (b.get("criteria") or "").strip()
        gate = (b.get("gate") or "").strip()
        status = b.get("status") or "open"
        if not owner:
            errors.append(f"{gid} owner 为空")
        if not criteria:
            errors.append(f"{gid} 关闭判据为空")
        gates = [t.strip() for t in gate.replace("／", "/").split("/") if t.strip()]
        if not gates or not any(t in KNOWN_GATES for t in gates):
            errors.append(f"{gid} 关联门禁非法：{gate!r}")
        if status not in STATUS_ENUM:
            errors.append(f"{gid} 状态非法：{status}")
        rows.append({
            "id": gid, "title": node.get("title"), "level": node.get("level"),
            "kind": node.get("kind"), "owner": owner, "criteria": criteria,
            "gate": gate, "status": status,
            "evidence": b.get("evidence") or [], "note": b.get("note", ""),
        })
    summary = {
        "total": len(gap_ids),
        "with_owner": sum(1 for r in rows if r["owner"]),
        "with_criteria": sum(1 for r in rows if r["criteria"]),
        "with_gate": sum(1 for r in rows if r["gate"]),
        "closed": sum(1 for r in rows if r["status"] == "closed"),
        "partial": sum(1 for r in rows if r["status"] == "partial"),
        "open": sum(1 for r in rows if r["status"] == "open"),
        "errors": errors,
        "pass": not errors and bool(rows),
    }
    reg = {
        "schema": "designchain/gaps@1",
        "generated_at": now_iso(),
        "spec": spec_path,
        "spec_sha256": sha256_file(spec_path),
        "gaps": rows,
        "summary": summary,
        "firmware_readiness": build_firmware_readiness(
            os.path.join(os.path.abspath(args.out), "firmware")
        ),
        "status_legend": {"closed": "有产物且判据全过", "partial": "有产物/判据但只覆盖一部分",
                          "open": "只有判据或方案，无可判产物"},
    }
    out = ensure_dir(os.path.abspath(args.out))
    save_json(os.path.join(out, "gap_register.json"), reg)
    if args.spec_out:
        save_json(os.path.join(ensure_dir(os.path.abspath(args.spec_out)), "gaps.v1.json"), reg)
    if args.docs:
        docs = ensure_dir(os.path.abspath(args.docs))
        with open(os.path.join(docs, "GAPS.md"), "w", encoding="utf-8") as f:
            f.write(render_md(reg))
    print(json.dumps({"pass": summary["pass"], "total": summary["total"],
                      "closed": summary["closed"], "partial": summary["partial"],
                      "open": summary["open"], "errors": errors},
                     ensure_ascii=False, indent=2))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
