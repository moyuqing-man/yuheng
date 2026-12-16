"""命令行入口实现。"""

from __future__ import annotations

import argparse
import json
import shutil
import sys
from pathlib import Path

from . import __version__, env, geom, physics, report, rules, spec as spec_mod
from .io_mesh import MeshError, load_mesh


def _print_calcs(items):
    for it in items:
        print(f"- {it['name']}: {it['result']} {it.get('unit', '')}　[{it['type']}]")


def cmd_env(_args):
    return env.main()


def cmd_init(args):
    work = Path(args.workdir)
    work.mkdir(parents=True, exist_ok=True)
    assets = rules.ASSETS
    target_spec = work / "spec.json"
    if target_spec.exists() and not args.force:
        print(f"已存在 {target_spec}，如需覆盖请加 --force")
        return 1
    shutil.copyfile(assets / "spec-card.example.json", target_spec)
    shutil.copyfile(assets / "calc.example.json", work / "calc.json")

    data = json.loads(target_spec.read_text(encoding="utf-8"))
    data["process"] = args.process or data["process"]
    data["material"] = args.material or data["material"]
    target_spec.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
    (work / "models").mkdir(exist_ok=True)
    print(f"已初始化: {target_spec}")
    print("下一步: 把 STL/OBJ 放进 models/ 并修改 spec.json 的 model 字段，然后运行 check")
    return 0


def cmd_geom(args):
    verts, faces = load_mesh(args.model)
    profile = rules.load_profiles()[args.process]
    metrics = geom.analyze(verts, faces, samples=args.samples, overhang_deg=profile.get("max_overhang_deg", 45))
    findings = rules.geometry_findings(metrics, profile)
    payload = {"model": str(args.model), "process": args.process, "metrics": metrics, "findings": findings}
    if args.out:
        Path(args.out).write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"verdict": "FAIL" if any(f["level"] == "fail" for f in findings) else "PASS",
                      "metrics": metrics}, ensure_ascii=False, indent=2))
    for f in findings:
        print(f"[{f['level'].upper()}] {f['gate']} {f['rule']}: {f['message']}")
    return 0 if not any(f["level"] == "fail" for f in findings) else 1


def cmd_calc(args):
    payload = json.loads(Path(args.file).read_text(encoding="utf-8")) if args.file != "-" else json.load(sys.stdin)
    items = physics.run_all(payload)
    print(json.dumps(items, ensure_ascii=False, indent=2))
    _print_calcs(items)
    return 0


def _run_calcs(spec, calc_path):
    if calc_path:
        return physics.run_all(json.loads(Path(calc_path).read_text(encoding="utf-8")))
    if spec.get("calcs"):
        return physics.run_all({"calcs": spec["calcs"]})
    budget = spec.get("error_budget")
    allowance = spec.get("accuracy", {}).get("allowable_drift_um")
    if budget and allowance:
        return physics.run_all({"calcs": [{"name": "误差预算", "type": "error_budget",
                                           "inputs": {"allowance_um": allowance, "items": budget}}]})
    return []


def cmd_spec(args):
    data = spec_mod.load_spec(args.file)
    findings = spec_mod.validate_spec(data) + spec_mod.interface_findings(data)
    for f in findings:
        print(f"[{f['level'].upper()}] {f['gate']} {f['rule']}: {f['message']}")
    return 1 if any(f["level"] == "fail" for f in findings) else 0


def cmd_check(args):
    spec_path = Path(args.spec).resolve()
    data = spec_mod.load_spec(spec_path)
    findings = []
    findings += spec_mod.validate_spec(data)
    findings += spec_mod.interface_findings(data)

    materials = rules.load_materials()
    profiles = rules.load_profiles()
    profile = profiles.get(data.get("process"))

    if profile:
        findings += rules.capability_findings(data, profile, materials)
    findings += rules.sourcing_findings(data)
    findings += rules.inspect_findings(data)

    metrics = None
    model_path = Path(data.get("model", ""))
    if not model_path.is_absolute():
        model_path = spec_path.parent / model_path
    if profile and model_path.exists():
        try:
            verts, faces = load_mesh(model_path)
            metrics = geom.analyze(verts, faces, samples=args.samples,
                                   overhang_deg=profile.get("max_overhang_deg", 45))
            findings += rules.geometry_findings(metrics, profile)
        except (MeshError, geom.GeometryError) as exc:
            findings.append(rules.finding("G2", "mesh", "fail", f"几何读取/体检失败: {exc}"))
    else:
        findings.append(rules.finding("G2", "model", "fail", f"模型不存在或工艺未定义: {model_path}"))

    calcs = [] if args.no_physics else _run_calcs(data, args.calcs)
    findings += report.physics_findings(calcs, data, materials)

    result = report.build(data, metrics, findings, calcs)
    out_dir = Path(args.out) if args.out else spec_path.parent
    paths = report.write(result, out_dir)

    print(f"== {result['part_id']} · {result['verdict']} ==")
    for gate in result["gates"]:
        print(f"  {gate['id']} {gate['label']}: {gate['status'].upper()}")
        for f in gate["findings"]:
            if f["level"] in ("fail", "warn"):
                print(f"    - [{f['level']}] {f['message']}")
    for p in paths:
        print(f"报告: {p}")
    return 0 if result["deliverable"] else 1


def build_parser():
    p = argparse.ArgumentParser(
        prog="partgate",
        description="AI 自定义零件的可制造性硬门禁（几何 / 工艺 / 物理 / 检验）")
    p.add_argument("--version", action="version", version=f"partgate {__version__}")
    sub = p.add_subparsers(dest="cmd", required=True)

    sub.add_parser("env", help="依赖自检").set_defaults(func=cmd_env)

    sp = sub.add_parser("init", help="创建规格卡与计算文件")
    sp.add_argument("workdir")
    sp.add_argument("--process", default=None)
    sp.add_argument("--material", default=None)
    sp.add_argument("--force", action="store_true")
    sp.set_defaults(func=cmd_init)

    sp = sub.add_parser("spec", help="仅校验规格卡 G0/G1")
    sp.add_argument("file")
    sp.set_defaults(func=cmd_spec)

    sp = sub.add_parser("geom", help="仅做几何体检 G2/G3")
    sp.add_argument("model")
    sp.add_argument("--process", default="cnc_aluminum")
    sp.add_argument("--samples", type=int, default=400)
    sp.add_argument("--out", default=None)
    sp.set_defaults(func=cmd_geom)

    sp = sub.add_parser("calc", help="运行闭式物理计算")
    sp.add_argument("file", help="calc JSON 路径，- 表示 stdin")
    sp.set_defaults(func=cmd_calc)

    sp = sub.add_parser("check", help="跑全部门禁并生成报告（失败返回码 1）")
    sp.add_argument("spec")
    sp.add_argument("--calcs", default=None)
    sp.add_argument("--samples", type=int, default=400)
    sp.add_argument("--out", default=None)
    sp.add_argument("--no-physics", action="store_true")
    sp.set_defaults(func=cmd_check)
    return p


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except (MeshError, geom.GeometryError, ValueError, KeyError, json.JSONDecodeError) as exc:
        print(f"[ERROR] {exc}", file=sys.stderr)
        return 2