#!/usr/bin/env python3
"""一键导出离线演示快照页（PC-40）。

产出 dist/snapshot/index.html + 资源目录（门禁结论、Model Graph/资产摘要、关键报告、
边界声明、版本与哈希）。只读单页 HTML，不依赖 daemon/Python，双击即可浏览；可被 pack.ps1 引用。

用法：
  python tools/export_snapshot.py
  python tools/export_snapshot.py --out dist/snapshot
"""
from __future__ import annotations

import argparse
import hashlib
import html
import json
import os
import re
import shutil
import subprocess
import sys
from datetime import datetime

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WEIGHT_EXT = (".glb", ".gltf", ".obj", ".stl", ".step", ".zip", ".mp4", ".mov", ".glb")


def read_json(path: str):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def read_text(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def git_info() -> dict:
    def run(args):
        try:
            p = subprocess.run(args, cwd=ROOT, capture_output=True)
            return p.stdout.decode("utf-8", "replace").strip()
        except OSError:
            return ""
    return {
        "commit": run(["git", "rev-parse", "--short", "HEAD"]) or "unknown",
        "branch": run(["git", "rev-parse", "--abbrev-ref", "HEAD"]) or "unknown",
        "dirty": bool(run(["git", "status", "--porcelain"])),
    }


def version() -> str:
    cargo = read_text(os.path.join(ROOT, "yuheng-daemon", "Cargo.toml"))
    m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', cargo)
    return m.group(1) if m else "unknown"


def find_reports() -> list[dict]:
    out = []
    seen = set()
    for base in (os.path.join(ROOT, "deliverables"), os.path.join(ROOT, "fixtures", "demo", "deliverables")):
        if not os.path.isdir(base):
            continue
        for ent in sorted(os.listdir(base)):
            d = os.path.join(base, ent)
            rep = os.path.join(d, "chain_report.json")
            if os.path.isfile(rep) and rep not in seen:
                seen.add(rep)
                data = read_json(rep)
                if isinstance(data, dict):
                    out.append({"dir": os.path.relpath(d, ROOT).replace("\\", "/"), "data": data, "path": rep})
    return out


def find_sim_dir() -> str | None:
    for base in (os.path.join(ROOT, "output"), os.path.join(ROOT, "fixtures", "demo", "output")):
        direct = os.path.join(base, "drone-full", "docs", "sim")
        if os.path.isfile(os.path.join(direct, "bench_report.json")):
            return direct
        if os.path.isdir(base):
            for ent in sorted(os.listdir(base)):
                cand = os.path.join(base, ent, "docs", "sim")
                if os.path.isfile(os.path.join(cand, "bench_report.json")):
                    return cand
    return None


def esc(s) -> str:
    return html.escape(str(s), quote=True)


def build_html(ctx: dict) -> str:
    rep_rows = []
    for r in ctx["reports"]:
        d = r["data"]
        gates = d.get("gates")
        if isinstance(gates, list):
            gs = gates
        elif isinstance(gates, dict):
            gs = [dict(v, gate=k) if isinstance(v, dict) else {} for k, v in gates.items()]
        else:
            gs = []
        cells = []
        for g in gs:
            gid = g.get("gate") or g.get("id") or "?"
            ok = g.get("pass") is True
            cells.append(
                f'<span class="gate {"ok" if ok else "bad"}">{esc(gid)} '
                f'{"PASS" if ok else "FAIL"}</span>'
            )
        st = d.get("stats") if isinstance(d.get("stats"), dict) else {}
        gap = st.get("spec_gap_open", st.get("spec_gap", "-"))
        rep_rows.append(
            f"<tr><td><code>{esc(r['dir'])}</code></td>"
            f"<td>{esc(d.get('product') or d.get('subject') or d.get('project') or '-')}</td>"
            f"<td>{'PASS' if d.get('pass') is True else 'FAIL'}</td>"
            f"<td>{''.join(cells) or '-'}</td><td>{esc(gap)}</td></tr>"
        )

    sim_cards = []
    for name, title in ctx["sim_reports"]:
        sim_cards.append(f"<li><b>{esc(title)}</b><span>{esc(name)}.json</span></li>")

    asset_rows = []
    for p in ctx["assets"]:
        a = p["data"]
        asset_rows.append(
            f"<tr><td><code>{esc(p['dir'])}</code></td><td>{esc(a.get('name') or p['dir'])}</td>"
            f"<td>{esc(a.get('subject_type') or '-')}</td>"
            f"<td>{esc((a.get('stats') or {}).get('parts', len(a.get('parts') or [])))}</td></tr>"
        )

    nav = []
    for label, key in ctx["sections"]:
        nav.append(f'<a href="#{key}">{esc(label)}</a>')

    doc = f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>玉衡 YUHENG · 离线演示快照</title>
<style>
:root{{--bg:#0b0c0f;--card:#14161b;--line:#262a33;--fg:#eceef2;--fg2:#b9bfc9;--fg3:#7f8794;--ok:#3ed598;--bad:#ff5a52;--amber:#ffb347;--accent:#6fb7ff}}
*{{box-sizing:border-box}}body{{margin:0;background:var(--bg);color:var(--fg);font:14px/1.75 -apple-system,"Segoe UI","Microsoft YaHei",sans-serif}}
.wrap{{max-width:1080px;margin:0 auto;padding:32px 20px 64px}}
header{{border-bottom:1px solid var(--line);padding-bottom:18px;margin-bottom:18px}}
h1{{margin:0 0 6px;font-size:24px;letter-spacing:.02em}}h2{{font-size:16px;margin:28px 0 10px;color:var(--fg2)}}
.sub{{color:var(--fg3);font-size:12.5px}}.pill{{display:inline-block;padding:2px 9px;border:1px solid var(--line);border-radius:20px;font-size:11.5px;color:var(--fg2);margin:2px 4px 2px 0}}
nav{{display:flex;flex-wrap:wrap;gap:8px;margin:14px 0 0}}nav a{{color:var(--fg2);text-decoration:none;border:1px solid var(--line);padding:4px 10px;border-radius:8px;font-size:12px}}nav a:hover{{color:var(--fg);border-color:var(--accent)}}
section{{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:16px 18px;margin-top:14px}}
table{{width:100%;border-collapse:collapse;font-size:12.5px}}th,td{{text-align:left;padding:7px 8px;border-bottom:1px dashed var(--line);vertical-align:top}}th{{color:var(--fg3);font-weight:500}}
code{{font-family:Consolas,Menlo,monospace;font-size:12px;color:var(--fg2)}}
.gate{{display:inline-block;font:11px Consolas,monospace;padding:2px 7px;border-radius:6px;margin:2px 4px 2px 0;border:1px solid var(--line)}}
.gate.ok{{color:var(--ok);border-color:rgba(62,213,152,.35)}}.gate.bad{{color:var(--bad);border-color:rgba(255,90,82,.4)}}
ul{{margin:6px 0 0;padding-left:18px}}li b{{font-weight:500}}li span{{color:var(--fg3);font-size:11.5px;margin-left:6px}}
.boundary li{{color:var(--fg2);margin:4px 0}}.hash{{word-break:break-all;font-family:Consolas,monospace;font-size:11.5px;color:var(--fg3)}}
footer{{margin-top:24px;color:var(--fg3);font-size:11.5px;text-align:center}}
@media(max-width:720px){{.wrap{{padding:20px 12px 48px}}table{{display:block;overflow-x:auto}}}}
</style>
</head>
<body>
<div class="wrap">
<header>
  <h1>玉衡 YUHENG · 离线演示快照</h1>
  <div class="sub">只读单页 · 不依赖 daemon / Python · 生成于 {esc(ctx['generated_at'])}</div>
  <div style="margin-top:8px">
    <span class="pill">版本 {esc(ctx['version'])}</span>
    <span class="pill">提交 {esc(ctx['git']['commit'])}（{esc(ctx['git']['branch'])}）</span>
    <span class="pill">{'工作区有未提交改动' if ctx['git']['dirty'] else '工作区干净'}</span>
    <span class="pill">快照哈希 {esc(ctx['snapshot_hash'][:16])}…</span>
  </div>
  <nav>{''.join(nav)}</nav>
</header>

<section id="gates">
  <h2>门禁结论</h2>
  <table>
    <tr><th>交付目录</th><th>样件</th><th>总判定</th><th>门禁</th><th>未关闭缺口</th></tr>
    {''.join(rep_rows) or '<tr><td colspan="5">未找到门禁报告（请先运行 fixtures 或链路的 deliverables/chain_report.json）</td></tr>'}
  </table>
</section>

<section id="models">
  <h2>资产与模型摘要（Model Graph / asset.json）</h2>
  <table>
    <tr><th>目录</th><th>名称</th><th>类型</th><th>部位/零件数</th></tr>
    {''.join(asset_rows) or '<tr><td colspan="4">未找到 asset.json</td></tr>'}
  </table>
</section>

<section id="reports">
  <h2>关键报告（仿真与试验台）</h2>
  <div class="sub">数据源：<code>{esc(ctx['sim_dir'] or '缺失')}</code>；以下报告均为只读引用摘要，原始 JSON 保留在仓库/交付包中。</div>
  <ul>{''.join(sim_cards) or '<li>未找到 docs/sim 报告</li>'}</ul>
</section>

<section id="fixtures">
  <h2>演示数据与自检</h2>
  <ul>
    <li><b>fixtures/demo</b><span>{ctx['fx_count']} 个文件 · {ctx['fx_mb']:.2f} MB</span></li>
    <li><b>技能</b><span>{len(ctx['skills'])} 个（{esc('、'.join(ctx['skills']))}）</span></li>
    <li><b>Rust 测试用例（#[test]）</b><span>{ctx['tests']} 个</span></li>
    <li><b>品牌防回流</b><span>python tools/check_brand.py --tracked → {esc(ctx['brand_status'])}</span></li>
    <li><b>权重守卫</b><span>python tools/check_weights.py → {esc(ctx['weight_status'])}</span></li>
  </ul>
</section>

<section id="boundary" class="boundary">
  <h2>边界声明</h2>
  <ul>
    <li>本快照为<b>只读演示</b>：所有结论来自仓库内真实报告文件，未在此重算物理；页面不联网、不上报。</li>
    <li><b>未打样 / 未实测</b>的项目按原报告 <code>pending</code> / <code>measured=false</code> 为准，不承诺可投产。</li>
    <li>样件 <code>Atlas-4</code> / <code>Gauss-9</code> / <code>Luma</code> / <code>bike-hook</code> 仅作工程方法演示，不是武器系统。</li>
    <li>模型 / 语音一律外置，内核零依赖零权重；无模型时界面为只读浏览模式（见 docs/ADR-模型接入.md）。</li>
    <li>完整可交互版本：解压发布包后双击 <code>玉衡.exe</code> 或 <code>start.cmd</code>，访问 http://127.0.0.1:7420/ 。</li>
  </ul>
</section>

<section id="meta">
  <h2>版本与哈希</h2>
  <ul>
    <li><b>内核版本</b><span>{esc(ctx['version'])}</span></li>
    <li><b>Git 提交</b><span>{esc(ctx['git']['commit'])} · {esc(ctx['git']['branch'])}</span></li>
    <li><b>快照内容 sha256</b><span class="hash">{esc(ctx['snapshot_hash'])}</span></li>
  </ul>
</section>

<footer>玉衡 YUHENG · 离线演示快照（PC-40）· 由 tools/export_snapshot.py 生成</footer>
</div>
</body>
</html>
"""
    return doc


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=os.path.join("dist", "snapshot"))
    args = ap.parse_args()
    out_dir = args.out if os.path.isabs(args.out) else os.path.join(ROOT, args.out)
    if os.path.isdir(out_dir):
        shutil.rmtree(out_dir)
    os.makedirs(os.path.join(out_dir, "data"), exist_ok=True)

    reports = find_reports()
    sim_dir = find_sim_dir()
    sim_reports = []
    if sim_dir:
        titles = {
            "bench_report": "公开案例试验台", "rig_report": "风洞台架实测与标定",
            "aero_levels": "气动保真度分级", "cfd_report": "悬停气动",
            "fea_report": "闭式解强度与模态", "fem_report": "二维有限元对照",
            "solid_report": "实体与壁厚自检", "dfm_report": "DFM 与报价",
            "mold_report": "注塑模与脱模", "emc_report": "EMC 屏蔽与腔模",
            "kicad_report": "KiCad 板级", "netcheck_report": "网表连通性",
            "timing_report": "时序预算", "loop_spice_report": "buck 环路",
            "physics": "实时物理参数",
        }
        for fn in sorted(os.listdir(sim_dir)):
            if not fn.endswith(".json"):
                continue
            name = fn[:-5]
            sim_reports.append((name, titles.get(name, name)))

    assets = []
    seen_assets = set()
    for base in (os.path.join(ROOT, "deliverables"), os.path.join(ROOT, "fixtures", "demo", "deliverables")):
        if not os.path.isdir(base):
            continue
        for ent in sorted(os.listdir(base)):
            if ent in seen_assets:
                continue
            p = os.path.join(base, ent, "asset.json")
            if os.path.isfile(p):
                d = read_json(p)
                if isinstance(d, dict):
                    seen_assets.add(ent)
                    assets.append({"dir": os.path.relpath(os.path.dirname(p), ROOT).replace("\\", "/"), "data": d})

    skills = []
    sdir = os.path.join(ROOT, "skills")
    if os.path.isdir(sdir):
        skills = sorted(f[:-5] for f in os.listdir(sdir) if f.endswith(".json") and not f.startswith("_"))

    fx_dir = os.path.join(ROOT, "fixtures", "demo")
    fx_count, fx_bytes = 0, 0
    if os.path.isdir(fx_dir):
        for dp, _, fns in os.walk(fx_dir):
            for fn in fns:
                fx_count += 1
                fx_bytes += os.path.getsize(os.path.join(dp, fn))

    tests = 0
    s_src = os.path.join(ROOT, "yuheng-daemon", "src")
    if os.path.isdir(s_src):
        for dp, _, fns in os.walk(s_src):
            for fn in fns:
                if fn.endswith(".rs"):
                    tests += len(re.findall(r"(?m)^\s*#\[test\]", read_text(os.path.join(dp, fn))))

    # 导出数据副本（只读摘要 JSON，便于评审离线核对）
    data = {
        "version": version(),
        "git": git_info(),
        "gates": [{"dir": r["dir"], "product": r["data"].get("product") or r["data"].get("project"),
                   "pass": r["data"].get("pass"), "gates": r["data"].get("gates")} for r in reports],
        "assets": [{"dir": a["dir"], "name": a["data"].get("name"), "parts": len(a["data"].get("parts") or [])} for a in assets],
        "sim_reports": [n for n, _ in sim_reports],
    }
    with open(os.path.join(out_dir, "data", "snapshot.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(data, f, ensure_ascii=False, indent=2)
    # 附带 README 与 ADR 文本副本
    for src_rel, dst_name in (("README.md", "README.md"), ("docs/ADR-模型接入.md", "ADR-模型接入.md")):
        src = os.path.join(ROOT, src_rel)
        if os.path.isfile(src):
            shutil.copyfile(src, os.path.join(out_dir, "data", dst_name))

    # 状态检查（只读调用脚本，不阻塞导出）
    def check(cmd):
        try:
            p = subprocess.run([sys.executable, *cmd], cwd=ROOT, capture_output=True)
            return "OK" if p.returncode == 0 else "FAIL"
        except OSError:
            return "SKIP"
    brand_status = check([os.path.join("tools", "check_brand.py"), "--tracked"])
    weight_status = check([os.path.join("tools", "check_weights.py")])

    ctx = {
        "generated_at": datetime.now().strftime("%Y-%m-%d %H:%M:%S"),
        "version": data["version"],
        "git": data["git"],
        "reports": reports,
        "sim_dir": os.path.relpath(sim_dir, ROOT).replace("\\", "/") if sim_dir else None,
        "sim_reports": sim_reports,
        "assets": assets,
        "skills": skills,
        "fx_count": fx_count,
        "fx_mb": fx_bytes / (1024 * 1024),
        "tests": tests,
        "brand_status": brand_status,
        "weight_status": weight_status,
        "snapshot_hash": "",
        "sections": [
            ("门禁结论", "gates"), ("资产/模型摘要", "models"), ("关键报告", "reports"),
            ("演示与自检", "fixtures"), ("边界声明", "boundary"), ("版本哈希", "meta"),
        ],
    }
    # 先算内容哈希（不含自身哈希字段）
    body_hash = hashlib.sha256(json.dumps(data, ensure_ascii=False, sort_keys=True).encode("utf-8")
                               + str(ctx["generated_at"]).encode("utf-8")).hexdigest()
    ctx["snapshot_hash"] = body_hash
    page = build_html(ctx)
    index_path = os.path.join(out_dir, "index.html")
    with open(index_path, "w", encoding="utf-8", newline="\n") as f:
        f.write(page)
    # 写 manifest（文件名 + sha256）
    manifest = {"version": data["version"], "git": data["git"], "generated_at": ctx["generated_at"],
                "snapshot_hash": body_hash, "files": {}}
    for dp, _, fns in os.walk(out_dir):
        for fn in fns:
            full = os.path.join(dp, fn)
            r = os.path.relpath(full, out_dir).replace("\\", "/")
            if r == "manifest.json":
                continue
            manifest["files"][r] = {"sha256": sha256_file(full), "bytes": os.path.getsize(full)}
    with open(os.path.join(out_dir, "manifest.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(manifest, f, ensure_ascii=False, indent=2)

    total = sum(v["bytes"] for v in manifest["files"].values())
    print(f"[export_snapshot] wrote {os.path.relpath(index_path, ROOT)} "
          f"({len(reports)} gate reports, {len(sim_reports)} sim reports, {len(assets)} assets, {total/1024:.1f} KB)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
