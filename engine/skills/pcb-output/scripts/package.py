"""步骤 8：打包与追溯。只有全部门禁通过，才生成 fab-package.zip + manifest.json。

manifest 里记死三件事：用了哪一版文件（sha256）、用了哪一版工具、用的是哪套规则。
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import zipfile
from pathlib import Path

from pcb_common import load_json, load_profile, save_json, sha256_file

DEFAULT_DELIVERY = ["top", "bottom", "outline", "drill", "bom", "cpl", "reports", "preview"]


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run-dir", required=True)
    ap.add_argument("--profile", required=True)
    ap.add_argument("--out", required=True, help="输出 zip 路径")
    ap.add_argument("--name", default=None, help="包名，默认取 run 目录名")
    args = ap.parse_args()

    run = Path(args.run_dir).resolve()
    gates_path = run / "gates.json"
    if not gates_path.exists():
        raise SystemExit("拒绝打包：缺少 gates.json，请先运行 gate.py")

    gates = load_json(gates_path)
    if not gates.get("pass"):
        raise SystemExit("拒绝打包：门禁未通过 → " + ", ".join(gates.get("blocked_by", [])))

    intake = load_json(run / "intake.json")
    profile = load_profile(args.profile)
    profile_path = Path(args.profile).resolve()
    required = profile.get("delivery", DEFAULT_DELIVERY)
    input_root = Path(intake["input"])

    entries = []

    def add(path: Path, role, layer=None):
        if not path.exists():
            return False
        entries.append({
            "role": role,
            "layer": layer,
            "path": str(path.relative_to(run).as_posix()) if path.is_relative_to(run) else path.name,
            "source": str(path),
            "sha256": sha256_file(path),
            "bytes": path.stat().st_size,
        })
        return True

    # 制造层
    for layer, files in intake.get("layers", {}).items():
        for f in files:
            add(input_root / f, "layer", layer)

    # BOM / 坐标
    for role in ("bom", "cpl"):
        for f in intake.get("aux", {}).get(role, []):
            add(input_root / f, role)

    # 报告
    for name in ("intake.json", "lib_audit.json", "gerber_check.json", "dfm.json", "gates.json"):
        add(run / name, "reports")

    render_report = run / "render" / "render.json"
    if add(render_report, "reports"):
        try:
            for art in load_json(render_report).get("artifacts", []):
                add(Path(art), "preview")
        except Exception:
            pass

    env = run / "env.json"
    add(env, "reports")

    present_roles = {e["role"] for e in entries}
    present_layers = {e["layer"] for e in entries if e["role"] == "layer"}
    missing = []
    for item in required:
        if item in ("bom", "cpl", "reports", "preview"):
            if item not in present_roles:
                missing.append(item)
        elif item not in present_layers:
            missing.append(item)
    if missing:
        raise SystemExit("拒绝打包：交付清单缺项 → " + ", ".join(missing))

    name = args.name or run.name
    manifest = {
        "package": name,
        "generated_at": dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        "profile": {"name": profile.get("name"), "sha256": sha256_file(profile_path)},
        "gates": {"pass": gates.get("pass"), "blocked_by": gates.get("blocked_by"),
                  "waived": len(gates.get("waived", []))},
        "input": intake.get("input"),
        "mode": intake.get("mode"),
        "toolchain": load_json(env) if env.exists() else None,
        "files": entries,
        "counts": {
            "files": len(entries),
            "layers": len(present_layers),
            "bytes": sum(e["bytes"] for e in entries),
        },
        "notes": [
            "sha256 用于核对工厂拿到的文件与本次通过门禁的文件是否一致。",
            "toolchain 记录解析器与外部工具版本，便于复现同一结果。",
        ],
    }
    save_json(run / "manifest.json", manifest)

    out = Path(args.out).resolve()
    out.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr(f"{name}/manifest.json",
                    json.dumps(manifest, ensure_ascii=False, indent=2))
        for e in entries:
            src = Path(e["source"])
            if not src.exists():
                continue
            arc = f"{name}/{e['role']}/{src.name}" if e["role"] != "reports" else f"{name}/reports/{src.name}"
            zf.write(src, arc)

    save_json(run / "package.json", {"package": str(out), "files": len(entries),
                                     "bytes": out.stat().st_size, "pass": True})
    print(json.dumps({"stage": "package", "zip": str(out), "files": len(entries),
                      "missing": missing}, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()