#!/usr/bin/env python3
"""生成 docs/STATUS.md：从仓库真实文件汇总状态（PC-02）。

一条命令重生成：
  python tools/gen_status.py
只校验是否最新（不改文件）：
  python tools/gen_status.py --check
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from datetime import datetime

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "docs", "STATUS.md")


def rel(path: str) -> str:
    return os.path.relpath(path, ROOT).replace("\\", "/")


def run(args: list[str]) -> str:
    try:
        p = subprocess.run(args, cwd=ROOT, capture_output=True)
        return p.stdout.decode("utf-8", "replace").strip()
    except OSError:
        return ""


def read_text(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def read_json(path: str):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def count_lines(paths: list[str]) -> tuple[int, int]:
    files = 0
    lines = 0
    for p in paths:
        if not os.path.isfile(p):
            continue
        files += 1
        lines += read_text(p).count("\n") + 1
    return files, lines


def walk_files(base: str, ext: str, skip_dirs: tuple[str, ...] = ()) -> list[str]:
    out = []
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames[:] = [d for d in dirnames if d not in skip_dirs and d != "__pycache__"]
        for fn in filenames:
            if fn.lower().endswith(ext):
                out.append(os.path.join(dirpath, fn))
    return sorted(out)


def collect() -> dict:
    # ---- 版本 / git ----
    cargo = read_text(os.path.join(ROOT, "yuheng-daemon", "Cargo.toml"))
    m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', cargo)
    version = m.group(1) if m else "unknown"
    commit = run(["git", "log", "-1", "--format=%h|%cI"]).split("|", 1)
    commit_hash = commit[0] if commit and commit[0] else "unknown"
    commit_subject = ""

    commit_date = commit[1] if len(commit) > 1 else ""
    branch = run(["git", "rev-parse", "--abbrev-ref", "HEAD"]) or "unknown"

    # ---- 代码规模（真实文件统计）----
    ps = os.path.join(ROOT, "engine", "skills", "product-chain", "scripts")
    ch = os.path.join(ROOT, "chain")
    tls = os.path.join(ROOT, "tools")
    di = os.path.join(ROOT, "yuheng-daemon", "src")
    ui = os.path.join(ROOT, "ui", "app")
    scale = {
        "rust": count_lines(walk_files(di, ".rs")),
        "python": count_lines(walk_files(ch, ".py") + walk_files(tls, ".py") + walk_files(ps, ".py")),
        "js": count_lines(
            [os.path.join(ui, "main.js"), os.path.join(ui, "index.html")]
            + walk_files(os.path.join(ui, "core"), ".js")
            + walk_files(os.path.join(ui, "templates"), ".js")
            + walk_files(os.path.join(ui, "styles"), ".css")
        ),
    }
    tracked = run(["git", "ls-files"]).splitlines()

    # ---- 测试（源码 #[test] 计数，不依赖编译结果）----
    test_attrs = 0
    for p in walk_files(di, ".rs"):
        test_attrs += len(re.findall(r"(?m)^\s*#\[test\]", read_text(p)))

    # ---- 技能 ----
    skills_dir = os.path.join(ROOT, "skills")
    skills = sorted(f for f in os.listdir(skills_dir) if f.endswith(".json") and not f.startswith("_")) if os.path.isdir(skills_dir) else []
    drafts = sorted(f for f in os.listdir(os.path.join(skills_dir, "_draft")) if f.endswith(".json")) if os.path.isdir(os.path.join(skills_dir, "_draft")) else []

    # ---- fixtures/demo ----
    fx = os.path.join(ROOT, "fixtures", "demo")
    fx_files, fx_bytes = 0, 0
    for p in walk_files(fx, "") if os.path.isdir(fx) else []:
        fx_files += 1
        fx_bytes += os.path.getsize(p)

    # ---- 门禁（优先本地 deliverables/，没有则看 fixtures/demo）----
    reports = []
    search_dirs = [os.path.join(ROOT, "deliverables"), fx]
    seen = set()
    for base in search_dirs:
        if not os.path.isdir(base):
            continue
        for ent in sorted(os.listdir(base)):
            p = os.path.join(base, ent, "chain_report.json")
            if os.path.isfile(p) and p not in seen:
                seen.add(p)
                d = read_json(p)
                if isinstance(d, dict):
                    reports.append({"dir": rel(os.path.join(base, ent)), "data": d})
    if not reports:
        # 兜底：单独的 deliverables 目录
        for ent in sorted(os.listdir(os.path.join(fx, "deliverables"))) if os.path.isdir(os.path.join(fx, "deliverables")) else []:
            p = os.path.join(fx, "deliverables", ent, "chain_report.json")
            d = read_json(p) if os.path.isfile(p) else None
            if isinstance(d, dict):
                reports.append({"dir": rel(os.path.dirname(p)), "data": d})

    gate_rows = []
    for r in reports:
        d = r["data"]
        gates = d.get("gates")
        if isinstance(gates, list):
            total = len(gates)
            passed = sum(1 for g in gates if isinstance(g, dict) and g.get("pass") is True)
            failed = total - passed
        elif isinstance(gates, dict):
            total = len(gates)
            passed = sum(1 for g in gates.values() if isinstance(g, dict) and g.get("pass") is True)
            failed = total - passed
        else:
            total = passed = failed = 0
        st = d.get("stats") if isinstance(d.get("stats"), dict) else {}
        gate_rows.append({
            "dir": r["dir"],
            "product": d.get("product") or d.get("subject") or d.get("project") or "-",
            "pass": bool(d.get("pass")),
            "total": total,
            "passed": passed,
            "failed": failed,
            "gap_open": st.get("spec_gap_open"),
            "gap": st.get("spec_gap"),
        })

    return {
        "version": version,
        "commit": commit_hash,
        "commit_subject": commit_subject,
        "commit_date": commit_date,
        "branch": branch,
        "tracked": len(tracked),
        "scale": scale,
        "test_attrs": test_attrs,
        "skills": skills,
        "drafts": drafts,
        "fx_count": fx_files,
        "fx_mb": fx_bytes / (1024 * 1024),
        "gate_rows": gate_rows,
    }


def render(st: dict) -> str:
    now = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    L = []
    L.append("<!-- 本文件由 tools/gen_status.py 自动生成，请勿手改；重生成：python tools/gen_status.py -->")
    L.append("# 玉衡 YUHENG · 仓库状态")
    L.append("")
    L.append(f"> 生成时间：{now}　｜　生成命令：`python tools/gen_status.py`")
    L.append("")
    L.append("## 版本与提交")
    L.append("")
    L.append("| 项 | 值 |")
    L.append("|---|---|")
    L.append(f"| 内核版本 | `{st['version']}`（`yuheng-daemon/Cargo.toml`） |")
    L.append(f"| 分支 | `{st['branch']}` |")
    L.append(f"| 最近提交 | `{st['commit']}` |")
    L.append(f"| 提交时间 | {st['commit_date']} |")
    L.append(f"| 已跟踪文件 | {st['tracked']} 个 |")
    L.append("")
    L.append("## 代码规模")
    L.append("")
    L.append("| 层 | 文件数 | 行数 |")
    L.append("|---|---|---|")
    L.append(f"| Rust 内核与插件（`yuheng-daemon/src`） | {st['scale']['rust'][0]} | {st['scale']['rust'][1]} |")
    L.append(f"| Python（`chain/` + `tools/` + `engine/skills/product-chain/scripts`） | {st['scale']['python'][0]} | {st['scale']['python'][1]} |")
    L.append(f"| 前端（`ui/app/main.js` + core/templates/styles + `index.html`） | {st['scale']['js'][0]} | {st['scale']['js'][1]} |")
    L.append("")
    L.append("## 测试")
    L.append("")
    L.append(f"- Rust 源码中 `#[test]` 用例：**{st['test_attrs']}** 个（`cargo test --locked` 运行）")
    L.append("- 品牌防回流：`python tools/check_brand.py --tracked`")
    L.append("- 权重/内核体积守卫：`python tools/check_weights.py`")
    L.append("- 启动冒烟：`python tools/smoke_serve.py`")
    L.append("")
    L.append("## 技能")
    L.append("")
    L.append(f"- 正式技能 `skills/*.json`：**{len(st['skills'])}** 个（{'、'.join('`' + s + '`' for s in st['skills']) or '无'}）")
    L.append(f"- 草稿 `skills/_draft/*.json`：{len(st['drafts'])} 个")
    L.append("")
    L.append("## 演示数据（fixtures/demo）")
    L.append("")
    L.append(f"- 文件 **{st['fx_count']}** 个，合计 **{st['fx_mb']:.2f} MB**（预算 < 20MB）")
    L.append("- daemon 只读当前工作区 `output/…` / `deliverables/…`；缺失时返回空状态并标注 `source`，**不再自动回退**到 `fixtures/demo/`（该目录仅作离线夹具随包提供）")
    L.append("")
    L.append("## 门禁与交付包结论")
    L.append("")
    if st["gate_rows"]:
        L.append("| 交付目录 | 样件 | 总判定 | 门禁通过/总数 | 未关闭缺口 |")
        L.append("|---|---|---|---|---|")
        for g in st["gate_rows"]:
            verdict = "pass" if g["pass"] else "fail"
            gaps = g["gap_open"] if g["gap_open"] is not None else g["gap"]
            gap_s = "-" if gaps is None else str(gaps)
            L.append(f"| `{g['dir']}` | {g['product']} | {verdict} | {g['passed']}/{g['total']} | {gap_s} |")
        L.append("")
        L.append("> 门禁结论读自各交付目录的 `chain_report.json`；本地 `deliverables/` 是未入库产出物，干净 checkout 只含 `fixtures/demo/` 的最小通用夹具（不含无人机样件）。")
    else:
        L.append("- 未找到 `deliverables/*/chain_report.json` 或 `fixtures/demo/` 门禁数据。")
    L.append("")
    L.append("## 边界")
    L.append("")
    L.append("- 本仓库只提交源码 + 约定文档 + 最小演示数据；`deliverables/`、`output/`、`work/`、`spec/` 等产出物不入库。")
    L.append("- 样件结论仅供演示与评审复核：未打样、未实测的项目均按原报告 `pending` / `measured` 字段为准。")
    L.append("- 模型 / 语音一律外置，内核零依赖零权重；无模型时界面进入只读浏览模式。详见 `docs/ADR-模型接入.md`。")
    L.append("")
    return "\n".join(L)


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    st = collect()
    text = render(st)
    if "--check" in sys.argv[1:]:
        cur = read_text(OUT)
        # 忽略生成时间与「最近提交/提交时间」这类随每次提交变化的行后比较内容
        def strip(s: str) -> str:
            s = re.sub(r"> 生成时间：.*?\n", "", s, count=1)
            s = re.sub(r"(?m)^\| 最近提交 \|.*?\n", "", s)
            s = re.sub(r"(?m)^\| 提交时间 \|.*?\n", "", s)
            return s.rstrip()
        if strip(cur) == strip(text):
            print("[gen_status] OK: docs/STATUS.md 已是最新")
            return 0
        print("[gen_status] OUTDATED: 请运行 python tools/gen_status.py 重生成")
        return 1
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8", newline="\n") as f:
        f.write(text + "\n")
    print(f"[gen_status] wrote {rel(OUT)} (tracked={st['tracked']}, tests={st['test_attrs']}, skills={len(st['skills'])})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
