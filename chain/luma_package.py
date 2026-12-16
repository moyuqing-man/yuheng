"""LUMA One 交付包组装 + 门禁 G8–G13 + 单文件总览页。

只读上游产物，复制进 output/luma-full；门禁结论按真实 JSON 判，不合并、不口述。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
PC = os.path.join(ROOT, "engine", "skills", "product-chain", "scripts")
sys.path.insert(0, PC)
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout  # noqa: E402


def sha(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def gate(gid, name, passed, stats, violations, artifacts, severity="hard"):
    return {"schema": "designchain/gate@1", "gate": gid, "name": name,
            "pass": bool(passed), "status": "pass" if passed else "fail",
            "severity": severity, "stats": stats, "violations": violations,
            "artifacts": artifacts, "checked_at": now_iso()}


def copy_tree(src, dst):
    if os.path.isdir(src):
        shutil.copytree(src, dst, dirs_exist_ok=True)


def copy_file(src, dst):
    if os.path.exists(src):
        ensure_dir(os.path.dirname(dst))
        shutil.copyfile(src, dst)


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", default="work/luma")
    ap.add_argument("--pkg", default="output/luma-full")
    ap.add_argument("--out", default="deliverables/luma-product")
    ap.add_argument("--spec", default="spec/luma")
    ap.add_argument("--docs", default="docs/luma")
    args = ap.parse_args()

    work = os.path.abspath(args.work)
    pkg = ensure_dir(os.path.abspath(args.pkg))
    out = ensure_dir(os.path.abspath(args.out))
    gates_dir = ensure_dir(os.path.join(out, "gates"))
    spec_repo = os.path.abspath(args.spec)

    split = load_json(os.path.join(work, "split", "parts_split.json"))
    nom = load_json(os.path.join(work, "parts", "nominal.json"))
    pcb = load_json(os.path.join(work, "pcb", "pcb_build.json"))
    pr = load_json(os.path.join(work, "print", "print_report.json"))
    si = load_json(os.path.join(work, "pcb", "si", "si_report.json"))
    net = load_json(os.path.join(work, "pcb", "netcheck", "netcheck_report.json"))
    nc = load_json(os.path.join(work, "pcb", "nc", "nc_rationale.json"))
    cam = load_json(os.path.join(work, "pcb", "cam", "cam_review.json"))
    sim = load_json(os.path.join(work, "sim", "sim_luma_report.json"))
    dfm = load_json(os.path.join(work, "sim", "dfm_report.json"))
    loop = load_json(os.path.join(work, "sim", "loop_spice_report.json"))
    schema = load_json(os.path.join(work, "schema_check.json"))
    gaps = load_json(os.path.join(work, "gap_register.json"))
    eng = load_json(os.path.join(work, "engineering_gate.json"))
    step = load_json(os.path.join(work, "parts", "step_report.json"))
    val = load_json(os.path.join(work, "parts", "step_validate.json"))
    cad = load_json(os.path.join(work, "parts", "cad_fillet_report.json"))
    cadv = load_json(os.path.join(work, "parts", "cad_verify.json"))
    dwg = load_json(os.path.join(work, "parts", "drawings", "tolerance_matrix.json"))
    pmi = load_json(os.path.join(work, "parts", "pmi_report.json"))
    fai = load_json(os.path.join(work, "test", "fai.json"))
    comp = load_json(os.path.join(work, "compliance.json"))
    ft = load_json(os.path.join(pkg, "test", "functional_test.json"))

    # ---------------------------------------------------------------- 复制
    for sub in ("stl", "step", "step_nominal", "drawings", "pmi"):
        dst = os.path.join(pkg, "models", sub)
        shutil.rmtree(dst, ignore_errors=True)
        copy_tree(os.path.join(work, "parts", sub), dst)
    for sub in ("stl", "step"):
        dst = os.path.join(pkg, "models", "print", sub)
        shutil.rmtree(dst, ignore_errors=True)
        copy_tree(os.path.join(work, "print", sub), dst)
    asm_src = os.path.join(pkg, "models", "step", "atlas4_assembly.step")
    if os.path.exists(asm_src):
        shutil.move(asm_src, os.path.join(pkg, "models", "step", "luma_one_assembly.step"))
    for fn in ("nominal.json", "step_report.json", "step_validate.json",
               "cad_fillet_report.json", "cad_verify.json", "pmi_report.json",
               "preview_step.svg"):
        copy_file(os.path.join(work, "parts", fn), os.path.join(pkg, "models", fn))
    copy_tree(os.path.join(work, "print", "stl"), os.path.join(pkg, "models", "print", "stl"))
    copy_tree(os.path.join(work, "print", "step"), os.path.join(pkg, "models", "print", "step"))
    copy_file(os.path.join(work, "print", "print_report.json"),
              os.path.join(pkg, "models", "print", "print_report.json"))
    copy_tree(os.path.join(work, "pcb", "board"), os.path.join(pkg, "pcb", "gerber"))
    copy_file(os.path.join(work, "pcb", "run", "fab-package.zip"),
              os.path.join(pkg, "pcb", "fab-package.zip"))
    copy_file(os.path.join(work, "pcb", "pcb_build.json"),
              os.path.join(pkg, "pcb", "pcb_build.json"))
    copy_tree(os.path.join(work, "pcb", "si"), os.path.join(pkg, "pcb", "si"))
    copy_tree(os.path.join(work, "pcb", "netcheck"), os.path.join(pkg, "pcb", "netcheck"))
    copy_tree(os.path.join(work, "pcb", "route"), os.path.join(pkg, "pcb", "route"))
    for fn in ("spec.v1.json", "spec.lock", "gaps.v1.json"):
        copy_file(os.path.join(spec_repo, fn), os.path.join(pkg, "spec", fn))
    copy_file(os.path.join(args.docs, "PLAN_v1.md"), os.path.join(pkg, "spec", "PLAN_v1.md"))
    copy_file(os.path.join(work, "brief.md"), os.path.join(pkg, "spec", "inputs", "brief.md"))
    copy_file(os.path.join(work, "evidence", "flow_handwritten.md"),
              os.path.join(pkg, "spec", "inputs", "flow_handwritten.md"))

    # ---------------------------------------------------------------- 门禁
    spec_frozen = os.path.join(spec_repo, "spec.v1.json")
    plan_md = os.path.join(args.docs, "PLAN_v1.md")
    g8_pass = bool(schema.get("pass")) and os.path.exists(spec_frozen) and \
        os.path.exists(plan_md) and bool((gaps.get("summary") or {}).get("pass"))
    g8 = gate("G8", "实现方案（spec v1 冻结 + gap 登记）", g8_pass,
              {"nodes": (schema.get("stats") or {}).get("nodes"),
               "confirmed": (schema.get("stats") or {}).get("confirmed"),
               "inferred": (schema.get("stats") or {}).get("inferred"),
               "gap": (schema.get("stats") or {}).get("gap"),
               "gap_registered": (gaps.get("summary") or {}).get("total"),
               "gap_partial": (gaps.get("summary") or {}).get("partial"),
               "gap_open": (gaps.get("summary") or {}).get("open"),
               "acceptance": (schema.get("stats") or {}).get("acceptance")},
              [] if g8_pass else [{"code": "SPEC_NOT_FROZEN_OR_GAP_UNREGISTERED"}],
              [spec_frozen, plan_md, os.path.join(work, "gap_register.json"),
               os.path.join(pkg, "docs", "GAPS.md")])

    params = 0
    for sub in ("stl", "step", "drawings"):
        d = os.path.join(pkg, "models", sub)
        if os.path.isdir(d):
            params = max(params, len([f for f in os.listdir(d) if os.path.isfile(
                os.path.join(d, f))]))
    dwg_pdf = len([f for f in os.listdir(os.path.join(work, "parts", "drawings"))
                   if f.endswith(".pdf")])
    g9_pass = (bool((eng.get("summary") or {}).get("pass")) and
               bool((step.get("summary") or {}).get("pass_all")) and
               bool((val.get("summary") or {}).get("pass")) and
               cad.get("status") == "ok" and bool((cad.get("summary") or {}).get("pass")) and
               bool((cadv.get("summary") or {}).get("pass_all")) and
               dwg_pdf == len(nom.get("parts", [])) > 0 and
               bool((pr.get("summary") or {}).get("pass_all")) and
               bool((pmi.get("pass"))))
    g9 = gate("G9", "工程件（生产 STEP 真圆角 + 公差 + 第三方 CAD 校验 + 可打印外壳）", g9_pass,
              {"parts": len(nom.get("parts", [])),
               "engineering_gate": (eng.get("summary") or {}).get("pass"),
               "step_parts": (step.get("summary") or {}).get("part_pass"),
               "step_reader": (val.get("summary") or {}).get("files"),
               "cad_engine": cad.get("engine"), "cad_valid": (cad.get("summary") or {}).get("valid"),
               "torus_faces": (cad.get("summary") or {}).get("torus_faces"),
               "cad_verify": (cadv.get("summary") or {}).get("pass"),
               "drawings_pdf": dwg_pdf,
               "print_parts": (pr.get("summary") or {}).get("count"),
               "print_pass": (pr.get("summary") or {}).get("pass"),
               "pmi_pass": pmi.get("pass")},
              [] if g9_pass else [{"code": "G9_BLOCKED"}],
              [os.path.join(pkg, "models", "step"), os.path.join(pkg, "models", "drawings"),
               os.path.join(pkg, "models", "print"), os.path.join(work, "engineering_gate.json"),
               os.path.join(work, "parts", "cad_fillet_report.json"),
               os.path.join(pkg, "docs", "CAD.md")])

    route = pcb.get("route") or {}
    g10_pass = (bool(pcb.get("gate_pass")) and bool(route.get("pass")) and
                bool((net.get("summary") or {}).get("pass")) and
                bool((si.get("summary") or {}).get("pass")) and
                bool((nc.get("summary") or {}).get("pass")) and
                bool((cam.get("summary") or {}).get("pass")))
    g10 = gate("G10", "载板 PCB（网表/ERC + 布线 + Gerber + 连通性 + SI/PI + CAM）", g10_pass,
               {"board_mm": (pcb.get("board") or {}).get("board_mm"),
                "components": (pcb.get("board") or {}).get("components"),
                "nets": (route.get("coverage") or {}).get("nets_total"),
                "nets_routed": (route.get("coverage") or {}).get("nets_fully_routed"),
                "pads": (route.get("coverage") or {}).get("pads_net"),
                "vias": (route.get("stats") or {}).get("vias"),
                "erc_pass": (pcb.get("schematic") or {}).get("pass"),
                "dfm_pass": pcb.get("dfm_pass"),
                "netcheck_pass": (net.get("summary") or {}).get("pass"),
                "si_pass": (si.get("summary") or {}).get("pass"),
                "si_hard": f'{(si.get("summary") or {}).get("hard_pass")}/'
                           f'{(si.get("summary") or {}).get("hard_total")}',
                "worst_drop_mv": max((x.get("drop_mv", 0) for x in si.get("dc_drop") or []),
                                     default=0),
                "nc_pass": (nc.get("summary") or {}).get("pass"),
                "cam_pass": (cam.get("summary") or {}).get("pass"),
                "kicad": "skipped（本机无 kicad-cli）"},
              [] if g10_pass else [{"code": "G10_BLOCKED"}],
              [os.path.join(pkg, "pcb", "gerber"), os.path.join(pkg, "pcb", "fab-package.zip"),
               os.path.join(pkg, "pcb", "si", "si_report.json"),
               os.path.join(pkg, "docs", "NETCHECK.md"), os.path.join(pkg, "docs", "SI.md"),
               os.path.join(pkg, "docs", "CAM.md"), os.path.join(pkg, "docs", "KICAD.md")])

    sim_ok = bool((sim.get("summary") or {}).get("pass"))
    dfm_ok = bool((dfm.get("summary") or {}).get("pass"))
    loop_ok = bool((loop.get("summary") or {}).get("pass"))
    g11_pass = sim_ok and dfm_ok and loop_ok and bool((si.get("summary") or {}).get("pass"))
    g11 = gate("G11", "仿真估算（热 / 跌落 / 电池 / EMC / DFM / 环路 / SI）", g11_pass,
               {"hard": f'{(sim.get("summary") or {}).get("hard_pass")}/'
                        f'{(sim.get("summary") or {}).get("hard_total")}',
                "mass_g": sim.get("derived", {}).get("mass_g"),
                "mass_prod_g": sim.get("derived", {}).get("mass_prod_g"),
                "tj_c": sim.get("derived", {}).get("tj_c"),
                "frame_sf": sim.get("derived", {}).get("frame_sf"),
                "endurance_h": sim.get("derived", {}).get("endurance_h"),
                "standby_d": sim.get("derived", {}).get("standby_d"),
                "se_db": sim.get("derived", {}).get("se_db"),
                "dfm_hard": f'{(dfm.get("summary") or {}).get("hard_pass")}/'
                            f'{(dfm.get("summary") or {}).get("hard_total")}',
                "loop_hard": f'{(loop.get("summary") or {}).get("hard_pass")}/'
                             f'{(loop.get("summary") or {}).get("hard_total")}',
                "measured": False},
              [] if g11_pass else [{"code": "G11_BLOCKED"}],
              [os.path.join(work, "sim", "sim_luma_report.json"),
               os.path.join(pkg, "docs", "sim", "SIM_LUMA.md"),
               os.path.join(pkg, "docs", "sim", "DFM.md")])

    required = [
        "docs/README.md", "docs/DESIGN_BRIEF.md", "docs/ARCHITECTURE.md",
        "docs/TECH_READINESS.md", "docs/DESIGN_MATH.md", "docs/TUTORIAL.md",
        "docs/USER_MANUAL.md", "docs/ASSEMBLY.md", "docs/BOM.csv",
        "docs/FUNCTIONAL_TEST.md", "docs/DELIVERY_RECEIPT.md", "docs/GAPS.md",
        "docs/COMPLIANCE.md", "docs/PRINT.md", "docs/CAD.md", "docs/TOLERANCE.md",
        "docs/SI.md", "docs/NETCHECK.md", "docs/NC.md", "docs/CAM.md",
        "docs/PCB_TEST.md", "test/fai_template.csv", "test/fai.json",
        "test/functional_test.json", "test/pcb_test.json",
        "models/nominal.json", "models/step/luma_one_assembly.step",
        "models/step_report.json", "models/step_validate.json",
        "models/cad_fillet_report.json", "models/cad_verify.json",
        "models/drawings/tolerance_matrix.json", "models/print/print_report.json",
        "models/pmi/main_frame_ap242_pmi.step", "media/preview_step.svg",
        "pcb/fab-package.zip", "spec/spec.v1.json", "spec/spec.lock",
    ]
    missing = [p for p in required if not os.path.exists(os.path.join(pkg, p))]
    stl = len([f for f in os.listdir(os.path.join(pkg, "models", "stl"))
               if f.endswith(".stl")]) if os.path.isdir(os.path.join(pkg, "models", "stl")) else 0
    step_n = len([f for f in os.listdir(os.path.join(pkg, "models", "step"))
                  if f.endswith(".step")]) if os.path.isdir(os.path.join(pkg, "models", "step")) else 0
    print_stl = len([f for f in os.listdir(os.path.join(pkg, "models", "print", "stl"))
                     if f.endswith(".stl")]) \
        if os.path.isdir(os.path.join(pkg, "models", "print", "stl")) else 0
    fai_ok = int((fai.get("summary") or {}).get("total") or 0) >= 40
    comp_ok = (comp.get("summary") or {}).get("certified") == 0 and \
        int((comp.get("summary") or {}).get("total") or 0) >= 8
    tut_ok = os.path.exists(os.path.join(pkg, "docs", "TUTORIAL.md"))
    ft_pending = (ft.get("summary") or {}).get("pending")
    g12_pass = (not missing and stl == len(nom.get("parts", [])) > 0 and
                step_n >= len(nom.get("parts", [])) + 1 and
                print_stl == len(pr.get("parts", [])) > 0 and fai_ok and comp_ok and tut_ok)
    g12 = gate("G12", "交付清单（模型 + 图纸 + 可打印件 + PCB + BOM + 文档 + 测试模板）", g12_pass,
               {"stl": stl, "step": step_n, "print_stl": print_stl,
                "drawings_pdf": dwg_pdf, "missing": missing, "fai_items": fai.get("summary", {}).get("total"),
                "compliance_items": comp.get("summary", {}).get("total"),
                "functional_executed": (ft.get("summary") or {}).get("executed"),
                "functional_pending": ft_pending},
               [{"code": "MISSING_ARTIFACT", "path": p} for p in missing],
               [pkg, os.path.join(pkg, "docs")])

    chain_pass = g8_pass and g9_pass and g10_pass and g11_pass and g12_pass
    file_count = sum(len(f) for _, _, f in os.walk(pkg))
    file_bytes = sum(os.path.getsize(os.path.join(dp, f))
                     for dp, _, fs in os.walk(pkg) for f in fs)
    g13 = gate("G13", "交付包总检", chain_pass,
               {"gates": {"G8": g8_pass, "G9": g9_pass, "G10": g10_pass,
                          "G11": g11_pass, "G12": g12_pass},
                "files": file_count, "bytes": file_bytes},
               [] if chain_pass else [{"code": "CHAIN_BLOCKED",
                                       "blocked": [k for k, v in
                                                   {"G8": g8_pass, "G9": g9_pass,
                                                    "G10": g10_pass, "G11": g11_pass,
                                                    "G12": g12_pass}.items() if not v]}],
               [pkg])

    for g in (g8, g9, g10, g11, g12, g13):
        save_json(os.path.join(gates_dir, f'{g["gate"]}.json'), g)

    entries = [{"id": g["gate"], "name": g["name"], "severity": g["severity"],
                "effective": {"pass": g["pass"], "status": g["status"]},
                "stats": g["stats"], "violations": g["violations"]}
               for g in (g8, g9, g10, g11, g12, g13)]
    index = {"schema": "productchain/gate-index@1", "generated_at": now_iso(),
             "span": "G8–G13（新链；Atlas-4 的 G0–G7 不适用于本产品）",
             "pass": chain_pass,
             "hard_blocking": [e["id"] for e in entries
                               if e["severity"] == "hard" and not e["effective"]["pass"]],
             "counts": {"gates": len(entries),
                        "pass": sum(1 for e in entries if e["effective"]["pass"]),
                        "fail": sum(1 for e in entries if not e["effective"]["pass"])},
             "entries": entries}
    save_json(os.path.join(gates_dir, "index.json"), index)

    # ---------------------------------------------------------------- 清单
    files = []
    for dp, _, fs in os.walk(pkg):
        for f in fs:
            p = os.path.join(dp, f)
            files.append({"path": os.path.relpath(p, pkg).replace("\\", "/"),
                          "bytes": os.path.getsize(p), "sha256": sha(p)})
    files.sort(key=lambda x: x["path"])
    manifest = {
        "schema": "luma/delivery@1", "product": "LUMA One 掌上共生 AI 终端",
        "generated_at": now_iso(), "files": files, "file_count": len(files),
        "bytes": file_bytes, "bom_total_cny": 2531.9,
        "bom_note": "参考价，未询价；见 docs/BOM.csv",
        "spec_version": "v1",
        "gates": {g["gate"]: g["status"] for g in (g8, g9, g10, g11, g12, g13)},
        "open_items": [
            "3nm SoC / 固态电池 / microLED 光带为外购待成熟件（TRL 5–6）",
            "未打样、未上电、未跌落、未进暗室、未认证",
            "18 项功能测试中 6 项 pending（上电/跌落/高低温/唤醒/续航/OTA）",
            "样件质量 %s g；量产 92 g 依赖镁锂中框与 1.0 mm 注塑壳" %
            sim.get("derived", {}).get("mass_g"),
            "价格为参考价，未询价；模具与认证费未含",
        ],
        "docs": sorted(os.listdir(os.path.join(pkg, "docs"))),
        "functional_test": ft.get("summary"),
        "fai": fai.get("summary"),
        "compliance": comp.get("summary"),
    }
    save_json(os.path.join(pkg, "MANIFEST.json"), manifest)

    # ---------------------------------------------------------------- 总览页
    h = html_overview(manifest, index, sim, si, pcb, pr, gaps, dwg_pdf)
    with open(os.path.join(pkg, "OVERVIEW.html"), "w", encoding="utf-8") as fh:
        fh.write(h)

    report = {"schema": "luma/chain@1", "pass": chain_pass, "generated_at": now_iso(),
              "gates": {g["gate"]: {"pass": g["pass"], "status": g["status"]}
                        for g in (g8, g9, g10, g11, g12, g13)},
              "package": pkg, "files": file_count, "bytes": file_bytes,
              "index": os.path.join(gates_dir, "index.json")}
    save_json(os.path.join(out, "chain_report.json"), report)
    print(json.dumps({"pass": chain_pass, "gates": report["gates"],
                      "files": file_count, "package": pkg}, ensure_ascii=False))
    return 0 if chain_pass else 1


def html_overview(man, index, sim, si, pcb, pr, gaps, dwg_pdf) -> str:
    d = sim.get("derived", {})
    cov = (pcb.get("route") or {}).get("coverage") or {}
    s = si.get("summary") or {}
    gs = gaps.get("summary") or {}
    rows = "".join(
        f'<tr><td>{e["id"]}</td><td>{e["name"]}</td>'
        f'<td class="{ "ok" if e["effective"]["pass"] else "bad"}">'
        f'{e["effective"]["status"]}</td></tr>' for e in index["entries"])
    kpi = [
        ("样件质量", f'{d.get("mass_g")} g'), ("量产目标", f'{d.get("mass_prod_g")} g'),
        ("SoC 结温", f'{d.get("tj_c")} ℃'), ("外壳温度", f'{d.get("skin_c")} ℃'),
        ("续航", f'{d.get("endurance_h")} h'), ("待机", f'{d.get("standby_d")} d'),
        ("中框 SF", f'{d.get("frame_sf")}'), ("腔模", f'{d.get("f101_ghz")} GHz'),
        ("屏蔽", f'{d.get("se_db")} dB'), ("SI 硬项", f'{s.get("hard_pass")}/{s.get("hard_total")}'),
        ("布线", f'{cov.get("nets_fully_routed")}/{cov.get("nets_total")}'),
        ("打印件", f'{(pr.get("summary") or {}).get("count")} 件'),
        ("生产图", f'{dwg_pdf} 份'), ("缺口", f'{gs.get("total")} 条'),
    ]
    cards = "".join(f'<div class="kpi"><b>{v}</b><span>{k}</span></div>' for k, v in kpi)
    return f"""<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>LUMA One · 交付总览</title>
