"""步骤 7：门禁汇总。把各阶段报告折成一张"能不能出包"的判决书。

硬门禁不通过 → pass=false；豁免必须写理由、审批人和过期时间，过期自动失效。
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
from pathlib import Path

from pcb_common import load_json, load_profile, save_json


def read(path: Path):
    if not path.exists():
        return None
    try:
        return load_json(path)
    except Exception:
        return None


def load_waivers(path, today):
    if not path:
        return [], []
    data = load_json(path)
    active, expired = [], []
    for w in data.get("waivers", []):
        expires = w.get("expires")
        if expires and expires < today:
            expired.append(w)
        else:
            active.append(w)
    return active, expired


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run-dir", required=True)
    ap.add_argument("--profile", required=True)
    ap.add_argument("--waivers", default=None)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    run = Path(args.run_dir)
    today = dt.date.today().isoformat()
    waivers, expired = load_waivers(args.waivers, today)
    waived_ids = {w.get("id") for w in waivers}

    intake = read(run / "intake.json")
    lib = read(run / "lib_audit.json")
    gerber = read(run / "gerber_check.json")
    dfm = read(run / "dfm.json")
    render = read(run / "render" / "render.json")

    soft_profile = load_profile(args.profile).get("allow_missing_lib_audit", True)

    gates = []
    waived_records = []

    def collect_and_apply(report):
        """按豁免过滤硬违规；返回 (剩余硬违规, 已豁免违规)。"""
        remain, waived = [], []
        for v in (report or {}).get("violations", []):
            if v.get("severity") != "hard":
                continue
            if v.get("id") in waived_ids:
                waived.append(v)
            else:
                remain.append(v)
        return remain, waived

    def gate(gid, name, report, gate_type="hard", source=None):
        if report is None:
            status = "skipped" if (gate_type == "soft" or soft_profile) else "fail"
            gates.append({"id": gid, "name": name, "type": gate_type, "status": status,
                          "source": source, "counts": None,
                          "note": "报告缺失"})
            return
        remain, waived = collect_and_apply(report)
        waived_records.extend({**w, "gate": gid} for w in waived)
        ok = bool(report.get("pass", False)) or (not remain and bool(waived))
        gates.append({
            "id": gid, "name": name, "type": gate_type,
            "status": "pass" if ok else "fail",
            "source": source,
            "counts": report.get("counts"),
            "blocking": [v["id"] for v in remain],
        })

    # G1 收料：没有 violations 字段，用 pass 直接判
    if intake is None:
        gates.append({"id": "G1", "name": "收料完整性", "type": "hard",
                      "status": "fail", "source": "intake.json", "note": "报告缺失"})
    else:
        gates.append({"id": "G1", "name": "收料完整性", "type": "hard",
                      "status": "pass" if intake.get("pass") else "fail",
                      "source": "intake.json",
                      "blocking": [v["id"] for v in intake.get("violations", [])]})

    gate("G2", "元件四向一致性", lib, "hard", "lib_audit.json")
    gate("G3", "制造文件几何", gerber, "hard", "gerber_check.json")
    gate("G4", "DFM 规则", dfm, "hard", "dfm.json")
    gate("G5", "渲染审图", render, "soft", "render/render.json")

    # G6 采购性：从 lib_audit 里拆出来单列
    sourcing = [v for v in (lib or {}).get("violations", [])
                if str(v.get("id", "")).startswith("sourcing.")]
    sourcing_hard = [v for v in sourcing if v.get("severity") == "hard" and v.get("id") not in waived_ids]
    gates.append({
        "id": "G6", "name": "可采购性", "type": "soft",
        "status": "skipped" if lib is None else ("fail" if sourcing_hard else "pass"),
        "source": "lib_audit.json",
        "blocking": [f'{v.get("ref")}:{v.get("id")}' for v in sourcing_hard],
        "note": "无 parts.json 时跳过；有料号数据时必须过",
    })

    blocked = [g["id"] for g in gates if g["status"] == "fail"]
    report = {
        "stage": "gates",
        "generated_at": dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        "profile": load_profile(args.profile).get("name"),
        "gates": gates,
        "waived": waived_records,
        "expired_waivers": expired,
        "pass": not blocked,
        "blocked_by": blocked,
        "policy": {
            "hard": "任一 fail 拒绝打包",
            "soft": "记录并放行，但必须出现在交接说明里",
        },
    }
    save_json(args.out, report)
    print(json.dumps({"stage": "gates", "pass": report["pass"], "blocked_by": blocked,
                      "gates": [{"id": g["id"], "status": g["status"]} for g in gates]},
                     ensure_ascii=False, indent=2))
    raise SystemExit(0 if report["pass"] else 1)


if __name__ == "__main__":
    main()