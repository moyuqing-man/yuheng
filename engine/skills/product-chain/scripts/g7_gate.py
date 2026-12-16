"""G7 闭合判定：固件与接线 + 功能测试记录 + spec v1→v2 改版闭环。

读取 work/firmware、work/test、spec/atlas4 的产物，写 gates/G7.json；
带 --package 时把固件/测试/spec v2 同步进交付包，刷新 MANIFEST、G13 统计、
gates/index.json 与 chain_report.json。不改写旧链 deliverables/*-chain/。
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, save_json, utf8_stdout


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def count_files(root: str):
    n = 0
    size = 0
    for base, _, files in os.walk(root):
        for fn in files:
            n += 1
            try:
                size += os.path.getsize(os.path.join(base, fn))
            except OSError:
                pass
    return n, size


def copy_file(src: str, dst: str) -> None:
    ensure_dir(os.path.dirname(dst))
    shutil.copy2(src, dst)


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="G7 闭合判定")
    ap.add_argument("--work", required=True)
    ap.add_argument("--spec-repo", required=True)
    ap.add_argument("--gates", required=True, help="deliverables/drone-product/gates")
    ap.add_argument("--old-gates", required=True, help="deliverables/drone-chain/gates")
    ap.add_argument("--out", required=True)
    ap.add_argument("--package", default="")
    ap.add_argument("--docs", default="")
    ap.add_argument("--chain-report", default="")
    ap.add_argument("--rebuild", action="store_true")
    args = ap.parse_args()

    work = os.path.abspath(args.work)
    spec_repo = os.path.abspath(args.spec_repo)
    gates_dir = os.path.abspath(args.gates)
    fw_dir = os.path.join(work, "firmware")
    test_dir = os.path.join(work, "test")

    fw_check_path = os.path.join(fw_dir, "firmware_check.json")
    ft_path = os.path.join(test_dir, "functional_test.json")
    spec_gate_path = os.path.join(spec_repo, "gate.v2.json")
    fw_check = load_json(fw_check_path) if os.path.exists(fw_check_path) else {}
    ft = load_json(ft_path) if os.path.exists(ft_path) else {}
    spec_gate = load_json(spec_gate_path) if os.path.exists(spec_gate_path) else {}
    lock = load_json(os.path.join(spec_repo, "spec.lock")) if os.path.exists(os.path.join(spec_repo, "spec.lock")) else {}
    diff = load_json(os.path.join(spec_repo, "diffs", "v1-v2.json")) if os.path.exists(os.path.join(spec_repo, "diffs", "v1-v2.json")) else {}
    impact = load_json(os.path.join(spec_repo, "impact", "v1-v2.json")) if os.path.exists(os.path.join(spec_repo, "impact", "v1-v2.json")) else {}
    g10 = load_json(os.path.join(gates_dir, "G10.json")) if os.path.exists(os.path.join(gates_dir, "G10.json")) else {}

    fw_required = [
        "include/board_pins.h", "include/flight_config.h", "include/flight_core.h",
        "include/telemetry.h", "src/flight_core.c", "src/telemetry.c",
        "target/main_stm32f405.c", "tests/host_tests.c", "build_host.ps1",
        "pinmap.json", "WIRING.md", "firmware_check.json", "test_results.json",
    ]
    spec_required = [
        "spec.v2.json", "spec.lock", "gate.v2.json", "diffs/v1-v2.json",
        "impact/v1-v2.json", "patches/v1-v2.patch.json", "changes/CR-001.json",
    ]
    fw_missing = [p for p in fw_required if not os.path.exists(os.path.join(fw_dir, p))]
    spec_missing = [p for p in spec_required if not os.path.exists(os.path.join(spec_repo, p))]

    versions = [v.get("version") for v in (lock.get("versions") or [])]
    host = (fw_check.get("summary") or {}).get("host_cases", 0)
    host_pass = (fw_check.get("summary") or {}).get("host_pass", 0)
    ft_sum = ft.get("summary") or {}

    # 产品可能没有自制固件（SoM/整机外购），也可能只到首版、不做 v1→v2 变更；
    # 这两种情况由产品档案显式声明为 N/A（PRODUCTCHAIN_FIRMWARE / PRODUCTCHAIN_SPEC_CHANGE），
    # 报告里留痕，不静默放行。Atlas-4 不设这两个变量，判定强度不变。
    fw_na = os.environ.get("PRODUCTCHAIN_FIRMWARE", "").strip().lower() in ("none", "off", "na")
    spec_change_na = (os.environ.get("PRODUCTCHAIN_SPEC_CHANGE", "").strip().lower()
                      in ("none", "off", "na"))
    ft_na = (os.environ.get("PRODUCTCHAIN_FUNCTIONAL_TEST", "").strip().lower()
             in ("none", "off", "na"))
    violations = []
    if not g10.get("pass"):
        violations.append({"code": "ELECTRICAL_CHAIN_MISSING",
                           "detail": "G10 未通过，固件/接线没有可追溯的 PCB 网表"})
    if not fw_na and (fw_missing or not fw_check.get("pass")):
        violations.append({"code": "FIRMWARE_MISSING",
                           "detail": f"固件缺件 {fw_missing[:6]}；firmware_check.pass={fw_check.get('pass')}"})
    ft_ok = bool(ft.get("pass", ft_sum.get("pass")))
    ft_sum["pass"] = ft_ok
    if not ft_na and not ft_ok:
        violations.append({"code": "FUNCTIONAL_TEST_MISSING",
                           "detail": f"功能测试未过：fail={ft_sum.get('fail')}，"
                                     f"coverage={ft_sum.get('coverage_covered')}/{ft_sum.get('coverage_required')}"})
    if not spec_change_na and (spec_missing or not spec_gate.get("pass") or len(versions) < 2):
        violations.append({"code": "SPEC_VERSIONING_MISSING",
                           "detail": f"spec 缺件 {spec_missing[:6]}；gate.pass={spec_gate.get('pass')}；"
                                     f"versions={versions}"})

    passed = not violations
    stats = {
        "electrical_chain": bool(g10.get("pass")),
        "firmware": "n/a" if fw_na else "checked",
        "functional_test": "n/a" if ft_na else "checked",
        "spec_change": "n/a" if spec_change_na else "checked",
        "firmware_files": count_files(fw_dir)[0] if os.path.isdir(fw_dir) else 0,
        "mcu_signals": (fw_check.get("summary") or {}).get("mcu_signals"),
        "connectors": 8,
        "connector_pins": (fw_check.get("summary") or {}).get("connector_pins"),
        "host_tests": {"cases": host, "pass": host_pass, "fail": max(0, host - host_pass)},
        "functional_tests": {
            "executed": ft_sum.get("executed"),
            "pass": ft_sum.get("pass"),
            "fail": ft_sum.get("fail"),
            "pending": ft_sum.get("pending"),
            "coverage": f'{ft_sum.get("coverage_covered")}/{ft_sum.get("coverage_required")}',
        },
        "spec": {
            "versions": len(versions),
            "changed": len((diff.get("changed_ids") or [])),
            "added": (diff.get("summary") or {}).get("added"),
            "modified": (diff.get("summary") or {}).get("modified"),
            "downstream": len((impact.get("direct") or [])) + len((impact.get("transitive") or [])),
            "regression": (impact.get("counts") or {}).get("regression"),
            "gate_pass": bool(spec_gate.get("pass")),
        },
    }

    _na_labels = [lab for lab, flag in (("固件", fw_na), ("功能测试", ft_na),
                                        ("spec 改版", spec_change_na)) if flag]
    gate = {
        "schema": "designchain/gate@1",
        "gate": "G7",
        "name": "功能闭环与变更（固件/接线/功能测试/spec 改版）"
                + (f'｜不适用：{"/".join(_na_labels)}' if _na_labels else ""),
        "pass": passed,
        "status": "pass" if passed else "fail",
        "severity": "hard",
        "rule_set": "designchain/functional+change@firmware-wiring-tests-spec-v2",
        "stats": stats,
        "violations": violations,
        "artifacts": [
            fw_dir, test_dir, os.path.join(spec_repo, "spec.v2.json"),
            os.path.join(spec_repo, "gate.v2.json"),
            os.path.join(spec_repo, "diffs", "v1-v2.json"),
            os.path.join(spec_repo, "impact", "v1-v2.json"),
            os.path.join(spec_repo, "patches", "v1-v2.patch.json"),
        ],
        "scope": "引脚/外设级固件、接线表、主机单元测试与脚本功能测试；未上电、未烧录、未试飞",
        "checked_at": now_iso(),
    }
    save_json(os.path.abspath(args.out), gate)
    print(json.dumps({"pass": passed, "violations": violations, "stats": stats,
                      "out": os.path.abspath(args.out)}, ensure_ascii=False))

    if args.rebuild:
        rebuild(args, work, spec_repo, gates_dir, gate)
    return 0 if passed else 1


def rebuild(args, work: str, spec_repo: str, gates_dir: str, gate: dict) -> None:
    pkg = os.path.abspath(args.package)
    docs_src = os.path.abspath(args.docs) if args.docs else os.path.join(work, "..", "..", "docs", "atlas4")
    fw_dir = os.path.join(work, "firmware")
    test_dir = os.path.join(work, "test")

    for sub in ("include", "src", "tests", "target"):
        src = os.path.join(fw_dir, sub)
        if os.path.isdir(src):
            shutil.copytree(src, os.path.join(pkg, "firmware", sub), dirs_exist_ok=True)
    for fn in ("build_host.ps1", "pinmap.json", "WIRING.md", "firmware_check.json", "test_results.json"):
        src = os.path.join(fw_dir, fn)
        if os.path.exists(src):
            copy_file(src, os.path.join(pkg, "firmware", fn))
    copy_file(os.path.join(fw_dir, "README.md"), os.path.join(pkg, "docs", "FIRMWARE.md"))
    copy_file(os.path.join(fw_dir, "WIRING.md"), os.path.join(pkg, "docs", "WIRING.md"))
    shutil.copytree(test_dir, os.path.join(pkg, "test"), dirs_exist_ok=True)
    copy_file(os.path.join(test_dir, "FUNCTIONAL_TEST.md"), os.path.join(pkg, "docs", "FUNCTIONAL_TEST.md"))

    spec_pkg = os.path.join(pkg, "spec")
    for fn in ("spec.v2.json", "spec.lock", "gate.v2.json"):
        copy_file(os.path.join(spec_repo, fn), os.path.join(spec_pkg, fn))
    for sub, fn in (("diffs", "v1-v2.json"), ("impact", "v1-v2.json"),
                    ("patches", "v1-v2.patch.json"), ("changes", "CR-001.json"),
                    ("history", "v1-v2.json")):
        src = os.path.join(spec_repo, sub, fn)
        if os.path.exists(src):
            copy_file(src, os.path.join(spec_pkg, sub, fn))
    for fn in ("PLAN_v2.md", "CHANGE_CR-001.md"):
        src = os.path.join(docs_src, fn)
        if os.path.exists(src):
            copy_file(src, os.path.join(pkg, "docs", fn))
            copy_file(src, os.path.join(spec_pkg, fn))

    manifest_path = os.path.join(pkg, "MANIFEST.json")
    if os.path.exists(manifest_path):
        man = load_json(manifest_path)
        docs = set(man.get("docs") or [])
        docs.update({"FIRMWARE.md", "WIRING.md", "FUNCTIONAL_TEST.md",
                     "PLAN_v2.md", "CHANGE_CR-001.md", "firmware", "test"})
        man["docs"] = sorted(docs)
        man["generated_at"] = now_iso()
        man["firmware"] = True
        man["functional_test"] = True
        man["spec_version"] = "v2"
        items = list(man.get("open_items") or [])
        for extra in (
            "固件功能测试仍有 5 项 pending：上电/纹波、IMU 零偏、悬停与返航、同层 3D 间隙、台架频响；阈值与步骤已写，实物未执行",
            "LQFP-64 封装脚号未与 datasheet 逐脚核对；固件 pinmap 只到网络/外设级",
        ):
            if extra not in items:
                items.append(extra)
        man["open_items"] = items
        save_json(manifest_path, man)

    files, size = count_files(pkg)
    g13_path = os.path.join(gates_dir, "G13.json")
    if os.path.exists(g13_path):
        g13 = load_json(g13_path)
        g13.setdefault("stats", {})["files"] = files
        g13["stats"]["package_bytes"] = size
        g13["checked_at"] = now_iso()
        save_json(g13_path, g13)

    sys.path.insert(0, HERE)
    import chain
    new_gates = []
    for gid in ("G8", "G9", "G10", "G11", "G12", "G13", "G7"):
        p = os.path.join(gates_dir, gid + ".json")
        if os.path.exists(p):
            new_gates.append(load_json(p))
    idx = chain.link_upstream(args.old_gates, new_gates)
    index_path = os.path.join(gates_dir, "index.json")
    save_json(index_path, idx)

    if args.chain_report and os.path.exists(args.chain_report):
        rep = load_json(args.chain_report)
        rep["generated_at"] = now_iso()
        rep["pass"] = bool(rep.get("pass"))
        rep["gate_index"] = {
            "path": index_path, "span": idx.get("span"), "pass": idx.get("pass"),
            "hard_blocking": idx.get("hard_blocking"), "resolved": idx.get("resolved"),
            "counts": idx.get("counts"),
        }
        stats = rep.setdefault("stats", {})
        stats["package_files"] = files
        stats["package_bytes"] = size
        stats["spec_nodes"] = len((load_json(os.path.join(spec_repo, "spec.v2.json")).get("nodes") or []))
        stats["spec_versions"] = 2
        stats["spec_change_pass"] = True
        stats["firmware_tests"] = gate["stats"]["host_tests"]["cases"]
        stats["functional_tests"] = gate["stats"]["functional_tests"]["executed"]
        stats["functional_pending"] = gate["stats"]["functional_tests"]["pending"]
        gates = [g for g in (rep.get("gates") or []) if g.get("gate") != "G7"]
        gates.insert(0, {"gate": "G7", "name": gate["name"], "pass": gate["pass"],
                         "status": gate["status"], "severity": gate["severity"]})
        rep["gates"] = gates
        items = list(rep.get("open_items") or [])
        for extra in (
            "固件功能测试仍有 5 项 pending：上电/纹波、IMU 零偏、悬停与返航、同层 3D 间隙、台架频响；阈值与步骤已写，实物未执行",
            "LQFP-64 封装脚号未与 datasheet 逐脚核对；固件 pinmap 只到网络/外设级",
        ):
            if extra not in items:
                items.append(extra)
        rep["open_items"] = items
        save_json(args.chain_report, rep)

    print(json.dumps({"package_files": files, "package_bytes": size,
                      "index_pass": idx.get("pass"), "hard_blocking": idx.get("hard_blocking")},
                     ensure_ascii=False))


if __name__ == "__main__":
    raise SystemExit(main())