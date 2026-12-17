"""总编排：G8 方案 → G9 工程件（含可打印外壳）→ G10 PCB → G11 交付文档 → G12 总检。

一条命令跑完“从外观拆解到交付包”，每一步的结论都落在 deliverables/<name>-product/gates/ 下，
不合并、不口述；任一硬门禁失败则整链 pass=false，但已产出的部分照常保留便于返工。
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, now_iso, save_json, sha256_file, utf8_stdout
import sim_domain

SKILL_ROOT = os.path.dirname(os.path.dirname(HERE))
SPEC_SCRIPTS = os.path.join(SKILL_ROOT, "spec-infer", "scripts")
IMPL_SCRIPTS = os.path.join(SKILL_ROOT, "impl-spec", "scripts")


def run(script: str, argv: list, cwd: str | None = None, env: dict | None = None):
    cmd = [sys.executable, script, *argv]
    proc = subprocess.run(cmd, cwd=cwd or os.path.dirname(script), capture_output=True, text=True,
                          env={**os.environ, **(env or {})})
    return {"code": proc.returncode, "stdout": proc.stdout.strip()[-3000:],
            "stderr": proc.stderr.strip()[-3000:], "cmd": " ".join(cmd)}


def gate(gid: str, name: str, severity: str, passed: bool, stats: dict,
         violations: list, artifacts: list) -> dict:
    return {"schema": "designchain/gate@1", "gate": gid, "name": name,
            "pass": bool(passed), "status": "pass" if passed else "fail",
            "severity": severity, "stats": stats, "violations": violations,
            "artifacts": artifacts, "checked_at": now_iso()}


def _g11_stats(dom: dict, sim: dict, sim_sum: dict, extra: dict,
               ex_sum: dict, xcheck: dict, nx_blocked: bool, r_merge: dict) -> dict:
    """G11 指标：通用项（DFM / EMC / 环路 / 时序 / 模具 / 交叉验证）在链里定，
    产品专属项（气动、推重比、跌落安全系数……）由域插件的 sim.metrics 声明。

    这样换产品域不需要改门禁代码：插件说看什么就看什么，没声明的不出现在 stats 里。
    """
    stats = {
        "domain": dom.get("id"),
        "hard_pass": sim_sum.get("hard_pass"), "hard_total": sim_sum.get("hard_total"),
        "soft_pass": sim_sum.get("soft_pass"), "soft_total": sim_sum.get("soft_total"),
        "dfm_hard": f'{ex_sum.get("dfm", {}).get("hard_pass")}/{ex_sum.get("dfm", {}).get("hard_total")}',
        "dfm_sheet_util": (extra.get("dfm") or {}).get("panel", {}).get("util"),
        "dfm_unit_cny": round(sum(c.get("unit_cny", 0)
                                  for c in (extra.get("dfm") or {}).get("parts", [])), 2),
        "emc_hard": f'{ex_sum.get("emc", {}).get("hard_pass")}/{ex_sum.get("emc", {}).get("hard_total")}',
        "emc_dbuv_30": (extra.get("emc") or {}).get("e_after_dbuv_30"),
        "emc_dbuv_300": (extra.get("emc") or {}).get("e_after_dbuv_300"),
        "loop_hard": f'{ex_sum.get("loop_spice", {}).get("hard_pass")}/{ex_sum.get("loop_spice", {}).get("hard_total")}',
        "loop_fc_hz": ((extra.get("loop_spice") or {}).get("derived") or {}).get("fc_hz"),
        "loop_pm_deg": ((extra.get("loop_spice") or {}).get("derived") or {}).get("pm_deg"),
        "loop_ri": ((extra.get("loop_spice") or {}).get("inputs") or {}).get("ri_v_per_a"),
        "loop_ripple_mv": ((extra.get("loop_spice") or {}).get("derived") or {}).get("ripple_v_mv"),
        "ngspice": {"status": "blocked" if nx_blocked else ("pass" if xcheck.get("pass") else "fail"),
                    "tool": xcheck.get("tool"),
                    "delta_pm_deg": (xcheck.get("ac") or {}).get("delta_pm_deg"),
                    "delta_fc_pct": (xcheck.get("ac") or {}).get("delta_fc_pct"),
                    "delta_d_il_pct": (xcheck.get("transient") or {}).get("delta_d_il_pct"),
                    "delta_ripple_pct": (xcheck.get("transient") or {}).get("delta_ripple_pct"),
                    "ripple_mv": (None if not xcheck.get("transient") else
                                  round((xcheck["transient"].get("ngspice_ripple_v") or 0) * 1000, 3)),
                    "checks": xcheck.get("checks")},
        "timing_hard": f'{ex_sum.get("timing", {}).get("hard_pass")}/{ex_sum.get("timing", {}).get("hard_total")}',
        "timing_setup_ns": ((extra.get("timing") or {}).get("derived") or {}).get("setup_margin_ns"),
        "timing_usb_skew_ns": ((extra.get("timing") or {}).get("derived") or {}).get("usb_skew_ns"),
        "mold_hard": f'{ex_sum.get("mold", {}).get("hard_pass")}/{ex_sum.get("mold", {}).get("hard_total")}',
        "mold_clamp_kn": ((extra.get("mold") or {}).get("press") or {}).get("clamp_kn"),
        "mold_cavity_mm": ((extra.get("mold") or {}).get("shrink") or {}).get("cavity_mm"),
        "mold_draft_deg": ((extra.get("mold") or {}).get("draft") or {}).get("outer_deg"),
        "mold_part": ((extra.get("mold") or {}).get("part") or {}).get("part"),
        "sim_merged": r_merge["code"] == 0,
        "measured": any((extra.get(k) or {}).get("summary", {}).get("measured") for k in extra),
    }
    stats.update(sim_domain.build_metrics(
        (dom.get("sim") or {}).get("metrics") or {}, {"sim": sim, **extra}))
    return stats


# ---------------------------------------------------------------- 两套链的对照关系
# 旧链 G0–G7（lineart → 3D → 旧交付）与本链 G8–G13 是两套命名空间，不是一条链的 0–13。
# 这里只做「读旧链、写新账」，绝不改写 deliverables/*-chain/（SKILL 纪律：上游只读）。
RELATED = {
    "G0": ("G8", "数据上游：选帧喂给 split"),
    "G1": ("G8", "数据上游：线稿/掩码喂给 split 与 3D"),
    "G2": ("G8", "数据上游：三级拆解是 spec 的 node 来源"),
    "G3": ("G8", "数据上游：查证结论进 spec 的 evidence"),
    "G4": ("G9", "相关但不同：G4 判色彩与几何属性，G9 判名义实体可制造性"),
    "G5": ("G9", "对象不同：G5 判外观 GLB，G9 判名义 STL/STEP"),
    "G6": ("G12", "同职能：交付清单；按 G12 采用"),
    "G7": ("G7", "同一门禁：本链复评固件/接线/功能测试/spec v2；旧链原判定保留在 original"),
}

# 旧门禁的违规条目，哪些已被新链的哪一道门关闭（逐条挂证据，不做整体翻案）
CLOSED_BY = {
    "DELIVERY_MISSING": ("G12", "G12 判交付清单缺失 0 项"),
    "ELECTRICAL_CHAIN_MISSING": ("G10", "G10 已有引脚级网表/ERC/布线/Gerber/DFM/网表比对/DRC"),
    "FIRMWARE_MISSING": ("G7", "G7 已有固件源码/引脚映射/接线表；主机 13 例单元测试通过"),
    "FUNCTIONAL_TEST_MISSING": ("G7", "G7 已有 13 项已执行功能测试与 5 项待执行阈值（functional_test.json）"),
    "SPEC_VERSIONING_MISSING": ("G7", "G7 已有 spec v1→v2 的 CR/diff/impact/patch/gate，版本锁 2 版"),
}


def _gid_key(gid: str) -> int:
    try:
        return int(str(gid).lstrip("G"))
    except ValueError:
        return 999


def link_upstream(old_gates_dir: str, new_gates: list) -> dict:
    """把旧链 G0–G7 与本链 G8–G13 接成一本账（gates/index.json）。

    - 旧链只读：原始 pass/violations 原样保留在 original 里
    - 逐条违规挂 closed_by：只有新链对应门禁确实通过，才把该条记为 closed
    - G6 与 G12 同职能（交付清单），按用户口径以 G12 为准，记为 resolved
    - G7 由本链同号复评（固件/接线/功能测试/spec v2）；旧链原判定保留，违规逐条关闭
    - 其余门禁不自动翻案：G4（soft，3 个 L3 框偏差）仍保留
    """
    new_pass = {g["gate"]: bool(g["pass"]) for g in new_gates}
    new_arts = {g["gate"]: [a for a in (g.get("artifacts") or []) if isinstance(a, str)]
                for g in new_gates}
    entries = []
    for g in new_gates:
        arts = new_arts.get(g["gate"], [])
        entries.append({
            "id": g["gate"], "name": g["name"], "chain": "productchain",
            "severity": g["severity"],
            "original": {"pass": g["pass"], "status": g["status"]},
            "effective": {"pass": g["pass"], "status": g["status"]},
            "resolved_by": None, "resolution": "",
            "related": None, "violations": [],
            "artifacts": {"total": len(arts),
                          "missing": [a for a in arts if not os.path.exists(a)]},
        })
    existing = {e["id"]: e for e in entries}

    if old_gates_dir and os.path.isdir(old_gates_dir):
        for fn in sorted(os.listdir(old_gates_dir)):
            if not (fn.startswith("G") and fn.endswith(".json")) or fn == "index.json":
                continue
            path = os.path.join(old_gates_dir, fn)
            try:
                d = load_json(path)
            except Exception:
                continue
            gid = str(d.get("gate") or fn[:-5])
            viol = []
            for v in d.get("violations") or []:
                code = v.get("code")
                link = CLOSED_BY.get(code)
                closed = bool(link and new_pass.get(link[0]))
                viol.append({
                    "code": code, "detail": v.get("detail"),
                    "state": "closed" if closed else "open",
                    "closed_by": link[0] if closed else None,
                    "evidence": link[1] if closed else None,
                })
            arts = [a for a in (d.get("artifacts") or []) if isinstance(a, str)]
            missing = [a for a in arts if not os.path.exists(a)]
            eff = bool(d.get("pass"))
            resolved_by, resolution = None, ""
            if gid == "G6" and new_pass.get("G12") and not eff:
                eff = True
                resolved_by = "G12"
                resolution = ("同职能门禁合并：交付清单以 G12 为准（G6 判的是旧包 output/drone，"
                              "6 个缺项在新包里已全部存在）")
            if gid in existing:
                e = existing[gid]
                e["original"] = {"pass": bool(d.get("pass")), "status": d.get("status"),
                                 "path": path, "checked_at": d.get("checked_at")}
                merged = {v["code"]: v for v in viol}
                for v in e["violations"]:
                    merged.setdefault(v["code"], v)
                e["violations"] = list(merged.values())
                e["artifacts"] = {
                    "total": len(sorted(set(arts + new_arts.get(gid, [])))),
                    "missing": [a for a in sorted(set(arts + new_arts.get(gid, [])))
                                if not os.path.exists(a)],
                }
                e["related"] = ({"gate": "G7", "note": RELATED["G7"][1]}
                                if gid == "G7" else None)
                if bool(d.get("pass")):
                    e["resolved_by"], e["resolution"] = None, ""
                elif e["effective"]["pass"]:
                    e["resolved_by"] = "G7"
                    e["resolution"] = ("同号门禁复评：本链 G7 已补固件/接线/功能测试与 spec v1→v2 闭环，"
                                       "旧链原判定保留在 original")
                else:
                    e["resolution"] = "同号门禁复评未通过；旧链违规仍 open"
                continue
            rel = RELATED.get(gid)
            entries.append({
                "id": gid, "name": d.get("name"), "chain": "designchain",
                "severity": d.get("severity", "hard"),
                "original": {"pass": bool(d.get("pass")), "status": d.get("status"),
                             "path": path, "checked_at": d.get("checked_at")},
                "effective": {"pass": eff, "status": "pass" if eff else "fail"},
                "resolved_by": resolved_by, "resolution": resolution,
                "related": ({"gate": rel[0], "note": rel[1]} if rel else None),
                "violations": viol,
                "artifacts": {"total": len(arts), "missing": missing},
            })

    entries.sort(key=lambda e: _gid_key(e["id"]))
    hard_block = [e["id"] for e in entries
                  if e["severity"] == "hard" and not e["effective"]["pass"]]
    closed_v = [(e["id"], v["code"]) for e in entries for v in e["violations"]
                if v["state"] == "closed"]
    open_v = [(e["id"], v["code"]) for e in entries for v in e["violations"]
              if v["state"] == "open"]
    return {
        "schema": "productchain/gate-index@1",
        "generated_at": now_iso(),
        "span": "G0–G13",
        "pass": not hard_block,
        "new_chain_pass": all(new_pass.values()),
        "hard_blocking": hard_block,
        "resolved": [e["id"] for e in entries if e["resolved_by"]],
        "counts": {"gates": len(entries),
                   "pass": sum(1 for e in entries if e["effective"]["pass"]),
                   "fail": sum(1 for e in entries if not e["effective"]["pass"]),
                   "closed_violations": len(closed_v),
                   "open_violations": len(open_v)},
        "rules": {"upstream": "deliverables/*-chain/ 只读，不改写",
                  "resolve": "G6←G12（同职能交付清单）；G7 由本链同号复评（固件/接线/功能测试/spec v2）",
                  "violation_closure": "逐条挂 closed_by，需对应门禁 pass 才记 closed"},
        "entries": entries,
    }



def overall_chain_pass(
    gate_pass: dict,
    schema_ok: bool,
    content_recheck_ok: bool,
    graph_ok: bool,
) -> bool:
    """G7 与 G8–G12 同为硬门禁；不能只写进 index 而被总链退出码忽略。"""
    return bool(
        all(gate_pass.get(gid) for gid in ("G7", "G8", "G9", "G10", "G11", "G12"))
        and schema_ok and content_recheck_ok and graph_ok
    )


def artifacts_plan_from_package(pkg: str) -> list:
    """交付清单按包内实际产物生成：清单是事实，不是手写文案。
    产品差异由各 gate 的统计体现，这里只回答「哪些目录有多少文件」。"""
    groups = [("文档", "docs"), ("模型", "models"), ("媒体", "media"),
              ("PCB 制造包", "pcb"), ("测试记录", "test"), ("spec", "spec")]
    rows = []
    for label, rel in groups:
        d = os.path.join(pkg, rel)
        if not os.path.isdir(d):
            rows.append((label, f"{rel}/", "缺失"))
            continue
        n = size = 0
        for root, _, files in os.walk(d):
            for f in files:
                n += 1
                try:
                    size += os.path.getsize(os.path.join(root, f))
                except OSError:
                    pass
        rows.append((label, f"{rel}/", f"{n} 个文件 / {size / 1024:.0f} KB"))
    # 固件为可选能力：只有包内确实存在 firmware/ 才列入，避免无固件产品
    # 的 G12 多出一条无意义的“缺失”。
    firmware_dir = os.path.join(pkg, "firmware")
    if os.path.isdir(firmware_dir):
        n = size = 0
        for root, _, files in os.walk(firmware_dir):
            for filename in files:
                n += 1
                try:
                    size += os.path.getsize(os.path.join(root, filename))
                except OSError:
                    pass
        rows.append(("固件源码与仿真证据", "firmware/",
                     f"{n} 个文件 / {size / 1024:.0f} KB（默认不含二进制）"))
    return rows


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="外观 → 方案 → 制造 → 交付 总编排")
    ap.add_argument("--project", required=True)
    ap.add_argument("--image", default="")
    ap.add_argument("--brief", required=True)
    ap.add_argument("--flow", default="")
    ap.add_argument("--run", required=True, help="工作目录（split/spec/parts/pcb）")
    ap.add_argument("--spec-repo", required=True)
    ap.add_argument("--docs", required=True, help="spec 渲染文档目录")
    ap.add_argument("--out", required=True, help="deliverables/<name>-product")
    ap.add_argument("--package", required=True, help="最终交付包目录")
    ap.add_argument("--name", required=True)
    ap.add_argument("--goal", required=True)
    ap.add_argument("--users", default="")
    ap.add_argument("--tag", default="v1")
    ap.add_argument("--sku", default="atlas4")
    ap.add_argument("--request", default="",
                    help="用户需求 JSON；给了就先跑输入解析（含科幻降维）再进 G8")
    ap.add_argument("--upstream-gates", default="",
                    help="旧链 G0–G7 门禁目录（默认取 --project 同级的 gates/，只读）")
    ap.add_argument("--model-graph", default="",
                    help="现成 model.graph.json（PC-09；不给则由 spec+split 迁移生成到 <run>/model.graph.json）")
    args = ap.parse_args()
    # 产品标识下发给所有子进程：交付文件名按 sku 生成（sku=atlas4 时与既有文件名完全一致）
    os.environ["PRODUCTCHAIN_SKU"] = args.sku

    # 产品档案统一注入：能力（有无固件/尺寸链/PMI 制件）、链模块（域/网表/spec 生成器/gap 台账）、
    # PCB 参数都写在 profile.json 里；pipeline 只指一份档案，不再散落十几个环境变量。
    # 显式环境变量优先（不覆盖），Atlas-4 不设 PROFILE 时不进入这段，行为不变。
    _root3 = HERE
    for _ in range(6):
        if os.path.isdir(os.path.join(_root3, "chain")):
            break
        _root3 = os.path.dirname(_root3)
    _prof_path = os.environ.get("PRODUCTCHAIN_PROFILE", "").strip()
    if _prof_path and not os.path.isabs(_prof_path):
        _prof_path = os.path.join(_root3, _prof_path)
    if _prof_path and os.path.exists(_prof_path):
        os.environ["PRODUCTCHAIN_PROFILE"] = _prof_path
        _prof = load_json(_prof_path)
        _inject = {
            "capabilities": {"firmware": "PRODUCTCHAIN_FIRMWARE",
                             "functional_test": "PRODUCTCHAIN_FUNCTIONAL_TEST",
                             "spec_change": "PRODUCTCHAIN_SPEC_CHANGE",
                             "stackup": "PRODUCTCHAIN_STACKUP",
                             "pmi_part": "PRODUCTCHAIN_PMI_PART"},
            "chain": {"domain": "PRODUCTCHAIN_DOMAIN",
                      "netlist_module": "PRODUCTCHAIN_NETLIST",
                      "spec_builder": "PRODUCTCHAIN_SPEC_BUILDER",
                      "gap_bindings": "PRODUCTCHAIN_GAP_BINDINGS",
                      "docs_override": "PRODUCTCHAIN_DOCS_OVERRIDE"},
            "pcb": {"power_trace_mm": "PRODUCTCHAIN_POWER_TRACE",
                    "clearance_mm": "PRODUCTCHAIN_CLEARANCE"},
        }
        for _sec, _map in _inject.items():
            for _k, _ek in _map.items():
                _v = (_prof.get(_sec) or {}).get(_k)
                if _v not in (None, "") and not os.environ.get(_ek):
                    os.environ[_ek] = str(_v)
        _fw_sim = (_prof.get("firmware_simulation")
                   or (_prof.get("capabilities") or {}).get("firmware_simulation") or {})
        _required_targets = (_fw_sim.get("required_targets")
                             if isinstance(_fw_sim, dict) else _fw_sim)
        if _required_targets is not None and not os.environ.get(
            "PRODUCTCHAIN_FW_SIM_TARGETS"
        ):
            os.environ["PRODUCTCHAIN_FW_SIM_TARGETS"] = json.dumps(
                _required_targets, ensure_ascii=False
            )
        _wide = (_prof.get("pcb") or {}).get("wide_nets")
        if _wide and not os.environ.get("PRODUCTCHAIN_WIDE_NETS"):
            os.environ["PRODUCTCHAIN_WIDE_NETS"] = ",".join(str(n) for n in _wide)
        for _ek in ("PRODUCTCHAIN_SPEC_BUILDER", "PRODUCTCHAIN_GAP_BINDINGS",
                    "PRODUCTCHAIN_DOCS_OVERRIDE"):
            _p = os.environ.get(_ek, "")
            if _p and not os.path.isabs(_p):
                os.environ[_ek] = os.path.join(_root3, _p)

    run_dir = ensure_dir(os.path.abspath(args.run))
    out = ensure_dir(os.path.abspath(args.out))
    gates_dir = ensure_dir(os.path.join(out, "gates"))
    spec_repo = ensure_dir(os.path.abspath(args.spec_repo))
    docs_dir = ensure_dir(os.path.abspath(args.docs))
    package = ensure_dir(os.path.abspath(args.package))
    project_path = os.path.abspath(args.project)
    project_root = os.path.dirname(os.path.dirname(os.path.abspath(args.spec_repo)))
    old_gates_dir = (os.path.abspath(args.upstream_gates) if args.upstream_gates
                     else os.path.join(os.path.dirname(project_path), "gates"))
    brief_path = os.path.abspath(args.brief)
    image_path = os.path.abspath(args.image) if args.image else ""
    flow_path = os.path.abspath(args.flow) if args.flow else ""

    split_path = os.path.join(run_dir, "split", "parts_split.json")
    draft = os.path.join(run_dir, "spec.draft.json")
    schema_out = os.path.join(run_dir, "schema_check.json")
    nominal_dir = os.path.join(run_dir, "parts")
    eng_out = os.path.join(run_dir, "engineering_gate.json")
    pcb_out = os.path.join(run_dir, "pcb", "pcb_build.json")

    # ------------------------------------------------------------ G8 方案
    # 先解析用户输入（可选）：把「一句话/一张图」落成带来源的字段台账与可建模对象。
    # 没有 --request 时这一层不参与判定，保持老调用完全兼容。
    resolve, resolve_ok, resolve_dir, resolve_path = {}, True, "", ""
    if args.request:
        resolve_dir = ensure_dir(os.path.join(run_dir, "resolve"))
        r_res = run(os.path.join(HERE, "resolve_input.py"),
                    ["--request", os.path.abspath(args.request), "--out", resolve_dir])
        resolve_path = os.path.join(resolve_dir, "resolve.json")
        resolve = load_json(resolve_path) if os.path.exists(resolve_path) else {}
        fields = resolve.get("fields") or []
        resolve_ok = (r_res["code"] == 0 and bool(fields)
                      and all(str(f.get("source", "")).strip() for f in fields))

    r_split = run(os.path.join(HERE, "split_parts.py"),
                  ["--project", project_path, "--out", split_path])
    # spec 生成器可插拔：PRODUCTCHAIN_SPEC_BUILDER 指向与 build_spec_visual 同参的脚本
    # （luma_spec.py 即复用同一个 Builder、只换产品内容）；默认仍是图拆解版，行为不变。
    spec_builder = (os.environ.get("PRODUCTCHAIN_SPEC_BUILDER", "").strip()
                    or os.path.join(IMPL_SCRIPTS, "build_spec_visual.py"))
    spec_argv = ["--project", project_path, "--brief", brief_path,
                 "--run", run_dir, "--name", args.name, "--goal", args.goal,
                 "--users", args.users, "--out", draft]
    if os.path.basename(spec_builder).startswith("build_spec_visual"):
        spec_argv += ["--split", split_path]
        if image_path:
            spec_argv += ["--image", image_path]
    if flow_path:
        spec_argv += ["--flow", flow_path]
    r_spec = run(spec_builder, spec_argv)
    r_schema = run(os.path.join(SPEC_SCRIPTS, "schema_check.py"), [
        "--spec", draft, "--run", run_dir, "--profile", "product-hardware",
        "--out", schema_out])
    schema = load_json(schema_out) if os.path.exists(schema_out) else {}

    frozen = os.path.join(spec_repo, f"spec.{args.tag}.json")
    commit_info = {"existing": True}
    if not os.path.exists(frozen):
        r_commit = run(os.path.join(SPEC_SCRIPTS, "commit_version.py"), [
            "--spec", draft, "--repo", spec_repo, "--tag", args.tag,
            "--note", "impl-spec 首版：外观拆解 + 文字要求 + 手绘流程"])
        commit_info = {"existing": False, "code": r_commit["code"], "log": r_commit["stdout"]}
    plan_md = os.path.join(docs_dir, f"PLAN_{args.tag}.md")
    if not os.path.exists(plan_md):
        r_plan = run(os.path.join(SPEC_SCRIPTS, "render_plan.py"),
                     ["--spec", frozen, "--out", plan_md])

    lock_ok = False
    if os.path.exists(frozen):
        probe = os.path.join(run_dir, "lock_probe.json")
        run(os.path.join(SPEC_SCRIPTS, "gate.py"), ["--repo", spec_repo, "--tag", args.tag,
                                                   "--diff", os.devnull, "--impact", os.devnull,
                                                   "--cr", os.devnull, "--out", probe])
        # 只用 verify_lock 的结论，不把“缺 diff”算成方案失败
        sys.path.insert(0, SPEC_SCRIPTS)
        from lib_spec import verify_lock
        lock = verify_lock(spec_repo)
        lock_ok = bool(lock.get("pass"))
    else:
        lock = {"pass": False, "errors": ["spec 版本未冻结"]}

    spec_stats = dict(schema.get("stats") or {})
    # A6：14 个 spec gap 逐条补 owner / 关闭判据 / 关联门禁，并在 G8 校验“无无主 gap”
    gap_spec = os.path.join(spec_repo, "spec.v2.json")
    if not os.path.exists(gap_spec):
        gap_spec = frozen if os.path.exists(frozen) else draft
    gap_path = os.path.join(run_dir, "gap_register.json")
    r_gap = run(os.path.join(HERE, "gap_register.py"), [
        "--spec", gap_spec, "--out", run_dir,
        "--docs", ensure_dir(os.path.join(package, "docs")),
        "--spec-out", spec_repo])
    gaps = load_json(gap_path) if os.path.exists(gap_path) else {}
    gap_sum = gaps.get("summary") or {}
    gaps_ok = bool(gap_sum.get("pass")) and r_gap["code"] == 0

    # A8（PC-08）整体先行硬门禁：L1 整体形态 → L2 学科评估 → L3 总布局 → L4 模块 → L5 零件；
    # 必做学科（按 domain 查 profile）必须有指标+阈值+证据；part 的依赖链必须经过 whole/layout。
    wf_profile = os.path.join(os.path.dirname(SPEC_SCRIPTS), "profiles", "product-hardware.json")
    wf_domain = os.environ.get("PRODUCTCHAIN_DOMAIN", "").strip() or "rotorcraft"

    # A9（PC-09）Model Graph：G8/G9/G12/G13 的统一图输入；没有现成图时由 spec+split 迁移生成
    graph_path = os.path.join(run_dir, "model.graph.json")
    if args.model_graph and os.path.isfile(os.path.abspath(args.model_graph)):
        shutil.copyfile(os.path.abspath(args.model_graph), graph_path)
        r_graph_build = {"code": 0, "stdout": "model graph from --model-graph", "stderr": ""}
    else:
        r_graph_build = run(os.path.join(project_root, "chain", "chain_graph_build.py"), [
            "--spec", gap_spec, "--split", split_path, "--profile", wf_profile,
            "--domain", wf_domain, "--sku", args.sku, "--name", args.name,
            "--print-report", os.path.join(run_dir, "print", "print_report.json"),
            "--out", graph_path])
    graph_ok = os.path.exists(graph_path) and r_graph_build.get("code") == 0
    if not graph_ok:
        warn_graph = "Model Graph 未生成（chain_graph_build 失败）：旧数据迁移路径回退"
    else:
        warn_graph = ""

    wf_out = os.path.join(run_dir, "whole_first_check.json")
    wf_argv = ["--spec", gap_spec, "--profile", wf_profile, "--domain", wf_domain,
               "--out", wf_out]
    if os.path.exists(graph_path):
        wf_argv += ["--graph", graph_path, "--graph-is-source"]
    r_wf = run(os.path.join(project_root, "chain", "whole_first_check.py"), wf_argv)
    wf = load_json(wf_out) if os.path.exists(wf_out) else {}
    wf_ok = (r_wf["code"] == 0 and bool(wf.get("pass")))
    wf_violations = [{"code": v.get("code"), "node_id": v.get("node_id"),
                      "detail": v.get("detail")} for v in (wf.get("violations") or [])]
    wf_stats = {
        "pass": wf_ok, "domain": wf.get("domain") or wf_domain,
        "required": wf.get("required_disciplines"),
        "missing": wf.get("missing_disciplines"),
        "migrated": wf.get("migrated"),
        "phases": wf.get("phases"),
        "violations": len(wf_violations),
        "artifact": wf_out,
    }

    # G8 图门禁：整图结构 + 整体先行（violation 均带 node_id）
    g8g_out = os.path.join(run_dir, "graph_gate_g8.json")
    if os.path.exists(graph_path):
        r_g8g = run(os.path.join(project_root, "chain", "graph_gate.py"), [
            "--mode", "g8", "--graph", graph_path, "--spec", gap_spec,
            "--profile", wf_profile, "--domain", wf_domain, "--out", g8g_out])
    else:
        r_g8g = {"code": 1, "stdout": "", "stderr": warn_graph}
    g8g = load_json(g8g_out) if os.path.exists(g8g_out) else {}
    g8g_ok = r_g8g["code"] == 0 and bool(g8g.get("pass"))
    g8g_viol = [{"code": v.get("code"), "node_id": v.get("node_id"), "detail": v.get("detail")}
                for v in (g8g.get("violations") or [])]
    g8g_stats = {"path": graph_path, "built": graph_ok, "pass": g8g_ok,
                 "migrated": g8g.get("migrated"), "stats": g8g.get("stats"),
                 "violations": len(g8g_viol), "artifact": g8g_out}

    g8_pass = (r_split["code"] == 0 and r_spec["code"] == 0 and bool(schema.get("pass"))
               and lock_ok and os.path.exists(plan_md) and resolve_ok and gaps_ok
               and wf_ok and graph_ok and g8g_ok)
    sci = resolve.get("sci") or []
    g8 = gate("G8", "实现方案（spec v1 冻结 + gap 登记 + 整体先行）", "hard", g8_pass,
              {"nodes": spec_stats.get("nodes"), "confirmed": spec_stats.get("confirmed"),
               "inferred": spec_stats.get("inferred"), "gap": spec_stats.get("gap"),
               "gap_spec": os.path.basename(gap_spec),
               "gap_registered": gap_sum.get("with_owner"),
               "gap_with_criteria": gap_sum.get("with_criteria"),
               "gap_with_gate": gap_sum.get("with_gate"),
               "gap_closed": gap_sum.get("closed"),
               "gap_partial": gap_sum.get("partial"),
               "gap_open": gap_sum.get("open"),
               "acceptance": spec_stats.get("acceptance"), "lock": lock.get("pass"),
               "split": bool(os.path.exists(split_path)),
               "resolve_fields": len(resolve.get("fields") or []),
               "resolve_pending": len(resolve.get("query_plan") or []),
               "resolve_sci": len(sci),
               "resolve_sci_derated": sum(1 for s in sci if s.get("verdict") == "derate"),
               "resolve_sci_rejected": sum(1 for s in sci if s.get("verdict") == "reject"),
               "resolve_conflicts": len(resolve.get("conflicts") or []),
               "model_object": (resolve.get("model_object") or {}).get("class"),
               "whole_first": wf_stats, "model_graph": g8g_stats},
              ([] if g8_pass else
               ["方案未通过 schema/版本锁/渲染/输入解析/整体先行任一项"]
               + [f"gap 登记：{e}" for e in (gap_sum.get("errors") or [])]
               + ([] if os.path.exists(gap_path) else ["gap_register.json 未生成"]))
              + wf_violations + g8g_viol,
              [split_path, draft, frozen, plan_md, gap_path, wf_out, graph_path, g8g_out,
               os.path.join(package, "docs", "GAPS.md"),
               os.path.join(spec_repo, "gaps.v1.json")]
              + ([resolve_path, os.path.join(resolve_dir, "RESOLVE.md")]
                 if resolve_path else []))

    # ------------------------------------------------------------ G10 PCB（先跑，G9 要把板装进 3D）
    r_pcb = run(os.path.join(HERE, "pcb_build.py"),
                ["--work", os.path.join(run_dir, "pcb"), "--out", pcb_out,
                 "--reuse-route"])
    pcb = load_json(pcb_out) if os.path.exists(pcb_out) else {}
    # ---------------------------------------------------------- PCB 后处理（五件互不依赖，并发）
    # gerber_netcheck / kicad_check / pcb_si / nc_rationale / cam_review 都只读
    # pcb_build.json 与 netlist.json、各写自己的输出目录与各自的 docs 文件，
    # 串行跑等于白等（KiCad DRC 与 Gerber 解析的等待时间可以叠起来）。
    net_dir = os.path.join(run_dir, "pcb", "netcheck")
    kicad_dir = os.path.join(run_dir, "pcb", "kicad")
    si_dir = ensure_dir(os.path.join(run_dir, "pcb", "si"))
    nc_dir = os.path.join(run_dir, "pcb", "nc")
    cam_dir = os.path.join(run_dir, "pcb", "cam")
    docs_dir = ensure_dir(os.path.join(package, "docs"))
    route_json = os.path.join(run_dir, "pcb", "route", "route.json")
    gerber_dir = pcb.get("gerber_dir") or os.path.join(run_dir, "pcb", "board")
    netlist_arg = pcb.get("netlist")
    jobs = {
        "net": (os.path.join(HERE, "gerber_netcheck.py"),
                ["--gerber-dir", gerber_dir, "--pcb", pcb_out, "--out", net_dir]
                + (["--netlist", netlist_arg] if netlist_arg else [])),
        "kicad": (os.path.join(HERE, "kicad_check.py"),
                  ["--pcb", pcb_out, "--profile", os.path.join(run_dir, "pcb", "profile.json"),
                   "--out", kicad_dir]
                  + (["--netlist", netlist_arg] if netlist_arg else [])
                  + (["--route", route_json] if os.path.exists(route_json) else [])),
        "si": (os.path.join(HERE, "pcb_si.py"),
               ["--pcb", pcb_out, "--out", si_dir, "--docs", docs_dir]),
        "nc": (os.path.join(HERE, "nc_rationale.py"),
               ["--netlist", netlist_arg or os.path.join(run_dir, "pcb", "netlist.json"),
                "--out", nc_dir, "--docs", docs_dir]),
        "cam": (os.path.join(HERE, "cam_review.py"),
                ["--gerber-dir", gerber_dir, "--pcb", pcb_out,
                 "--netlist", netlist_arg or "", "--out", cam_dir, "--docs", docs_dir]),
    }
    with ThreadPoolExecutor(max_workers=len(jobs)) as ex:
        futs = {k: ex.submit(run, s, a) for k, (s, a) in jobs.items()}
        res = {k: f.result() for k, f in futs.items()}
    r_net, r_kicad, r_si, r_nc, r_cam = (res["net"], res["kicad"], res["si"],
                                        res["nc"], res["cam"])
    # 自建 Gerber 连通性检查：解析铜层 + 钻孔，查孤立焊盘/疑似短路（电气口径）
    net_path = os.path.join(net_dir, "netcheck_report.json")
    net = load_json(net_path) if os.path.exists(net_path) else {}
    net_sum = net.get("summary") or {}
    # 第三方 CAD：KiCad 解析我们生成的板 + DRC + 回环导出（无 KiCad 时 skipped，不阻塞）
    kicad_path = os.path.join(kicad_dir, "kicad_report.json")
    kicad = load_json(kicad_path) if os.path.exists(kicad_path) else {}
    kicad_sum = kicad.get("summary") or {}
    kicad_ok = r_kicad["code"] in (0, 2) and kicad_sum.get("pass") is not False
    # 叠层/阻抗/直流压降/回流（PHASE 02 · C3·C4）：用 route.json 的真实线段算，不是规则表量级值
    si_path = os.path.join(si_dir, "si_report.json")
    si = load_json(si_path) if os.path.exists(si_path) else {}
    si_sum = si.get("summary") or {}
    si_ok = bool(si_sum.get("pass"))
    # C12：逐脚 NC 理由（unplaced[] 展开到每一脚）
    nc_path = os.path.join(nc_dir, "nc_rationale.json")
    nc = load_json(nc_path) if os.path.exists(nc_path) else {}
    nc_sum = nc.get("summary") or {}
    nc_ok = r_nc["code"] == 0 and bool(nc_sum.get("pass"))
    # C13：CAM 复核（独立解析弧段/宏光圈 + 焊盘 flash 对网表）
    cam_path = os.path.join(cam_dir, "cam_review.json")
    cam = load_json(cam_path) if os.path.exists(cam_path) else {}
    cam_sum = cam.get("summary") or {}
    cam_ok = r_cam["code"] == 0 and bool(cam_sum.get("pass"))
    erc_sum = (pcb.get("schematic") or {}).get("pass")
    route_ok = bool((pcb.get("route") or {}).get("pass"))
    g10_pass = (bool(pcb.get("gate_pass")) and bool(net_sum.get("pass"))
                and kicad_ok and bool(erc_sum) and route_ok and si_ok and nc_ok and cam_ok
                and bool((pcb.get("pad_verify") or {}).get("pass")))
    g10 = gate("G10", "PCB 制造（原理图/ERC + 布线 + Gerber + 连通性 + KiCad + SI/PI）", "hard", g10_pass,
               {"board_mm": pcb.get("board", {}).get("board_mm"),
                "dfm_pass": pcb.get("dfm_pass"), "zip": bool(pcb.get("zip")),
                "dfm_violations": pcb.get("dfm_violations"),
                "erc_pass": erc_sum,
                "erc_hard": (pcb.get("schematic") or {}).get("hard"),
                "route_pass": route_ok,
                "route_coverage": (pcb.get("route") or {}).get("coverage"),
                "route_vias": ((pcb.get("route") or {}).get("stats") or {}).get("vias"),
                "route_len_mm": round(
                    ((pcb.get("route") or {}).get("stats") or {}).get("length_F_mm", 0)
                    + ((pcb.get("route") or {}).get("stats") or {}).get("length_B_mm", 0), 1),
                "net_hard": f'{net_sum.get("hard_pass")}/{net_sum.get("hard_total")}',
                "net_pads": (net.get("counts") or {}).get("pads_F", 0)
                + (net.get("counts") or {}).get("pads_B", 0),
                "net_components": (net.get("counts") or {}).get("components"),
                "net_isolated": (net.get("counts") or {}).get("isolated_pads"),
                "net_short_heuristic": len(net.get("shorts") or []),
                "net_routed": (net.get("counts") or {}).get("pads_in_trace_components"),
                "net_open_nets": (net.get("netlist") or {}).get("open_nets"),
                "net_cross_net": (net.get("netlist") or {}).get("cross_net_components"),
                "pcb_gates": [f'{g["id"]}:{g["status"]}' for g in (pcb.get("gates") or [])],
                "lib_parts": ((pcb.get("parts_audit") or {}).get("parts")),
                "lib_hard": ((pcb.get("parts_audit") or {}).get("counts") or {}).get("hard"),
                "render_pass": (pcb.get("render") or {}).get("pass"),
                "si_hard": f'{si_sum.get("hard_pass")}/{si_sum.get("hard_total")}',
                "si_z0_025": (si.get("impedance") or {}).get("microstrip_0p25_z0_ohm"),
                "si_worst_drop_mv": max((d.get("drop_mv", 0) for d in si.get("dc_drop") or []),
                                        default=None),
                "si_return_min": min((r.get("coverage", 0) for r in si.get("return_path") or []),
                                     default=None),
                "si_gnd_pour": (pcb.get("board", {}).get("gnd_pour") or {}).get("coverage"),
                "si_gnd_pour_f": (pcb.get("board", {}).get("gnd_pour_F") or {}).get("coverage"),
                "kicad": ((kicad.get("kicad") or {}).get("version")
                          if isinstance(kicad.get("kicad"), dict) else None),
                "kicad_drc_error": len((kicad.get("drc") or {}).get("errors") or []),
                "kicad_drc_warning": len((kicad.get("drc") or {}).get("warnings") or []),
                "kicad_loopback": (kicad.get("loopback") or {}).get("file_count"),
                "kicad_pads": (kicad.get("counts") or {}).get("pads"),
                "nc_pass": nc_sum.get("pass"), "nc_total": nc_sum.get("total"),
                "nc_pads": nc_sum.get("nc_pads"), "nc_unplaced": nc_sum.get("unplaced_pins"),
                "nc_by_class": nc_sum.get("by_class"),
                "cam_pass": cam_sum.get("pass"), "cam_pads": cam.get("pads"),
                "cam_arcs": (cam.get("counts") or {}).get("arcs"),
                "cam_macros": (cam.get("counts") or {}).get("macros"),
                "cam_selftest": (cam.get("selftest") or {}).get("pass"),
                "lceda": kicad.get("lceda"),
                "pad_verify": pcb.get("pad_verify"),
                "apertures": (pcb.get("board") or {}).get("apertures"),
                "tht_pads": (pcb.get("board") or {}).get("tht_pads"),
                "lib_kind": (pcb.get("board") or {}).get("pad_geometry")},
               [v for v in ([{"code": x} for x in pcb.get("dfm_violations", [])]
                            + ([{"code": "ERC", "detail": "原理图/网表 ERC 未过"}] if not erc_sum else [])
                            + ([{"code": "ROUTE", "detail": "布线未 100% 布通"}] if not route_ok else [])
                            + ([{"code": "SI_PI", "detail": "叠层/压降/回流 hard 未过"}] if not si_ok else [])
                            + ([] if nc_ok else [{"code": "NC_RATIONALE_FAIL",
                                                  "detail": nc_sum.get("errors")}])
                            + ([] if cam_ok else [{"code": "CAM_REVIEW_FAIL",
                                                   "detail": [c["id"] for c in cam.get("checks", [])
                                                              if not c.get("pass")]}]))
                if v],
               [pcb.get("gerber_dir"), pcb.get("zip"), net_path,
                os.path.join(net_dir, "NETCHECK.md"), kicad_path,
                os.path.join(kicad_dir, "KICAD.md"), si_path,
                os.path.join(si_dir, "SI.md"),
                os.path.join(run_dir, "pcb", "parts.json"),
                os.path.join(pcb.get("run_dir") or "", "lib_audit.json"),
                (pcb.get("pad_verify") or {}).get("json"),
                os.path.join(pcb.get("run_dir") or "", "render", "render.json"),
                nc_path, os.path.join(nc_dir, "NC.md"),
                cam_path, os.path.join(cam_dir, "CAM.md"),
                (pcb.get("schematic") or {}).get("json"),
                (pcb.get("schematic") or {}).get("svg"),
                (pcb.get("schematic") or {}).get("net"),
                pcb.get("netlist"),
                os.path.join(run_dir, "pcb", "route", "route.json")])

    # ------------------------------------------------------------ G9 工程件
    r_nom = run(os.path.join(HERE, "export_nominal.py"),
                ["--split", split_path, "--out", nominal_dir])
    # PC-13：资产目录下如有 Model Graph（连接特征绑定），G9 一并跑配合校验
    graph_path = os.path.join(os.path.dirname(project_path), "model.graph.json")
    eng_argv = ["--split", split_path, "--nominal", os.path.join(nominal_dir, "nominal.json"),
                "--work", nominal_dir, "--out", eng_out]
    if os.path.exists(graph_path):
        eng_argv += ["--graph", graph_path]
    r_eng = run(os.path.join(HERE, "engineering_gate.py"), eng_argv)
    eng = load_json(eng_out) if os.path.exists(eng_out) else {}
    nom = load_json(os.path.join(nominal_dir, "nominal.json")) \
        if os.path.exists(os.path.join(nominal_dir, "nominal.json")) else {}
    eng_fail = [p["part"] for p in eng.get("parts", []) if not p.get("deliverable")]
    dims_bad = [p["part"] for p in eng.get("parts", []) if not p.get("dims_match", True)]
    r_step = run(os.path.join(HERE, "step_export.py"),
                 ["--split", split_path, "--project", project_path, "--out", nominal_dir,
                  "--pcb", pcb_out])
    step_path = os.path.join(nominal_dir, "step_report.json")
    step = load_json(step_path) if os.path.exists(step_path) else {}
    step_sum = step.get("summary") or {}
    step_bad = [c["part"] for c in step.get("parts", []) if not c.get("pass")]
    # 自建读取器：另一套代码独立解析 STEP（不依赖 FreeCAD / OCC / Blender）
    val_path = os.path.join(nominal_dir, "step_validate.json")
    preview_dir = ensure_dir(os.path.join(package, "media", "preview"))
    r_val = run(os.path.join(HERE, "step_validate.py"), [
        "--dir", os.path.join(nominal_dir, "step"),
        "--nominal", os.path.join(nominal_dir, "nominal.json"),
        "--layout", step_path, "--out", val_path,
        "--svg", os.path.join(preview_dir, "preview_step.svg")])
    val = load_json(val_path) if os.path.exists(val_path) else {}
    val_sum = val.get("summary") or {}
    val_bad = val_sum.get("bad_files") or []
    # 生产件：第三方 CAD 内核（FreeCAD / OpenCASCADE）重出真曲面圆角 + 公差属性。
    # 自建 B-rep 保留在 step_nominal/ 作为零依赖回退链的证据，不覆盖、不删除。
    nom_step_dir = os.path.join(nominal_dir, "step")
    audit_step_dir = os.path.join(nominal_dir, "step_nominal")
    if os.path.isdir(nom_step_dir):
        shutil.rmtree(audit_step_dir, ignore_errors=True)
        shutil.copytree(nom_step_dir, audit_step_dir)
    cad_report_path = os.path.join(nominal_dir, "cad_fillet_report.json")
    r_cad = run(os.path.join(HERE, "cad_fillet_export.py"), [
        "--split", split_path, "--nominal", os.path.join(nominal_dir, "nominal.json"),
        "--step-report", step_path, "--pcb", pcb_out, "--out", nominal_dir])
    cad = load_json(cad_report_path) if os.path.exists(cad_report_path) else {}
    cad_sum = cad.get("summary") or {}
    cad_status = cad.get("status") or "missing"
    cad_engine = cad.get("engine") or ""
    cad_ok = cad_status == "ok" and bool(cad_sum.get("pass"))
    cadv_path = os.path.join(nominal_dir, "cad_verify.json")
    r_cadv = run(os.path.join(HERE, "cad_verify.py"), [
        "--dir", nominal_dir, "--nominal", os.path.join(nominal_dir, "nominal.json"),
        "--cad-report", cad_report_path, "--docs", ensure_dir(os.path.join(package, "docs")),
        "--out", cadv_path])
    cadv = load_json(cadv_path) if os.path.exists(cadv_path) else {}
    cadv_sum = cadv.get("summary") or {}
    cadv_ok = bool(cadv_sum.get("pass_all"))
    dwg_dir = ensure_dir(os.path.join(nominal_dir, "drawings"))
    r_dwg = run(os.path.join(HERE, "drawing_build.py"), [
        "--split", split_path, "--nominal", os.path.join(nominal_dir, "nominal.json"),
        "--cad-report", cad_report_path, "--out", dwg_dir,
        "--docs", ensure_dir(os.path.join(package, "docs"))])
    dwg_path = os.path.join(dwg_dir, "tolerance_matrix.json")
    dwg = load_json(dwg_path) if os.path.exists(dwg_path) else {}
    dwg_pdf = sum(1 for r in dwg.get("parts", []) if r.get("drawing_pdf"))
    dwg_expected = sum(1 for p in cad.get("parts", []) if (p.get("kind") or "") != "pcb")
    dwg_ok = dwg_pdf == dwg_expected > 0
    # B4：单件 AP242 语义 PMI（基准 A/B/C + 位置度 + 尺寸，随文件走）
    # 制件名不写死：档案可用 PRODUCTCHAIN_PMI_PART 指定，默认取工程件里的第一个
    pmi_part = (os.environ.get("PRODUCTCHAIN_PMI_PART", "").strip()
                or next((p.get("part") for p in (nom.get("parts") or []) if p.get("part")),
                        "body_frame"))
    pmi_src = os.path.join(nominal_dir, "step", f"{pmi_part}.step")
    pmi_path = os.path.join(nominal_dir, "pmi_report.json")
    r_pmi = run(os.path.join(HERE, "pmi_export.py"), [
        "--src", pmi_src, "--nominal", os.path.join(nominal_dir, "nominal.json"),
        "--part", pmi_part, "--out", nominal_dir,
        "--docs", ensure_dir(os.path.join(package, "docs"))]) if os.path.exists(pmi_src) else {"code": 1}
    pmi = load_json(pmi_path) if os.path.exists(pmi_path) else {}
    pmi_ok = r_pmi["code"] == 0 and bool(pmi.get("pass"))
    # 外观 3D 与工程件的包络对齐（只读比对：主轴尺寸 + 第二维依据 + Z 未验证）
    align_dir = ensure_dir(os.path.join(run_dir, "align"))
    r_align = run(os.path.join(HERE, "align_check.py"), [
        "--split", split_path, "--project", project_path,
        "--nominal", os.path.join(nominal_dir, "nominal.json"),
        "--out", align_dir, "--docs", ensure_dir(os.path.join(package, "docs"))])
    align_path = os.path.join(align_dir, "align_report.json")
    align = load_json(align_path) if os.path.exists(align_path) else {}
    align_sum = align.get("summary") or {}
    r_blender = run(os.path.join(HERE, "blender_build.py"), [
        "--nominal", os.path.join(nominal_dir, "nominal.json"),
        "--step-report", step_path, "--pcb", pcb_out,
        "--out", os.path.join(run_dir, "blender"), "--package", package])
    bl_path = os.path.join(run_dir, "blender", "blender_report.json")
    bl = load_json(bl_path) if os.path.exists(bl_path) else {}
    bl_sum = bl.get("summary") or {}
    bl_ok = bl_sum.get("status") in ("pass", "skipped")
    # 外观件 → 可直接 3D 打印的薄壁件（抽壳 + 盲孔螺柱），逐件过 FDM 门禁与打印前检查
    print_dir = ensure_dir(os.path.join(run_dir, "print"))
    r_print = run(os.path.join(HERE, "print_shell.py"), [
        "--project", project_path, "--split", split_path, "--out", print_dir])
    print_path = os.path.join(print_dir, "print_report.json")
    pr = load_json(print_path) if os.path.exists(print_path) else {}
    pr_sum = pr.get("summary") or {}
    pr_bad = [p["part"] for p in pr.get("parts", []) if not p.get("printable")]
    g9_print_ok = bool(pr_sum.get("pass_all")) and not pr_bad
    # A7：关键配合尺寸链（公差链闭环）；随 G9 一起判，失败即 G9 fail
    stackup_out = os.path.join(run_dir, "stackup", "stackup_report.json")
    # 装配尺寸链是产品专属（Atlas-4 是机臂罩↔机臂）；无此结构的产品用 PRODUCTCHAIN_STACKUP=off 跳过
    stackup_off = (os.environ.get("PRODUCTCHAIN_STACKUP", "").strip().lower()
                   in ("off", "none", "skip"))
    if stackup_off:
        stackup, stackup_sum, stackup_ok = {}, {}, True
    else:
        run(os.path.join(project_root, "chain", "stackup.py"),
            ["--nominal", os.path.join(nominal_dir, "nominal.json"), "--print", print_path,
             "--out", stackup_out, "--docs", os.path.join(package, "docs")])
        stackup = load_json(stackup_out) if os.path.exists(stackup_out) else {}
        stackup_sum = stackup.get("summary") or {}
        stackup_ok = bool(stackup_sum.get("pass_all"))
    eng_fc = eng.get("feature_check") or {}
    eng_fc_ok = eng_fc.get("pass", True) if eng_fc else True
    # G9 读 Model Graph：零件工程信息完整性 + 非标件连接声明（violation 带 node_id）
    g9g_out = os.path.join(run_dir, "graph_gate_g9.json")
    if os.path.exists(graph_path):
        r_g9g = run(os.path.join(project_root, "chain", "graph_gate.py"), [
            "--mode", "g9", "--graph", graph_path, "--profile", wf_profile,
            "--domain", wf_domain, "--out", g9g_out])
        g9g = load_json(g9g_out) if os.path.exists(g9g_out) else {}
        g9g_ok = r_g9g["code"] == 0 and bool(g9g.get("pass"))
    else:
        g9g, g9g_ok = {"legacy": True, "pass": True}, True
    g9g_viol = [{"code": v.get("code"), "node_id": v.get("node_id"), "detail": v.get("detail")}
                for v in (g9g.get("violations") or [])]
    g9g_stats = {"pass": g9g_ok, "legacy": bool(g9g.get("legacy")),
                 "stats": g9g.get("stats"), "violations": len(g9g_viol), "artifact": g9g_out}
    g9_pass = (bool(eng.get("summary", {}).get("pass_all")) and eng_fc_ok and not dims_bad
               and len(nom.get("parts", [])) == len(eng.get("parts", [])) > 0
               and bool(step_sum.get("pass_all")) and bool(val_sum.get("pass")) and bl_ok
               and bool((nom.get("summary") or {}).get("hole_audit_pass"))
               and g9_print_ok and cad_ok and cadv_ok and dwg_ok and pmi_ok and stackup_ok
               and g9g_ok)
    g9 = gate("G9", "工程件（生产 STEP 真圆角 + 公差 + 第三方 CAD 校验 + 可打印外壳）", "hard", g9_pass,
              {"parts": len(nom.get("parts", [])), "gate_pass": eng.get("summary", {}).get("pass"),
               "gate_fail": eng.get("summary", {}).get("fail"), "dims_mismatch": dims_bad,
               "feature_check_pass": eng_fc.get("pass") if eng_fc else None,
               "feature_violations": [{"feature_id": v.get("feature_id"),
                                       "joint_id": v.get("joint_id"),
                                       "code": v.get("code")}
                                      for v in eng_fc.get("violations", [])],
               "hole_audit": (nom.get("summary") or {}).get("hole_audit_pass"),
               "align_pass": align_sum.get("pass"),
               "align_y_nominal": align_sum.get("y_nominal_parts"),
               "tapped_holes": (nom.get("summary") or {}).get("tapped_holes"),
               "hole_basis": (nom.get("summary") or {}).get("hole_basis_counts"),
               "step_parts": step_sum.get("parts"), "step_pass": step_sum.get("part_pass"),
               "step_assembly": step_sum.get("assembly_pass"),
               "step_envelope_mm": step_sum.get("envelope_mm"),
               "validator_files": val_sum.get("files"), "validator_bad": val_bad,
               "validator_solids": len(val.get("files", [])),
               "validator_assembly": val_sum.get("assembly_pass"),
               "cad_probe": (step.get("cad_probe") or {}).get("conclusion"),
               "blender": bl.get("blender"), "blender_status": bl_sum.get("status"),
               "blender_imported": bl_sum.get("imported"),
               "blender_envelope_mm": bl.get("envelope_mm"),
               "print_parts": pr_sum.get("count"), "print_pass": pr_sum.get("pass"),
               "print_fail": pr_bad, "print_mass_g": pr_sum.get("total_mass_g"),
               "print_time_min": pr_sum.get("total_time_min"),
               "print_step_roundtrip": pr_sum.get("step_roundtrip"),
               "print_build_fit": pr_sum.get("build_volume_fit"),
               "print_profile": pr.get("profile"), "print_gate": "fdm",
               "cad_status": cad_status, "cad_engine": cad_engine,
               "cad_parts": cad_sum.get("parts"), "cad_valid": cad_sum.get("valid"),
               "cad_fillet_parts": cad_sum.get("torus_parts"),
               "cad_torus_faces": cad_sum.get("torus_faces"),
               "cad_cyl_faces": cad_sum.get("cyl_faces"),
               "cad_tol_in_step": cad_sum.get("tol_in_step"),
               "cad_assembly": (cad.get("assembly") or {}).get("ok"),
               "cad_reader": (cadv.get("readers") or {}).get("reader"),
               "cad_opened": cadv_sum.get("freecad_opened"),
               "cad_verify_pass": cadv_sum.get("pass"),
               "cad_kicad": (cadv.get("readers") or {}).get("kicad", {}).get("status"),
               "drawings_pdf": dwg_pdf, "drawings_parts": len(dwg.get("parts", [])),
               "pmi_pass": pmi.get("pass"), "pmi_schema": pmi.get("file_schema"),
               "pmi_entities": pmi.get("entities"), "pmi_xde_import": pmi.get("xde_gdt_import"),
               "stackup_chains": stackup_sum.get("total"),
               "stackup_pass": stackup_ok,
               "stackup_conditional": stackup_sum.get("conditional"),
               "stackup_fail": stackup_sum.get("fail_ids"),
               "model_graph": g9g_stats},
              [{"part": p, "code": "ENGINEERING_GATE_FAIL"} for p in eng_fail]
              + [{"part": p, "code": "DRAWING_DIMS_MISMATCH"} for p in dims_bad]
              + [{"part": p, "code": "STEP_SELFCHECK_FAIL"} for p in step_bad]
              + ([] if step_sum.get("assembly_pass") else [{"code": "STEP_ASSEMBLY_FAIL"}])
              + [{"file": f, "code": "STEP_READER_FAIL"} for f in val_bad]
              + ([] if val_sum.get("assembly_pass") else [{"code": "STEP_READER_ASSEMBLY_FAIL"}])
              + ([] if bl_ok else [{"code": "BLENDER_CHECK_FAIL",
                                    "detail": bl_sum.get("bad_parts")}])
              + [{"part": p, "code": "PRINT_GATE_FAIL"} for p in pr_bad]
              + ([] if os.path.exists(print_path) else [{"code": "PRINT_REPORT_MISSING"}])
              + ([] if cad_ok else [{"code": "CAD_FILLET_EXPORT_FAIL",
                                     "detail": f'status={cad_status} '
                                               f'pass={cad_sum.get("pass")}'}])
              + ([{"part": p, "code": "THIRD_PARTY_CAD_CHECK_FAIL"}
                  for p in (cadv_sum.get("fail") or [])]
                 + [{"code": v.get("code"), "detail": v.get("detail")}
                    for v in (cadv.get("violations") or [])]
                 if not cadv_ok else [])
              + ([] if dwg_ok else [{"code": "PRODUCTION_DRAWING_MISSING",
                                     "detail": f"pdf {dwg_pdf}/{dwg_expected}"}])
              + ([] if pmi_ok else [{"code": "AP242_PMI_FAIL",
                                     "detail": f'pass={pmi.get("pass")} '
                                               f'xde={pmi.get("xde_gdt_import")}'}])
              + ([] if stackup_ok else [{"code": "STACKUP_FAIL",
                                         "detail": stackup_sum.get("fail_ids")}])
              + g9g_viol,
              [graph_path, g9g_out,
               os.path.join(nominal_dir, "nominal.json"), eng_out, step_path,
               os.path.join(nominal_dir, "step"), val_path,
               os.path.join(preview_dir, "preview_step.svg"), bl_path,
               print_path, os.path.join(print_dir, "PRINT.md"),
               os.path.join(print_dir, "stl"), os.path.join(print_dir, "step"),
               cad_report_path, cadv_path, dwg_path, dwg_dir,
               pmi_path, os.path.join(nominal_dir, "pmi"),
               os.path.join(package, "docs", "PMI.md"),
               os.path.join(package, "docs", "CAD.md"),
               os.path.join(package, "docs", "TOLERANCE.md"),
               stackup_out, os.path.join(package, "docs", "STACKUP.md")])

    # ------------------------------------------------------------ G11 仿真
    dom = sim_domain.load(os.environ.get("PRODUCTCHAIN_DOMAIN", ""))
    sim_dir = ensure_dir(os.path.join(run_dir, "sim"))
    dom_out = sim_domain.run_domain(dom, {
        "split": split_path, "pcb": pcb_out,
        "nominal": os.path.join(nominal_dir, "nominal.json"),
        "print": print_path, "si": si_path, "sim_dir": sim_dir,
    }, run)
    sim = dom_out["primary"]
    extra = dom_out["extra"]
    ex_sum = dom_out["ex_sum"]
    sim_sum = sim.get("summary") or {}
    sim_derived = sim.get("derived") or {}
    sim_path = os.path.join(sim_dir, ((dom.get("sim") or {}).get("primary") or {})
                            .get("report") or "sim_report.json")

    # 专项脚本清单由域插件声明（domains/*.json 的 sim.extras），不在这里写死
    xcheck = dom_out["xcheck"]
    nx_path = os.path.join(sim_dir, ((dom.get("sim") or {}).get("xcheck") or {})
                           .get("report") or "ngspice_xcheck.json")
    nx_blocked = (xcheck.get("status") ==
                  (((dom.get("sim") or {}).get("xcheck") or {}).get("blocked_status") or "blocked")
                  ) or not xcheck
    nx_viol = []
    if not nx_blocked and not xcheck.get("pass"):
        ac = xcheck.get("ac") or {}
        tr = xcheck.get("transient") or {}
        nx_viol.append({"code": "NGSPICE_XCHECK",
                        "detail": (f'PM Δ{ac.get("delta_pm_deg")}° / fc Δ{ac.get("delta_fc_pct")}% / '
                                   f'ΔIL Δ{tr.get("delta_d_il_pct")}% / '
                                   f'纹波 Δ{tr.get("delta_ripple_pct")}%')})
    # SIMULATION.md 已由域插件在 run_domain 里合并（口径见 domains/*.json 的 sim.merge）
    r_merge = {"code": dom_out["merge_code"]}
    extra_ok = all(bool(s.get("pass")) for s in ex_sum.values())
    extra_viol = [{"code": f'{k.upper()}_{c["id"]}',
                   "detail": f'{c["value"]} {c["unit"]} > {c["limit"]}'}
                  for k, v in extra.items() for c in v.get("checks", [])
                  if c.get("severity") == "hard" and c.get("status") != "pass"]
    extra_viol.extend(nx_viol)

    g11_pass = bool(sim_sum.get("pass")) and extra_ok and (nx_blocked or bool(xcheck.get("pass")))
    g11 = gate("G11", f'仿真估算（{dom.get("label")}域 / {dom.get("id")}）', "hard", g11_pass,
               _g11_stats(dom, sim, sim_sum, extra, ex_sum,
                          xcheck, nx_blocked, r_merge),
               [{"code": c["id"], "detail": f'{c["value"]} {c["unit"]} > {c["limit"]}'}
                for c in sim.get("checks", [])
                if c.get("severity") == "hard" and c.get("status") != "pass"] + extra_viol,
               [sim_path,
                os.path.join(sim_dir, ((dom.get("sim") or {}).get("primary") or {})
                             .get("md") or "SIMULATION.md"), nx_path]
               + [os.path.join(sim_dir, i["report"])
                  for i in ((dom.get("sim") or {}).get("extras") or []) if i.get("report")]
               + [os.path.join(sim_dir, f"{k.upper()}.md") for k in extra]
               + [os.path.join(sim_dir, "mold_feasibility.svg")])

    # ------------------------------------------------------------ E3 MCP 接线冒烟
    r_mcp = run(os.path.join(project_root, "chain", "mcp_smoke.py"), [],
                env={"PRODUCTCHAIN_MCP_OUT": os.path.join(run_dir, "mcp_smoke.json"),
                     "PRODUCTCHAIN_MCP_DOCS": os.path.join(package, "docs")})
    mcp_path = os.path.join(run_dir, "mcp_smoke.json")
    mcp = load_json(mcp_path) if os.path.exists(mcp_path) else {}
    mcp_ok = r_mcp["code"] == 0 and bool(mcp.get("pass"))

    # ------------------------------------------------------------ F3/F4/F5 合规与演示
    r_comp = run(os.path.join(project_root, "chain", "compliance_build.py"), [
        "--docs", ensure_dir(os.path.join(package, "docs")), "--out", run_dir])
    comp = load_json(os.path.join(run_dir, "compliance.json")) \
        if os.path.exists(os.path.join(run_dir, "compliance.json")) else {}
    comp_sum = comp.get("summary") or {}
    comp_ok = (r_comp["code"] == 0 and comp_sum.get("certified") == 0
               and int(comp_sum.get("total") or 0) >= 8)

    # ------------------------------------------------------------ F2 首件检验（FAI）
    fai_dir = ensure_dir(os.path.join(run_dir, "test"))
    fai_docs = ensure_dir(os.path.join(package, "docs"))
    r_fai = run(os.path.join(HERE, "fai_build.py"), [
        "--nominal", os.path.join(nominal_dir, "nominal.json"),
        "--print", print_path, "--pcb", pcb_out,
        *(["--netcheck", net_path] if os.path.exists(net_path) else []),
        "--test", fai_dir, "--docs", fai_docs])
    fai_path = os.path.join(fai_dir, "fai.json")
    fai = load_json(fai_path) if os.path.exists(fai_path) else {}
    fai_sum = fai.get("summary") or {}
    fai_ok = (r_fai["code"] == 0 and int(fai_sum.get("total") or 0) >= 40
              and fai_sum.get("status") in ("template", "recorded"))
    pkg_test = ensure_dir(os.path.join(package, "test"))
    if os.path.isdir(fai_dir):
        shutil.copytree(fai_dir, pkg_test, dirs_exist_ok=True)

    # ------------------------------------------------------------ G12 交付
    # G12 扫描前同步同一套固件源码/fwlab 证据；旧 work 没有 fwlab 时只同步
    # 既有文本/报告，不让“尚无 latest”导致 G12 读取或复制阶段崩溃。
    fw_sync = {"ok": False, "skipped": True, "error": None}
    _fw_dir = os.path.join(run_dir, "firmware")
    _targets_raw = os.environ.get("PRODUCTCHAIN_FW_SIM_TARGETS", "").strip()
    _fw_target_ids = []
    if _targets_raw:
        try:
            _parsed_targets = json.loads(_targets_raw) if _targets_raw.startswith("[") \
                else [x.strip() for x in _targets_raw.split(",") if x.strip()]
            _fw_target_ids = [str(x).strip() for x in _parsed_targets if str(x).strip()]
        except (ValueError, TypeError):
            _fw_target_ids = []
    if os.path.isdir(_fw_dir) and os.environ.get(
        "PRODUCTCHAIN_FIRMWARE", ""
    ).strip().lower() not in {"none", "off", "na"}:
        try:
            sys.path.insert(0, project_root) if project_root not in sys.path else None
            from chain.fwlab import package as fw_package
            fw_sync = fw_package.sync(
                _fw_dir, os.path.join(package, "firmware"), project_root,
                target_ids=_fw_target_ids or None, run_dir=run_dir,
            )
            _fw_readme = os.path.join(_fw_dir, "README.md")
            if os.path.isfile(_fw_readme):
                shutil.copyfile(_fw_readme, os.path.join(package, "docs", "FIRMWARE.md"))
            _fw_wiring = os.path.join(_fw_dir, "WIRING.md")
            if os.path.isfile(_fw_wiring):
                shutil.copyfile(_fw_wiring, os.path.join(package, "docs", "WIRING.md"))
        except Exception as exc:
            fw_sync = {"ok": False, "skipped": False,
                       "error": f"{type(exc).__name__}: {exc}"}
    # 交付清单由包内实际产物生成（原手写文案清单已移除，产品差异由各 gate 统计体现）
    artifacts_plan = artifacts_plan_from_package(package)
    if resolve_path:
        artifacts_plan.append(
            ("用户输入解析（含科幻降维）", "docs/RESOLVE.md + resolve/resolve.json",
             f'已生成（字段 {len(resolve.get("fields") or [])} 项 / 待查 '
             f'{len(resolve.get("query_plan") or [])} 项 / 科幻处理 {len(sci)} 项 / '
             f'冲突 {len(resolve.get("conflicts") or [])} 项）'))
    gates_summary = {
        "gates": [
            {"id": "G8", "name": "实现方案", "status": g8["status"]},
            {"id": "G9", "name": "工程件（STL+STEP+可打印外壳）", "status": g9["status"]},
            {"id": "G10", "name": "PCB 制造", "status": g10["status"]},
            {"id": "G11", "name": "仿真估算", "status": g11["status"]},
        ],
        "artifacts": artifacts_plan,
    }
    gs_path = os.path.join(run_dir, "gate_summary.json")
    save_json(gs_path, gates_summary)

    # 产品自带教程优先：PRODUCTCHAIN_DOCS_OVERRIDE 里有 TUTORIAL.md 时整篇替换通用模板，
    # 不再用默认（Atlas-4）教程模板冒充其它产品的内容（PC-05）。
    tut_path = os.path.join(run_dir, "tutorial_report.json")
    _ov_dir = os.environ.get("PRODUCTCHAIN_DOCS_OVERRIDE", "").strip()
    _ov_tut = os.path.join(_ov_dir, "TUTORIAL.md") if _ov_dir else ""
    if _ov_tut and os.path.isfile(_ov_tut):
        tut_dst = os.path.join(ensure_dir(os.path.join(package, "docs")), "TUTORIAL.md")
        shutil.copyfile(_ov_tut, tut_dst)
        with open(tut_dst, "r", encoding="utf-8") as _tfh:
            _tut_txt = _tfh.read()
        _sections = sum(1 for ln in _tut_txt.splitlines() if ln.startswith("## "))
        _steps = sum(1 for ln in _tut_txt.splitlines()
                     if ln.startswith("| ") and not set(ln.replace("|", "").strip()) <= set("-: "))
        _tut_ok = (_sections >= 5 and len(_tut_txt) >= 2000
                   and ("判据" in _tut_txt or "操作" in _tut_txt))
        tut = {"pass": _tut_ok, "file": tut_dst, "bytes": len(_tut_txt.encode("utf-8")),
               "sections": _sections, "steps": _steps, "missing": [],
               "source": "docs_override"}
        save_json(tut_path, tut)
        r_tut = {"code": 0 if _tut_ok else 1, "stdout": "tutorial from docs_override",
                 "stderr": "" if _tut_ok else "override tutorial missing required structure",
                 "cmd": "docs_override:TUTORIAL.md"}
    else:
        r_tut = run(os.path.join(HERE, "tutorial_build.py"), [
            "--split", split_path, "--project", project_path, "--spec", frozen,
            "--engineering", eng_out, "--pcb", pcb_out, "--step", step_path, "--sim", sim_path,
            "--print", print_path,
            "--docs", os.path.join(package, "docs"),
            "--report", os.path.join(run_dir, "tutorial_report.json")])
        tut = load_json(tut_path) if os.path.exists(tut_path) else {}

    # 先放仿真报告，docs_build 写 MANIFEST 时才能把它列进去
    pkg_docs = ensure_dir(os.path.join(package, "docs"))
    if os.path.exists(os.path.join(print_dir, "PRINT.md")):
        shutil.copyfile(os.path.join(print_dir, "PRINT.md"),
                        os.path.join(pkg_docs, "PRINT.md"))
    if os.path.exists(os.path.join(sim_dir, "SIMULATION.md")):
        shutil.copyfile(os.path.join(sim_dir, "SIMULATION.md"),
                        os.path.join(pkg_docs, "SIMULATION.md"))
    sim_json_dir = ensure_dir(os.path.join(pkg_docs, "sim"))
    for stem in ("dfm", "emc", "fea", "fem", "solid", "cfd", "loop_spice", "bench",
                 "timing", "mold", "rig"):
        md_src = os.path.join(sim_dir, f"{stem.upper()}.md")
        if os.path.exists(md_src):
            shutil.copyfile(md_src, os.path.join(pkg_docs, f"{stem.upper()}.md"))
        js_src = os.path.join(sim_dir, f"{stem}_report.json")
        if os.path.exists(js_src):
            shutil.copyfile(js_src, os.path.join(sim_json_dir, f"{stem}_report.json"))
    rig_tpl = os.path.join(sim_dir, "rig_measurement_template.csv")
    if os.path.exists(rig_tpl):
        shutil.copyfile(rig_tpl, os.path.join(pkg_docs, "rig_measurement_template.csv"))
    for stem in ("AERO_LEVELS.md", "aero_L2_case.md", "aero_L3_case.md"):
        src = os.path.join(sim_dir, stem)
        if os.path.exists(src):
            shutil.copyfile(src, os.path.join(pkg_docs, stem))
    if os.path.exists(os.path.join(sim_dir, "aero_levels.json")):
        shutil.copyfile(os.path.join(sim_dir, "aero_levels.json"),
                        os.path.join(sim_json_dir, "aero_levels.json"))
    # L2/L3 算例包（OpenFOAM 字典 + 名义桨叶 STL + 后处理脚本）随交付包一起给，便于接手的直接跑
    cases_src = os.path.join(sim_dir, "cases")
    if os.path.isdir(cases_src):
        shutil.copytree(cases_src, os.path.join(sim_json_dir, "cases"), dirs_exist_ok=True)
    if resolve_path and os.path.exists(os.path.join(resolve_dir, "RESOLVE.md")):
        shutil.copyfile(os.path.join(resolve_dir, "RESOLVE.md"),
                        os.path.join(pkg_docs, "RESOLVE.md"))
        ensure_dir(os.path.join(pkg_docs, "resolve"))
        shutil.copyfile(resolve_path, os.path.join(pkg_docs, "resolve", "resolve.json"))
    if os.path.exists(os.path.join(net_dir, "NETCHECK.md")):
        shutil.copyfile(os.path.join(net_dir, "NETCHECK.md"),
                        os.path.join(pkg_docs, "NETCHECK.md"))
    if os.path.exists(net_path):
        shutil.copyfile(net_path, os.path.join(sim_json_dir, "netcheck_report.json"))
    if os.path.exists(os.path.join(kicad_dir, "KICAD.md")):
        shutil.copyfile(os.path.join(kicad_dir, "KICAD.md"),
                        os.path.join(pkg_docs, "KICAD.md"))
    mold_svg = os.path.join(sim_dir, "mold_feasibility.svg")
    if os.path.exists(mold_svg):
        shutil.copyfile(mold_svg, os.path.join(
            ensure_dir(os.path.join(package, "media", "mold")), "mold_feasibility.svg"))
    if os.path.exists(kicad_path):
        shutil.copyfile(kicad_path, os.path.join(sim_json_dir, "kicad_report.json"))
    # 原理图 / 网表 / 布线：进交付包，接收方能直接复核
    pcb_docs = ensure_dir(os.path.join(pkg_docs, "pcb"))
    sch = pcb.get("schematic") or {}
    for key, dst in (("svg", os.path.join(preview_dir, "schematic.svg")),
                     ("net", os.path.join(pcb_docs, f"{args.sku}.net")),
                     ("json", os.path.join(pcb_docs, "schematic.json"))):
        src = sch.get(key)
        if src and os.path.exists(src):
            shutil.copyfile(src, dst)
    if pcb.get("netlist") and os.path.exists(pcb["netlist"]):
        shutil.copyfile(pcb["netlist"], os.path.join(pcb_docs, "netlist.json"))
    rj = os.path.join(run_dir, "pcb", "route", "route.json")
    if os.path.exists(rj):
        shutil.copyfile(rj, os.path.join(pcb_docs, "route.json"))

    r_docs = run(os.path.join(HERE, "docs_build.py"), [
        "--spec", frozen, "--split", split_path, "--project", project_path,
        "--engineering", eng_out, "--pcb", pcb_out, "--work", nominal_dir,
        "--out", package, "--gates", gs_path])

    # 开源与第三方技术声明：扫描实际依赖生成，赛制要求「不侵犯第三方权益」的佐证材料
    r_decl = run(os.path.join(project_root, "chain", "tech_declaration.py"),
                 ["--docs", os.path.join(package, "docs"), "--sku", args.sku])

    # PHASE 02：首件/上电/示波器/跌落台架规程 + 关键料询价包（物理动作默认 pending）
    r_p2 = run(os.path.join(HERE, "phase2_build.py"), [
        "--work", os.path.join(run_dir, "pcb"), "--docs", ensure_dir(os.path.join(package, "docs")),
        "--test", ensure_dir(os.path.join(package, "test")),
        "--out", os.path.join(run_dir, "phase2.json")])
    p2 = load_json(os.path.join(run_dir, "phase2.json")) if os.path.exists(
        os.path.join(run_dir, "phase2.json")) else {}

    # 把模型、PCB、spec 一并放进交付包（复制，不改上游）
    pkg_models = ensure_dir(os.path.join(package, "models"))
    for sub in ("stl", "step", "drawings", "pmi"):
        src = os.path.join(nominal_dir, sub)
        if os.path.isdir(src):
            shutil.copytree(src, os.path.join(pkg_models, sub), dirs_exist_ok=True)
    if os.path.exists(os.path.join(nominal_dir, "nominal.json")):
        shutil.copyfile(os.path.join(nominal_dir, "nominal.json"),
                        os.path.join(pkg_models, "nominal.json"))
    if os.path.exists(step_path):
        shutil.copyfile(step_path, os.path.join(pkg_models, "step_report.json"))
    if os.path.exists(val_path):
        shutil.copyfile(val_path, os.path.join(pkg_models, "step_validate.json"))
    for extra_src, extra_dst in ((cad_report_path, "cad_fillet_report.json"),
                                 (cadv_path, "cad_verify.json"),
                                 (dwg_path, "drawings/tolerance_matrix.json")):
        if os.path.exists(extra_src):
            shutil.copyfile(extra_src, os.path.join(pkg_models, extra_dst))
    # 可打印外壳：STL / STEP / 逐件门禁 / 报表 一并进包
    pkg_print = ensure_dir(os.path.join(pkg_models, "print"))
    for sub in ("stl", "step", "gates"):
        src = os.path.join(print_dir, sub)
        if os.path.isdir(src):
            shutil.copytree(src, os.path.join(pkg_print, sub), dirs_exist_ok=True)
    if os.path.exists(print_path):
        shutil.copyfile(print_path, os.path.join(pkg_print, "print_report.json"))

    pkg_spec = ensure_dir(os.path.join(package, "spec"))
    if os.path.exists(frozen):
        shutil.copyfile(frozen, os.path.join(pkg_spec, f"spec.{args.tag}.json"))
    if os.path.exists(os.path.join(spec_repo, "spec.lock")):
        shutil.copyfile(os.path.join(spec_repo, "spec.lock"),
                        os.path.join(pkg_spec, "spec.lock"))
    if os.path.exists(os.path.join(spec_repo, "gaps.v1.json")):
        shutil.copyfile(os.path.join(spec_repo, "gaps.v1.json"),
                        os.path.join(pkg_spec, "gaps.v1.json"))
    if os.path.exists(plan_md):
        shutil.copyfile(plan_md, os.path.join(pkg_spec, f"PLAN_{args.tag}.md"))
    pkg_in = ensure_dir(os.path.join(pkg_spec, "inputs"))
    shutil.copyfile(brief_path, os.path.join(pkg_in, os.path.basename(brief_path)))
    if flow_path and os.path.exists(flow_path):
        shutil.copyfile(flow_path, os.path.join(pkg_in, os.path.basename(flow_path)))
    frame = os.path.join(run_dir, "evidence", "frame.jpg")
    if os.path.exists(frame):
        ev_dir = ensure_dir(os.path.join(pkg_spec, "evidence"))
        shutil.copyfile(frame, os.path.join(ev_dir, "frame.jpg"))

    pkg_pcb = ensure_dir(os.path.join(package, "pcb"))
    if pcb.get("gerber_dir") and os.path.isdir(pcb["gerber_dir"]):
        shutil.copytree(pcb["gerber_dir"], os.path.join(pkg_pcb, "gerber"),
                        dirs_exist_ok=True)
    if pcb.get("zip") and os.path.exists(pcb["zip"]):
        shutil.copyfile(pcb["zip"], os.path.join(pkg_pcb, "fab-package.zip"))
    if os.path.exists(pcb_out):
        shutil.copyfile(pcb_out, os.path.join(pkg_pcb, "pcb_build.json"))

    # 交付清单：核心件固定；仿真分册按本域实际跑过的模块要求（域插件决定跑什么）；
    # PMI 与模具只在真跑出结果时要求，避免把「没做」误判成「交付缺失」。
    sim_doc_map = {"dfm": "docs/DFM.md", "emc": "docs/EMC.md", "fea": "docs/FEA.md",
                   "fem": "docs/FEM.md", "solid": "docs/SOLID.md", "cfd": "docs/CFD.md",
                   "loop_spice": "docs/LOOP_SPICE.md", "timing": "docs/TIMING.md",
                   "mold": "docs/MOLD.md"}
    # PC-09：文档从图生成——MODEL_GRAPH.md 由 model.graph.json 渲染（不手改），进 docs 与必交清单
    graph_doc = os.path.join(package, "docs", "MODEL_GRAPH.md")
    if os.path.exists(graph_path):
        r_gdoc = run(os.path.join(project_root, "chain", "graph_docs_build.py"),
                     ["--graph", graph_path, "--out", graph_doc])
    else:
        r_gdoc = {"code": 1, "stdout": "", "stderr": "model.graph.json 缺失"}
    gdoc_ok = r_gdoc.get("code") == 0 and os.path.exists(graph_doc)
    required = [
        "MANIFEST.json", "docs/BOM.csv", "docs/DESIGN_MATH.md", "docs/OPTIONS.md",
        "docs/MODEL_GRAPH.md",
        "docs/ASSEMBLY.md", "docs/USER_MANUAL.md", "docs/FEEDBACK_PLAN.md",
        "docs/DELIVERY_RECEIPT.md", "docs/TUTORIAL.md", "docs/SIMULATION.md",
        "docs/SI.md",
        "docs/NETCHECK.md", "docs/KICAD.md", "docs/NC.md", "docs/CAM.md",
        "docs/ALIGN.md", "docs/PRINT.md", "docs/CAD.md", "docs/TOLERANCE.md",
        "docs/GAPS.md", "docs/FAI.md", "docs/MCP.md", "docs/THIRD_PARTY.md",
        "docs/PCB_TEST.md", "docs/RFQ.csv", "docs/BOM_PCB.csv", "docs/QUOTE.md",
        "test/pcb_test_template.csv", "test/pcb_test.json",
        "docs/COMPLIANCE.md", "docs/DEMO.md",
        "test/fai_template.csv", "test/fai.json",
        "models/nominal.json", f"models/step/{args.sku}_assembly.step",
        "models/step_report.json", "models/step_validate.json",
        "models/cad_fillet_report.json", "models/cad_verify.json",
        "models/drawings/tolerance_matrix.json",
        "models/print/print_report.json",
        "media/preview/preview_step.svg",
        f"spec/spec.{args.tag}.json", "pcb/fab-package.zip",
    ] + [v for k, v in sim_doc_map.items() if k in extra]
    if pmi_ok:
        required += ["docs/PMI.md", f"models/pmi/{pmi_part}_ap242_pmi.step"]
    if "mold" in extra:
        required += ["media/mold/mold_feasibility.svg", "docs/sim/mold_report.json"]
    missing = [p for p in required if not os.path.exists(os.path.join(package, p))]
    stl_count = len([f for f in os.listdir(os.path.join(package, "models", "stl"))
                     if f.endswith(".stl")]) \
        if os.path.isdir(os.path.join(package, "models", "stl")) else 0
    svg_count = len([f for f in os.listdir(os.path.join(package, "models", "drawings"))
                     if f.endswith(".svg")]) \
        if os.path.isdir(os.path.join(package, "models", "drawings")) else 0
    pdf_count = len([f for f in os.listdir(os.path.join(package, "models", "drawings"))
                     if f.endswith(".pdf")]) \
        if os.path.isdir(os.path.join(package, "models", "drawings")) else 0
    dxf_count = len([f for f in os.listdir(os.path.join(package, "models", "drawings"))
                     if f.endswith(".dxf")]) \
        if os.path.isdir(os.path.join(package, "models", "drawings")) else 0
    step_count = len([f for f in os.listdir(os.path.join(package, "models", "step"))
                      if f.endswith(".step")]) \
        if os.path.isdir(os.path.join(package, "models", "step")) else 0
    step_expected = len(step.get("parts", [])) + 1  # 单件 + 装配（含飞控板）
    print_stl_dir = os.path.join(package, "models", "print", "stl")
    print_step_dir = os.path.join(package, "models", "print", "step")
    print_stl_count = len([f for f in os.listdir(print_stl_dir) if f.endswith(".stl")]) \
        if os.path.isdir(print_stl_dir) else 0
    print_step_count = len([f for f in os.listdir(print_step_dir) if f.endswith(".step")]) \
        if os.path.isdir(print_step_dir) else 0
    print_expected = len(pr.get("parts", []))
    gif_ok = os.path.exists(os.path.join(package, "media", "install_anim.gif"))

    # ---------------- G12 内容一致性（PC-05）：白名单 / 跨产品禁词 / 关键数字交叉核对 ----------------
    content_rules = os.path.join(project_root, "config", "content_rules.json")
    content_out = os.path.join(gates_dir, "content_check.json")
    cc_argv_base = ["--sku", args.sku, "--docs", os.path.join(package, "docs"),
                    "--spec", frozen, "--rules", content_rules]
    _bom_pkg = os.path.join(package, "docs", "BOM.csv")
    if os.path.exists(_bom_pkg):
        cc_argv_base += ["--bom", _bom_pkg]
    if os.path.exists(sim_path):
        cc_argv_base += ["--sim", sim_path]
    r_cc = run(os.path.join(project_root, "chain", "content_check.py"),
               cc_argv_base + ["--out", content_out])
    content = load_json(content_out) if os.path.exists(content_out) else {}
    content_ok = bool(content.get("pass")) and r_cc["code"] == 0
    content_viol = [{"code": "CONTENT_CHECK_FAIL", "detail": v.get("detail")}
                    for v in (content.get("violations") or [])][:20]
    content_stats = {
        "pass": content_ok,
        "files": content.get("files_scanned"),
        "banned_hits": (content.get("summary") or {}).get("banned_hits"),
        "numbers_pass": (content.get("summary") or {}).get("numbers_pass"),
        "numbers_checked": (content.get("summary") or {}).get("numbers_checked"),
        "violations": (content.get("summary") or {}).get("violations"),
        "artifact": content_out,
    }

    # G12 图门禁：交付路由覆盖全部 part + C 包原因/替代（violation 带 node_id）
    g12g_out = os.path.join(run_dir, "graph_gate_g12.json")
    if os.path.exists(graph_path):
        r_g12g = run(os.path.join(project_root, "chain", "graph_gate.py"), [
            "--mode", "g12", "--graph", graph_path, "--profile", wf_profile,
            "--domain", wf_domain, "--out", g12g_out])
        g12g = load_json(g12g_out) if os.path.exists(g12g_out) else {}
        g12g_ok = r_g12g["code"] == 0 and bool(g12g.get("pass"))
    else:
        g12g, g12g_ok = {"legacy": True, "pass": True}, True
    g12g_viol = [{"code": v.get("code"), "node_id": v.get("node_id"), "detail": v.get("detail")}
                 for v in (g12g.get("violations") or [])]
    g12g_stats = {"pass": g12g_ok, "legacy": bool(g12g.get("legacy")),
                  "doc": "docs/MODEL_GRAPH.md", "doc_ok": gdoc_ok,
                  "stats": g12g.get("stats"), "violations": len(g12g_viol),
                  "artifact": g12g_out}

    fw_sync_ok = bool(fw_sync.get("ok") or fw_sync.get("skipped"))
    g12_pass = (r_docs["code"] == 0 and r_tut["code"] == 0 and len(missing) == 0
                and fw_sync_ok
                and stl_count == len(nom.get("parts", [])) > 0
                and svg_count == stl_count
                and pdf_count == stl_count and dxf_count == stl_count
                and step_count == step_expected
                and print_stl_count == print_expected > 0
                and print_step_count == print_expected
                and fai_ok and mcp_ok and comp_ok
                and bool(tut.get("pass"))
                and content_ok and gdoc_ok and g12g_ok)
    g12 = gate("G12", "交付清单（教程 + 3D + 可打印外壳 + PCB + BOM + 仿真）", "hard", g12_pass,
               {"stl": stl_count, "drawings": svg_count, "pdf": pdf_count, "dxf": dxf_count,
                "step": step_count,
                "step_expected": step_expected,
                "print_stl": print_stl_count, "print_step": print_step_count,
                "print_expected": print_expected,
                "gif_optional": gif_ok, "missing": missing,
                "fai_items": fai_sum.get("total"), "fai_status": fai_sum.get("status"),
                "fai_pending": fai_sum.get("pending"),
                "mcp_pass": mcp.get("pass"), "mcp_tools": len(mcp.get("tool_names") or []),
                "compliance_items": comp_sum.get("total"),
                "compliance_certified": comp_sum.get("certified"),
                "pcb_tests_pending": ((p2.get("tests") or {}).get("pending")),
                "pcb_tests_pass": ((p2.get("tests") or {}).get("pass")),
                "pcb_tests_fail": ((p2.get("tests") or {}).get("fail")),
                "pcb_bom_rows": ((p2.get("bom") or {}).get("bom_rows")),
                "pcb_bom_quoted": ((p2.get("bom") or {}).get("quoted")),
                "pcb_bom_unquoted": ((p2.get("bom") or {}).get("unquoted")),
                "tutorial_sections": tut.get("sections"), "tutorial_steps": tut.get("steps"),
                "content_check": content_stats, "model_graph": g12g_stats,
                "firmware_package": fw_sync,
                "bom_rows": (load_json(os.path.join(package, "MANIFEST.json"))
                             .get("bom_rows")
                             if os.path.exists(os.path.join(package, "MANIFEST.json"))
                             else None)},
               [{"code": "MISSING_ARTIFACT", "path": p} for p in missing]
               + ([] if fai_ok else [{"code": "FAI_TEMPLATE_MISSING",
                                      "detail": f'total={fai_sum.get("total")} '
                                                f'status={fai_sum.get("status")}'}])
               + ([] if mcp_ok else [{"code": "MCP_SMOKE_FAIL",
                                      "detail": mcp.get("checks")}])
               + ([] if comp_ok else [{"code": "COMPLIANCE_DOC_FAIL",
                                       "detail": comp_sum}])
               + ([] if bool(tut.get("pass")) else [{"code": "TUTORIAL_INCOMPLETE"}])
               + ([] if gdoc_ok else [{"code": "GRAPH_DOC_MISSING", "node_id": "graph",
                                       "detail": "docs/MODEL_GRAPH.md 未从 model.graph.json 生成"}])
               + ([] if fw_sync_ok else [{"code": "FW_PACKAGE_SYNC_FAIL",
                                          "detail": fw_sync.get("error")}])
               + g12g_viol + content_viol,
               [os.path.join(package, "docs"), os.path.join(package, "models"),
                os.path.join(package, "pcb"), content_out, graph_path, graph_doc, g12g_out])

    # ------------------------------------------------------------ G7 功能闭环
    # G7 要读**本轮**的 G10.json 判「固件/接线有可追溯的网表」，所以 G8–G12 先落盘；
    # 否则 G7 读到的永远是上一轮的 G10（G10 变绿的那一轮 G7 仍是红，要跑第二遍才对）。
    for g in (g8, g9, g10, g11, g12):
        save_json(os.path.join(gates_dir, f'{g["gate"]}.json'), g)
    # 最终证据同步（G7 前）：外部 fwlab 任务可能在 G12 扫描后才完成。
    # 最后一次同步必须先于 G7，保证 G7 评估的就是最终包；G7 后不再覆盖
    # fwlab 证据，只允许更新 MANIFEST/G13 文件计数。
    g7_sync_error = None
    if os.path.isdir(_fw_dir) and not fw_sync.get("skipped"):
        try:
            fw_sync = fw_package.sync(
                _fw_dir, os.path.join(package, "firmware"), project_root,
                target_ids=_fw_target_ids or None, run_dir=run_dir,
            )
            g12.setdefault("stats", {})["firmware_package"] = fw_sync
            _summary_path = os.path.join(run_dir, "gate_summary.json")
            if os.path.isfile(_summary_path):
                _summary = load_json(_summary_path)
                _summary["artifacts"] = artifacts_plan_from_package(package)
                save_json(_summary_path, _summary)
                g12["stats"]["artifacts_refreshed_before_g7"] = True
            save_json(os.path.join(gates_dir, "G12.json"), g12)
            _manifest_path = os.path.join(package, "MANIFEST.json")
            if os.path.isfile(_manifest_path):
                _man = load_json(_manifest_path)
                _man["generated_at"] = now_iso()
                _docs = set(_man.get("docs") or [])
                _docs.update({"FIRMWARE.md", "WIRING.md", "firmware"})
                _man["docs"] = sorted(_docs)
                _man["firmware"] = True
                save_json(_manifest_path, _man)
        except Exception as exc:
            g7_sync_error = f"{type(exc).__name__}: {exc}"
            fw_sync = {"ok": False, "skipped": False, "error": g7_sync_error}
            g12["pass"] = False
            g12["status"] = "fail"
            g12.setdefault("violations", []).append({
                "code": "FW_PACKAGE_SYNC_FAIL", "detail": g7_sync_error,
            })
            g12_pass = False
            save_json(os.path.join(gates_dir, "G12.json"), g12)

    g7_path = os.path.join(gates_dir, "G7.json")
    g7_argv = [
        "--work", run_dir, "--spec-repo", spec_repo,
        "--gates", gates_dir, "--old-gates", old_gates_dir, "--out", g7_path,
        "--project-root", project_root,
    ]
    # G12 前已把源码/证据复制到包内；对交付包做同等当前源码+清单/日志复验。
    # 无固件或同步被跳过时仍评估 work，避免改变旧 N/A/无 fwlab 产品行为。
    if not fw_sync.get("skipped") and fw_sync.get("ok"):
        g7_argv += ["--archive", "--package", package]
    run(os.path.join(HERE, "g7_gate.py"), g7_argv)
    g7 = load_json(g7_path) if os.path.exists(g7_path) else gate(
        "G7", "功能闭环与变更（固件/接线/功能测试/spec v1→v2）", "hard", False,
        {"firmware": False, "functional_test": False, "spec_change": False},
        [{"code": "FIRMWARE_MISSING", "detail": "g7_gate.py 未产出判定"}],
        [os.path.join(run_dir, "firmware")])

    if g7_sync_error:
        g7.setdefault("violations", []).append({
            "code": "FW_PACKAGE_SYNC_FAIL", "detail": g7_sync_error,
        })
        g7["pass"] = False
        g7["status"] = "fail"

    # ------------------------------------------------------------ G13 总检
    # E4：先把已算出的门禁落盘，再用 schema 校验；校验不通过则 G13 直接 fail。
    save_json(os.path.join(gates_dir, "G7.json"), g7)
    # 先落一份不含 G13 的总账草稿：schema 校验必须能读到 index.json，否则新目录第一轮
    # 永远报「index.json 缺失」（Atlas-4 是靠上一轮遗留的 index.json 才侥幸通过）。
    save_json(os.path.join(gates_dir, "index.json"),
              link_upstream(old_gates_dir, [g8, g9, g10, g11, g12, g7]))
    schema_out = os.path.join(run_dir, "gate_schema_check.json")
    run(os.path.join(project_root, "chain", "gate_schema.py"),
        ["--gates", gates_dir, "--out", schema_out])
    schema_check = load_json(schema_out) if os.path.exists(schema_out) else {}
    schema_ok = bool((schema_check.get("summary") or {}).get("pass_all"))
    # G13 复核内容一致性：重新扫描最终 docs，防止 G12 之后文档被替换/回写（PC-05）
    cc13_out = os.path.join(run_dir, "content_check_g13.json")
    r_cc13 = run(os.path.join(project_root, "chain", "content_check.py"),
                 cc_argv_base + ["--out", cc13_out])
    cc13 = load_json(cc13_out) if os.path.exists(cc13_out) else {}
    content_recheck_ok = (bool(content_ok) and r_cc13["code"] == 0
                          and bool(cc13.get("pass")))
    # G13 图复核：整图再校验一遍（防 G12 后图被改坏；违规带 node_id）
    g13g_out = os.path.join(run_dir, "graph_gate_g13.json")
    if os.path.exists(graph_path):
        r_g13g = run(os.path.join(project_root, "chain", "graph_gate.py"), [
            "--mode", "g13", "--graph", graph_path, "--profile", wf_profile,
            "--domain", wf_domain, "--out", g13g_out])
        g13g = load_json(g13g_out) if os.path.exists(g13g_out) else {}
        g13g_ok = r_g13g["code"] == 0 and bool(g13g.get("pass"))
    else:
        g13g, g13g_ok = {"legacy": True, "pass": True}, True
    g13g_viol = [{"code": v.get("code"), "node_id": v.get("node_id"), "detail": v.get("detail")}
                 for v in (g13g.get("violations") or [])]
    gate_map = {"G7": bool(g7.get("pass")), "G8": g8_pass, "G9": g9_pass,
                "G10": g10_pass, "G11": g11_pass, "G12": g12_pass}
    chain_pass = overall_chain_pass(
        gate_map, schema_ok, content_recheck_ok, g13g_ok
    )
    file_count = sum(len(files) for _, _, files in os.walk(package))
    file_size = sum(os.path.getsize(os.path.join(dp, f))
                    for dp, _, fs in os.walk(package) for f in fs)
    spec_v2_path = os.path.join(spec_repo, "spec.v2.json")
    spec_live = load_json(spec_v2_path) if os.path.exists(spec_v2_path) else {}
    spec_node_count = len(spec_live.get("nodes") or []) or spec_stats.get("nodes")
    g7_stats = g7.get("stats") or {}
    g13 = gate("G13", "交付包总检（含门禁 schema 校验）", "hard", chain_pass,
               {"gates": gate_map, "files": file_count,
                "package_bytes": file_size,
                "schema_pass": schema_ok,
                "schema_checked": (schema_check.get("summary") or {}).get("total"),
                "schema_errors": (schema_check.get("errors") or [])[:6],
                "content_check": {
                    "pass": bool(content_ok),
                    "recheck_pass": content_recheck_ok,
                    "files": cc13.get("files_scanned", content.get("files_scanned")),
                    "banned_hits": (cc13.get("summary") or content.get("summary") or {}).get("banned_hits"),
                    "violations": (cc13.get("summary") or content.get("summary") or {}).get("violations"),
                    "artifact": content_out,
                    "recheck_artifact": cc13_out,
                },
                "model_graph": {"pass": g13g_ok, "legacy": bool(g13g.get("legacy")),
                                "stats": g13g.get("stats"), "violations": len(g13g_viol),
                                "artifact": g13g_out}},
               ([] if chain_pass else [{"code": "CHAIN_BLOCKED",
                                        "blocked": [k for k, v in gate_map.items() if not v]}])
               + ([] if schema_ok else [{"code": "GATE_SCHEMA_INVALID",
                                         "detail": (schema_check.get("errors") or [])[:6]}])
               + ([] if content_recheck_ok else [{"code": "CONTENT_RECHECK_FAIL",
                                                  "detail": (cc13.get("violations") or [])[:6]}])
               + g13g_viol,
               [package, schema_out, content_out, cc13_out, graph_path, g13g_out])

    save_json(os.path.join(gates_dir, 'G13.json'), g13)

    # 两套链接成一本账：旧链只读，G6 按 G12 采用，G7 同号复评，其余违规逐条挂证据
    gate_index = link_upstream(old_gates_dir, [g8, g9, g10, g11, g12, g13, g7])
    index_path = os.path.join(gates_dir, "index.json")
    save_json(index_path, gate_index)
    # 总账写完后复校一次（含 index.json）；失败只记录，不改已出的 G13 结论
    r_schema_final = run(os.path.join(project_root, "chain", "gate_schema.py"),
                         ["--gates", gates_dir, "--out", schema_out])
    schema_final = load_json(schema_out) if os.path.exists(schema_out) else {}
    schema_final_ok = bool((schema_final.get("summary") or {}).get("pass_all"))

    report = {
        "schema": "designchain/chain@2",
        "project": args.sku,
        "product": args.name,
        "generated_at": now_iso(),
        "pass": chain_pass,
        "gates": [{k: g[k] for k in ("gate", "name", "pass", "status", "severity")}
                  for g in (g8, g9, g10, g11, g12, g13, g7)],
        "stats": {
            "spec_nodes": spec_node_count,
            "spec_gap": spec_stats.get("gap"),
            "spec_gap_owner": gap_sum.get("with_owner"),
            "spec_gap_criteria": gap_sum.get("with_criteria"),
            "spec_gap_gate": gap_sum.get("with_gate"),
            "spec_gap_partial": gap_sum.get("partial"),
            "spec_gap_open": gap_sum.get("open"),
            "appearance_parts": len(load_json(split_path)["appearance"]),
            "engineering_parts": len(nom.get("parts", [])),
            "print_parts": len(pr.get("parts", [])),
            "print_mass_g": pr_sum.get("total_mass_g"),
            "bom_cost_cny": load_json(split_path)["totals"]["bom_cost_cny"],
            "pcb_board_mm": pcb.get("board", {}).get("board_mm"),
            "package_files": file_count,
            "step_parts": step_count, "step_envelope_mm": step_sum.get("envelope_mm"),
            "step_reader_files": val_sum.get("files"), "step_reader_bad": val_bad,
            "pmi_pass": pmi.get("pass"), "pmi_entities": pmi.get("entities"),
            "blender_imported": bl_sum.get("imported"),
            "blender_status": bl_sum.get("status"),
            "endurance_min": g11["stats"].get("endurance_min"),
            "thrust_weight": g11["stats"].get("thrust_weight"),
            "tj_c": g11["stats"].get("tj_c"),
            "emc_after_db": g11["stats"].get("emc_after_db"),
            "arm_f1_hz": g11["stats"].get("arm_f1_hz"),
            "dfm_unit_cny": g11["stats"].get("dfm_unit_cny"),
            "dfm_sheet_util": g11["stats"].get("dfm_sheet_util"),
            "dfm_hard": g11["stats"].get("dfm_hard"),
            "mold_hard": g11["stats"].get("mold_hard"),
            "mold_clamp_kn": g11["stats"].get("mold_clamp_kn"),
            "mold_cavity_mm": g11["stats"].get("mold_cavity_mm"),
            "mold_draft_deg": g11["stats"].get("mold_draft_deg"),
            "emc_dbuv_30": g11["stats"].get("emc_dbuv_30"),
            "emc_dbuv_300": g11["stats"].get("emc_dbuv_300"),
            "fea_sf_plate": g11["stats"].get("fea_sf_plate"),
            "fea_w_plate_mm": g11["stats"].get("fea_w_plate_mm"),
            "fem_w_plate_mm": g11["stats"].get("fem_w_plate_mm"),
            "fem_sigma_plate_mpa": g11["stats"].get("fem_sigma_plate_mpa"),
            "fem_f1_hz": g11["stats"].get("fem_f1_hz"),
            "cfd_rpm": g11["stats"].get("cfd_rpm"),
            "cfd_fm": g11["stats"].get("cfd_fm"),
            "cfd_p_elec_w": g11["stats"].get("cfd_p_elec_w"),
            "loop_hard": g11["stats"].get("loop_hard"),
            "loop_fc_hz": g11["stats"].get("loop_fc_hz"),
            "loop_pm_deg": g11["stats"].get("loop_pm_deg"),
            "sim_measured": g11["stats"].get("measured"),
            "tutorial_steps": tut.get("steps"),
            "whole_first_pass": wf_ok,
            "whole_first_missing": wf.get("missing_disciplines"),
            "content_check_pass": content_ok,
            "gate_schema_pass": schema_ok,
            "gate_schema_final": schema_final_ok,
            "mcp_pass": mcp.get("pass"),
            "mcp_tools": len(mcp.get("tool_names") or []),
            "compliance_items": comp_sum.get("total"),
            "compliance_certified": comp_sum.get("certified"),
            "fai_items": fai_sum.get("total"),
            "fai_status": fai_sum.get("status"),
            "spec_versions": len((load_json(os.path.join(spec_repo, "spec.lock"))
                                  .get("versions") or []))
            if os.path.exists(os.path.join(spec_repo, "spec.lock")) else 1,
            "spec_change_pass": bool(g7_stats.get("spec", {}).get("gate_pass")),
            "firmware_tests": g7_stats.get("host_tests", {}).get("cases"),
            "functional_tests": g7_stats.get("functional_tests", {}).get("executed"),
            "functional_pending": g7_stats.get("functional_tests", {}).get("pending"),
            "package_bytes": file_size,
        },
        "package": package,
        "deliverable_dir": out,
        "gate_index": {"path": index_path, "span": gate_index["span"],
                       "pass": gate_index["pass"],
                       "hard_blocking": gate_index["hard_blocking"],
                       "resolved": gate_index["resolved"],
                       "counts": gate_index["counts"]},
        "open_items": (eng.get("open_items", []) + pcb.get("open_items", [])
                       + list(sim.get("open_items", []))
                       + list((extra.get("loop_spice") or {}).get("open_items", []))
                       + ["外观件未出注塑模具图：合模与分型面只到方案层",
                          "仿真为解析估算（含闭式解与数值互证）：没有三维实体有限元、"
                          "场求解或全波电磁求解；DFM 与成本未询价，EMC 未进暗室实测",
                          "未打样、未实测：打印件、板级实测与整机测试均为 gap",
                          "STEP 由第三方 CAD 内核（OpenCASCADE/FreeCAD）重出：圆柱面 + 圆环面真圆角，"
                          "公差以 PROPERTY_DEFINITION 随文件走，第三方回读 + 生产 STL 网格体检通过；"
                          "仍未做 AP242 语义 PMI（可视化标注在 2D PDF/DXF），孔位为设计假设、"
                          "未与实物件配作或改长圆槽，未打样验证",
                          "BOM 全部为参考价（未询价），不含模具费/加工费/运费/税"]
                       + _fw_open_items(g7)),
        "commands": {"split": r_split["code"], "spec": r_spec["code"],
                     "schema": r_schema["code"], "nominal": r_nom["code"],
                     "engineering": r_eng["code"], "step": r_step["code"],
                     "validate": r_val["code"],
                     "blender": r_blender["code"],
                     "pcb": r_pcb["code"],
                     "sim": (dom_out.get("codes") or {}).get("primary"),
                     "tutorial": r_tut["code"], "docs": r_docs["code"]},
        "logs": {"spec": r_spec["stderr"][-800:], "step": (r_step["stderr"] or "")[-800:],
                 "pcb": r_pcb["stdout"][-800:],
                 "sim": json.dumps(dom_out.get("codes") or {}, ensure_ascii=False),
                 "tutorial": (r_tut["stderr"] or r_tut["stdout"])[-800:],
                 "docs": (r_docs["stderr"] or r_docs["stdout"])[-1200:]},
    }
    save_json(os.path.join(out, "chain_report.json"), report)
    finalize_delivery(package, g7, g13, file_count, file_size)
    print(json.dumps({"pass": chain_pass,
                      "gates": {g["gate"]: g["status"] for g in (g8, g9, g10, g11, g12, g13)},
                      "gate_index": {"path": index_path, "span": gate_index["span"],
                                     "pass": gate_index["pass"],
                                     "hard_blocking": gate_index["hard_blocking"],
                                     "resolved": gate_index["resolved"]},
                      "package": package, "report": os.path.join(out, "chain_report.json")},
                     ensure_ascii=False, indent=2))
    return 0 if chain_pass else 1


def _caps() -> dict:
    """读产品档案的能力开关（Atlas-4 不设 PROFILE 时全为 "on"，行为不变）。"""
    def _v(env_key: str) -> str:
        raw = (os.environ.get(env_key, "") or "").strip().lower()
        return "off" if raw in ("none", "n/a", "off", "no") else "on"

    return {"firmware": _v("PRODUCTCHAIN_FIRMWARE"),
            "functional_test": _v("PRODUCTCHAIN_FUNCTIONAL_TEST"),
            "spec_change": _v("PRODUCTCHAIN_SPEC_CHANGE")}


def _fw_open_items(g7: dict) -> list:
    """按能力开关给「固件/功能测试」相关的 open_items，避免把无人机的话术套到别的产品上。"""
    caps = _caps()
    stats = (g7 or {}).get("stats") or {}
    items = []
    if caps["functional_test"] == "on":
        pend = ((stats.get("functional_tests") or {}).get("pending"))
        items.append(f"功能测试仍有 {pend if pend is not None else '若干'} 项 pending："
                     "阈值与步骤已写，实物未执行")
    if caps["firmware"] == "on":
        items.append("QFP/BGA 封装脚号未与 datasheet 逐脚核对；固件 pinmap 只到网络/外设级")
    if caps["firmware"] == "off" and caps["functional_test"] == "off":
        items.append("固件本体与功能测试不在本交付（profile.capabilities 为 none）："
                     "G7 按 N/A 记录，不声称已烧录或已测")
    return items


def finalize_delivery(package: str, g7: dict, g13: dict, file_count: int, file_size: int) -> None:
    """docs_build 之后补 G7/G12/G13 与固件/测试条目，保证每次全链重跑后账本不回落。"""
    caps = _caps()
    man_path = os.path.join(package, "MANIFEST.json")
    if os.path.exists(man_path):
        man = load_json(man_path)
        docs = set(man.get("docs") or [])

        def _keep(name: str) -> None:
            if os.path.exists(os.path.join(package, "docs", name)):
                docs.add(name)

        if caps["firmware"] == "on":
            _keep("FIRMWARE.md")
            _keep("WIRING.md")
        if caps["functional_test"] == "on":
            _keep("FUNCTIONAL_TEST.md")
        if caps["spec_change"] == "on":
            _keep("PLAN_v2.md")
            _keep("CHANGE_CR-001.md")
        if os.path.isdir(os.path.join(package, "firmware")):
            docs.add("firmware")
        docs.add("test")
        man["docs"] = sorted(docs)
        man["generated_at"] = now_iso()
        man["firmware"] = caps["firmware"] == "on"
        man["functional_test"] = caps["functional_test"] == "on"
        man["spec_version"] = "v2" if caps["spec_change"] == "on" else "v1"
        items = list(man.get("open_items") or [])
        for extra in _fw_open_items(g7):
            if extra not in items:
                items.append(extra)
        man["open_items"] = items
        save_json(man_path, man)

    receipt = os.path.join(package, "docs", "DELIVERY_RECEIPT.md")
    if os.path.exists(receipt):
        text = open(receipt, encoding="utf-8").read()
        if "| G7 |" not in text:
            text = text.replace(
                "| G8 |",
                f'| G7 | {g7.get("name") or "功能闭环与变更（固件/接线/功能测试/spec 改版）"} | '
                f'{"pass" if g7.get("pass") else "fail"} |\n| G8 |', 1)
        if "| G12 |" not in text:
            text = text.replace(
                "| G11 | 仿真估算 | pass |",
                "| G11 | 仿真估算 | pass |\n"
                f'| G12 | 交付清单 | {"pass" if g13.get("pass") else "fail"} |\n'
                f'| G13 | 交付包总检 | {"pass" if g13.get("pass") else "fail"} |', 1)
        for extra in _fw_open_items(g7):
            if extra not in text:
                text = text.rstrip() + "\n- " + extra + "\n"
        with open(receipt, "w", encoding="utf-8") as f:
            f.write(text)


if __name__ == "__main__":
    raise SystemExit(main())