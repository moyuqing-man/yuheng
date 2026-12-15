"""步骤 0/9：整链编排与自测。

run      : env_check → intake → lib_audit(可选) → gerber_check → dfm → render → gate → package
selftest : 现场生成一块 100x80mm 的两层板，跑完整链，再故意做错一次，确认门禁真的会拦。
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def run_step(name, script, argv, record):
    cmd = [sys.executable, str(HERE / script), *argv]
    proc = subprocess.run(cmd, cwd=str(HERE), capture_output=True, text=True)
    record.append({
        "step": name,
        "cmd": " ".join([script, *argv]),
        "code": proc.returncode,
        "stdout": proc.stdout.strip()[-2000:],
        "stderr": proc.stderr.strip()[-2000:],
    })
    print(f"[{name}] exit={proc.returncode}")
    return proc.returncode


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--input", help="工程目录 / Gerber 目录")
    ap.add_argument("--profile", help="fab profile JSON/YAML")
    ap.add_argument("--parts", default=None, help="parts.json（可选）")
    ap.add_argument("--waivers", default=None, help="waivers.json（可选）")
    ap.add_argument("--run-dir", default=None)
    ap.add_argument("--zip", default=None)
    ap.add_argument("--skip-render", action="store_true")
    ap.add_argument("--keep-going", action="store_true", help="阶段失败后继续跑，汇总所有问题")
    ap.add_argument("selftest", nargs="?", const="run", default="run", choices=["run", "selftest"])
    args = ap.parse_args()

    if args.selftest == "selftest":
        sys.exit(selftest())
    if not (args.input and args.profile):
        ap.error("--input 与 --profile 必填（或用 selftest）")

    run = Path(args.run_dir or (HERE.parent / "runs" / Path(args.input).name)).resolve()
    run.mkdir(parents=True, exist_ok=True)
    zip_path = args.zip or str(run / "fab-package.zip")
    record = []

    steps = [
        ("env", "env_check.py", ["--out", str(run / "env.json")]),
        ("intake", "intake.py", ["--input", args.input, "--profile", args.profile,
                                 "--out", str(run / "intake.json")]),
    ]
    hard_steps = {"env", "intake"}

    code = 0
    for name, script, argv in steps:
        code = run_step(name, script, argv, record)
        if code != 0 and name in hard_steps and not args.keep_going:
            break
    if code == 2 and not args.keep_going:
        return finish(run, record, code)

    if args.parts:
        c = run_step("lib_audit", "lib_audit.py",
                     ["--parts", args.parts, "--out", str(run / "lib_audit.json")], record)
        if c != 0 and not args.keep_going:
            return finish(run, record, 2)

    c = run_step("gerber", "gerber_check.py",
                 ["--input", args.input, "--out", str(run / "gerber_check.json")], record)
    if c != 0 and not args.keep_going:
        return finish(run, record, 2)

    c = run_step("dfm", "dfm_check.py",
                 ["--gerber", str(run / "gerber_check.json"), "--profile", args.profile,
                  "--out", str(run / "dfm.json")], record)
    if c != 0 and not args.keep_going:
        return finish(run, record, 2)

    if not args.skip_render:
        c = run_step("render", "render_preview.py",
                     ["--input", args.input, "--out", str(run / "render")], record)
        if c != 0 and not args.keep_going:
            return finish(run, record, 2)

    gate_argv = ["--run-dir", str(run), "--profile", args.profile,
                 "--out", str(run / "gates.json")]
    if args.waivers:
        gate_argv += ["--waivers", args.waivers]
    c = run_step("gate", "gate.py", gate_argv, record)

    if c == 0:
        c = run_step("package", "package.py",
                     ["--run-dir", str(run), "--profile", args.profile, "--out", zip_path], record)
    else:
        record.append({"step": "package", "code": 1, "stdout": "门禁未通过，按策略拒绝打包",
                       "stderr": ""})
        print("[package] 跳过：门禁未通过")

    finish(run, record, 0 if c == 0 else 1)


def finish(run: Path, record, code):
    report = {
        "run": str(run),
        "pass": code == 0,
        "steps": record,
        "failed": [r["step"] for r in record if r.get("code") not in (0, None)],
    }
    out = run / "pipeline_report.json"
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"pass": report["pass"], "failed": report["failed"], "report": str(out)},
                     ensure_ascii=False, indent=2))
    sys.exit(code)


# ---------------------------------------------------------------- selftest


def _gerber(path: Path, apertures, body):
    head = ["%FSLAX46Y46*%", "%MOMM*%"]
    for code, spec in apertures.items():
        head.append(f"%ADD{code}{spec}*%")
    path.write_text("\n".join(head + body + ["M02*"]), encoding="utf-8")


def _mm(v):
    return int(round(v * 1_000_000))


def build_board(root: Path, thin_trace=False):
    root.mkdir(parents=True, exist_ok=True)
    pads = [("X{}Y{}D03*".format(_mm(x), _mm(y))) for x, y in
            [(20, 20), (30, 20), (40, 20), (50, 20), (60, 20)]]

    body_top = ["D10*", f"X{_mm(10)}Y{_mm(50)}D02*", f"X{_mm(90)}Y{_mm(50)}D01*",
                "D11*"] + pads
    body_top += ["D12*", f"X{_mm(10)}Y{_mm(60)}D02*", f"X{_mm(90)}Y{_mm(60)}D01*"]
    if thin_trace:
        body_top += ["D13*", f"X{_mm(10)}Y{_mm(70)}D02*", f"X{_mm(60)}Y{_mm(70)}D01*"]
    _gerber(root / "board-F_Cu.gtl",
            {10: "C,0.250000", 11: "R,1.500000X1.000000", 12: "C,0.400000", 13: "C,0.100000"},
            body_top)

    _gerber(root / "board-B_Cu.gbl",
            {10: "C,0.300000", 11: "R,1.500000X1.000000"},
            ["D10*", f"X{_mm(15)}Y{_mm(15)}D02*", f"X{_mm(85)}Y{_mm(15)}D01*",
             "D11*"] + pads)

    _gerber(root / "board-F_Mask.gts", {10: "C,1.700000"},
            ["D10*"] + [f"X{_mm(x)}Y{_mm(y)}D03*" for x, y in [(20, 20), (30, 20), (40, 20)]])
    _gerber(root / "board-B_Mask.gbs", {10: "C,1.700000"},
            ["D10*"] + [f"X{_mm(x)}Y{_mm(y)}D03*" for x, y in [(20, 20), (30, 20), (40, 20)]])

    _gerber(root / "board-F_Silkscreen.gto", {10: "C,0.150000"},
            ["D10*", f"X{_mm(10)}Y{_mm(10)}D02*", f"X{_mm(90)}Y{_mm(10)}D01*",
             f"X{_mm(90)}Y{_mm(74)}D01*"])

    outline = ["D10*", f"X{_mm(0)}Y{_mm(0)}D02*"]
    for x, y in [(100, 0), (100, 80), (0, 80), (0, 0)]:
        outline.append(f"X{_mm(x)}Y{_mm(y)}D01*")
    _gerber(root / "board-Edge_Cuts.gm1", {10: "C,0.100000"}, outline)

    drill = ["M48", "METRIC,TZ", "T01C0.300", "T02C0.800", "%", "T01"]
    for x, y in [(20, 20), (30, 20), (40, 20), (50, 20), (60, 20), (20, 60), (80, 60)]:
        drill.append(f"X{x:.3f}Y{y:.3f}")
    drill += ["T02", "X5.000Y5.000", "M30"]
    (root / "board.drl").write_text("\n".join(drill), encoding="utf-8")

    (root / "bom.csv").write_text("Comment,Designator,Footprint,LCSC\nDemo,U1,DEMO,C1\n", encoding="utf-8")
    (root / "cpl.csv").write_text("Designator,Mid X,Mid Y,Layer,Rotation\nU1,20,20,Top,0\n", encoding="utf-8")


def build_lib(root: Path, parts: Path):
    lib = root / "lib"
    (lib / "symbols").mkdir(parents=True, exist_ok=True)
    (lib / "footprints").mkdir(parents=True, exist_ok=True)
    (lib / "symbols" / "demo.kicad_sym").write_text(
        '(kicad_symbol_lib\n (symbol "DEMO"\n'
        '  (symbol "DEMO_0_1"\n'
        '   (pin passive line (at 0 0 0) (length 2) (name "K" (effects (font (size 1 1)))) '
        '(number "1" (effects (font (size 1 1)))))\n'
        '   (pin passive line (at 0 0 0) (length 2) (name "A" (effects (font (size 1 1)))) '
        '(number "2" (effects (font (size 1 1)))))\n'
        '  )\n )\n)\n', encoding="utf-8")
    (lib / "footprints" / "demo.kicad_mod").write_text(
        '(footprint "DEMO"\n (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu"))\n'
        ' (pad "2" smd rect (at 2 0) (size 1 1) (layers "F.Cu"))\n)\n', encoding="utf-8")
    parts.write_text(json.dumps({
        "parts": [{
            "ref": "U1", "mpn": "DEMO-2P", "pins": 2,
            "symbol": "lib/symbols/demo.kicad_sym", "symbol_name": "DEMO",
            "footprint": "lib/footprints/demo.kicad_mod",
            "stock": 500, "moq": 1, "lifecycle": "active",
        }]
    }, ensure_ascii=False, indent=2), encoding="utf-8")


def write_profile(path: Path):
    path.write_text(json.dumps({
        "name": "selftest-2layer",
        "layers": 2,
        "units": "mm",
        "min_trace_mm": 0.1524,
        "min_space_mm": 0.1524,
        "min_hole_mm": 0.2,
        "min_annular_ring_mm": 0.13,
        "min_mask_dam_mm": 0.1,
        "edge_clearance_mm": 0.3,
        "max_board_mm": [300, 300],
        "max_holes": 400,
        "surface_finish": "ENIG",
        "impedance": False,
        "required_layers": ["top", "bottom", "mask_top", "mask_bottom", "silk_top", "outline", "drill"],
        "delivery": ["top", "bottom", "outline", "drill", "bom", "cpl", "reports", "preview"],
    }, ensure_ascii=False, indent=2), encoding="utf-8")


def selftest():
    tmp = Path(tempfile.mkdtemp(prefix="pcb_selftest_"))
    board = tmp / "board"
    profile = tmp / "profile.json"
    parts = board / "parts.json"
    build_board(board)
    build_lib(board, parts)
    write_profile(profile)

    print(f"selftest 工作目录: {tmp}")
    ok = True

    # 正例：应全绿并出包
    run = tmp / "run_ok"
    code = subprocess.run([sys.executable, str(HERE / "pipeline.py"),
                           "--input", str(board), "--profile", str(profile),
                           "--parts", str(parts), "--run-dir", str(run),
                           "--zip", str(run / "fab-package.zip")],
                          cwd=str(HERE)).returncode
    zip_ok = (run / "fab-package.zip").exists()
    gates_ok = json.loads((run / "gates.json").read_text(encoding="utf-8")).get("pass") if (run / "gates.json").exists() else False
    print(f"  [正例] pipeline exit={code} gates_pass={gates_ok} zip={zip_ok}")
    ok &= (code == 0 and gates_ok and zip_ok)

    # 反例：0.1mm 线宽应被 DFM 拦下，且不得出包
    bad = tmp / "board_bad"
    build_board(bad, thin_trace=True)
    shutil.copytree(board / "lib", bad / "lib", dirs_exist_ok=True)
    run_bad = tmp / "run_bad"
    subprocess.run([sys.executable, str(HERE / "pipeline.py"),
                    "--input", str(bad), "--profile", str(profile),
                    "--parts", str(parts), "--run-dir", str(run_bad),
                    "--zip", str(run_bad / "fab-package.zip")],
                   cwd=str(HERE), capture_output=True, text=True)
    dfm = json.loads((run_bad / "dfm.json").read_text(encoding="utf-8")) if (run_bad / "dfm.json").exists() else {}
    ids = [v["id"] for v in dfm.get("violations", [])]
    zip_bad = (run_bad / "fab-package.zip").exists()
    print(f"  [反例] dfm_pass={dfm.get('pass')} violations={ids} zip={zip_bad}")
    ok &= (dfm.get("pass") is False and "dfm.min_trace" in ids and not zip_bad)

    # 缺钻孔：收料阶段应拦
    missing = tmp / "board_missing"
    build_board(missing)
    (missing / "board.drl").unlink()
    shutil.copytree(board / "lib", missing / "lib", dirs_exist_ok=True)
    run_missing = tmp / "run_missing"
    subprocess.run([sys.executable, str(HERE / "pipeline.py"),
                    "--input", str(missing), "--profile", str(profile),
                    "--run-dir", str(run_missing)],
                   cwd=str(HERE), capture_output=True, text=True)
    intake = json.loads((run_missing / "intake.json").read_text(encoding="utf-8")) if (run_missing / "intake.json").exists() else {}
    ids_missing = [v["id"] for v in intake.get("violations", [])]
    print(f"  [缺件] intake_pass={intake.get('pass')} violations={ids_missing}")
    ok &= (intake.get("pass") is False and "input.missing_layer" in ids_missing)

    print("SELFTEST " + ("PASS" if ok else "FAIL"))
    if ok:
        shutil.rmtree(tmp, ignore_errors=True)
    return 0 if ok else 1


if __name__ == "__main__":
    main()