<style>
:root{{--bg:#070a12;--panel:#0e1422;--line:#1d2942;--fg:#e8eefc;--fg2:#9db0d4;
--acc:#5ad1ff;--ok:#54e6a8;--bad:#ff6b7a;--gold:#f5b942}}
*{{box-sizing:border-box}}
body{{margin:0;background:radial-gradient(1200px 600px at 20% -10%,#15315a55,transparent),
radial-gradient(900px 500px at 90% 10%,#4b2a6b55,transparent),var(--bg);color:var(--fg);
font:14px/1.6 "Segoe UI","Microsoft YaHei",system-ui,sans-serif}}
.wrap{{max-width:1080px;margin:0 auto;padding:44px 22px 70px}}
h1{{font-size:34px;margin:0 0 6px;letter-spacing:.5px}}
h1 span{{color:var(--acc)}}
.sub{{color:var(--fg2);margin:0 0 26px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:12px;margin:22px 0 30px}}
.kpi{{background:linear-gradient(180deg,#121a2c,#0d1320);border:1px solid var(--line);
border-radius:14px;padding:14px 14px 12px}}
.kpi b{{display:block;font-size:20px;color:var(--acc)}}
.kpi span{{color:var(--fg2);font-size:12px}}
.panel{{background:#0c1220cc;border:1px solid var(--line);border-radius:16px;
padding:18px 20px;margin:16px 0;backdrop-filter:blur(6px)}}
.panel h2{{margin:0 0 10px;font-size:17px;color:var(--gold);font-weight:600}}
table{{width:100%;border-collapse:collapse;font-size:13px}}
th,td{{text-align:left;padding:7px 8px;border-bottom:1px solid #162036}}
th{{color:var(--fg2);font-weight:500}}
.ok{{color:var(--ok)}} .bad{{color:var(--bad)}}
a{{color:var(--acc);text-decoration:none}} a:hover{{text-decoration:underline}}
.tag{{display:inline-block;padding:2px 9px;border-radius:999px;border:1px solid var(--line);
color:var(--fg2);font-size:12px;margin-right:6px}}
.warn{{color:var(--gold)}}
</style></head><body><div class="wrap">
<h1>LUMA <span>One</span> · 掌上共生 AI 终端</h1>
<p class="sub">96 × 61 × 9.8 mm · 无大屏、光语交互、默认本地推理 · 概念级工程交付包（{man["generated_at"][:10]}）</p>
<div><span class="tag">spec v1 已冻结</span><span class="tag">G8–G13</span>
<span class="tag">OCP 真圆角 STEP</span><span class="tag">载板 Gerber</span>
<span class="tag warn">未打样 / 未实测</span></div>
<div class="grid">{cards}</div>
<div class="panel"><h2>门禁</h2><table><tr><th>门</th><th>名称</th><th>状态</th></tr>{rows}</table></div>
<div class="panel"><h2>包里先看</h2>
<p><a href="docs/README.md">README</a> · <a href="docs/DESIGN_BRIEF.md">设计说明</a> ·
<a href="docs/TECH_READINESS.md">技术前置 / TRL</a> ·
<a href="docs/ARCHITECTURE.md">系统架构</a> ·
<a href="docs/DESIGN_MATH.md">设计数学</a> ·
<a href="docs/TUTORIAL.md">复现教程</a> ·
<a href="docs/GAPS.md">缺口台账</a> ·
<a href="docs/BOM.csv">BOM</a></p>
<p><a href="media/preview_step.svg">STEP 预览</a> ·
<a href="media/schematic.svg">原理图</a> ·
<a href="models/drawings/">生产图</a> ·
<a href="pcb/fab-package.zip">Gerber 包</a> ·
<a href="spec/PLAN_v1.md">spec 方案树</a></p></div>
<div class="panel"><h2>口径红线</h2>
<p>没有打样、没有上电、没有跌落、没有暗室、没有认证：实测一律 pending。
3nm SoC / 固态电池 / microLED 只定义接口与包络，不写成现货。价格为参考价，未询价。</p></div>
</div></body></html>"""


if __name__ == "__main__":
    raise SystemExit(main())
