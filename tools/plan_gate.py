"""方案先行门禁：动手之前，先确认「方案已冻结、没被改过、计划书在、缺口有主」。

只读检查，不改任何文件；结论写成 runs/plangate/<project>.json。
退出码 0 = 可以动手；1 = 还动不了（先回 spec-infer 出方案并冻结）。

用法：
  python tools/plan_gate.py --project atlas4
  python tools/plan_gate.py --spec-root spec/gauss --tag v1 --strict 1
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys


def utf8_stdout() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass


def enter_project_root() -> str:
    """脚本可能在 sandbox 里被调起，路径一律按工程根算（tools/ 的上一层）。"""
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    os.chdir(root)
    return root


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def load_json(path: str):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except Exception:
        return None


def first_existing(paths: list[str]) -> str:
    for p in paths:
        if p and os.path.isfile(p):
            return p
    return ""


def main() -> int:
    utf8_stdout()
    enter_project_root()
    ap = argparse.ArgumentParser(description="方案先行门禁：检查 spec 是否已冻结完整")
    ap.add_argument("--project", default="atlas4", help="spec 目录名，如 atlas4 / gauss / luma")
    ap.add_argument("--spec-root", default="", help="直接指定 spec 目录，留空用 spec/<project>")
    ap.add_argument("--tag", default="v1", help="冻结版本号，如 v1 / v2")
    ap.add_argument("--plan", default="", help="直接指定计划书路径，留空自动找")
    ap.add_argument("--strict", nargs="?", const="1", default="0", help="1 = 缺口也必须关完才算过")
    ap.add_argument("--out", default="", help="报告落盘路径，留空用 runs/plangate/<project>.json")
    args = ap.parse_args()

    strict = str(args.strict).strip() in ("1", "true", "yes", "on")
    spec_dir = args.spec_root or os.path.join("spec", args.project)
    project = args.project or os.path.basename(spec_dir.rstrip("/\\"))
    checks: list[dict] = []

    def add(cid: str, level: str, ok: bool, detail: str) -> None:
        checks.append({"id": cid, "level": level, "pass": bool(ok), "detail": detail})

    # ① spec 目录
    add("SPEC_DIR", "hard", os.path.isdir(spec_dir), spec_dir if os.path.isdir(spec_dir) else f"{spec_dir} 不存在")

    # ② spec.lock 与逐版本 hash
    lock_path = os.path.join(spec_dir, "spec.lock")
    lock = load_json(lock_path) if os.path.isfile(lock_path) else None
    add("LOCK_FILE", "hard", lock is not None, lock_path if lock is not None else "spec.lock 缺失或不是合法 JSON")
    versions = (lock or {}).get("versions") or []
    bad_hash, missing = [], []
    for v in versions:
        fp = os.path.join(spec_dir, str(v.get("file", "")))
        if not os.path.isfile(fp):
            missing.append(str(v.get("tag")))
            continue
        if sha256_file(fp) != str(v.get("sha256", "")):
            bad_hash.append(str(v.get("tag")))
    add(
        "LOCK_HASH",
        "hard",
        bool(versions) and not bad_hash and not missing,
        f"{len(versions)} 个冻结版本 hash 一致" if versions and not bad_hash and not missing
        else f"版本={len(versions)} 缺文件={missing or '无'} 被改动={bad_hash or '无'}",
    )

    # ③ 冻结版本文件
    frozen = os.path.join(spec_dir, f"spec.{args.tag}.json")
    if not os.path.isfile(frozen):
        head = str((lock or {}).get("head") or "")
        if head:
            frozen = os.path.join(spec_dir, os.path.basename(head))
    add("FROZEN_SPEC", "hard", os.path.isfile(frozen), os.path.basename(frozen) if os.path.isfile(frozen) else f"spec.{args.tag}.json 未冻结")

    # ④ 计划书（由冻结方案渲染，不是手写文档）
    plan = args.plan or first_existing(
        [
            os.path.join("docs", project, f"PLAN_{args.tag}.md"),
            os.path.join("docs", f"PLAN_{args.tag}.md"),
            os.path.join(spec_dir, f"PLAN_{args.tag}.md"),
        ]
    )
    add("PLAN_DOC", "hard", bool(plan), plan or f"找不到 PLAN_{args.tag}.md")

    # ⑤ 缺口登记（预判要不要 strict 才拦）
    gaps_path = first_existing(
        [
            os.path.join(spec_dir, "gaps.v1.json"),
            os.path.join(spec_dir, "gaps.json"),
            os.path.join("runs", project, "gap_register.json"),
        ]
    )
    gaps = load_json(gaps_path) if gaps_path else None
    summary = (gaps or {}).get("summary") or {}
    add("GAP_REGISTER", "soft", gaps is not None, gaps_path or "没有缺口登记文件")
    if gaps is not None:
        opened = int(summary.get("open") or 0)
        partial = int(summary.get("partial") or 0)
        add(
            "GAP_COUNT",
            "soft",
            opened == 0 and partial == 0,
            f"共 {summary.get('total')} 条：open {opened} / partial {partial} / closed {summary.get('closed')}",
        )

    # ⑥ 冻结方案里的验收清单非空（有验收才算「完整方案」）
    spec = load_json(frozen) if os.path.isfile(frozen) else None
    nodes = spec.get("nodes") if isinstance(spec, dict) else None
    acc = 0
    if isinstance(nodes, list):
        for n in nodes:
            if isinstance(n, dict) and (n.get("acceptance") or n.get("acceptance_criteria")):
                acc += 1
    add("ACCEPTANCE", "hard", acc > 0, f"带验收的节点 {acc} 个" if nodes is not None else "冻结方案读不出 nodes")

    hard_fail = [c for c in checks if c["level"] == "hard" and not c["pass"]]
    soft_fail = [c for c in checks if c["level"] == "soft" and not c["pass"]]
    passed = not hard_fail and not (strict and soft_fail)

    if passed:
        human = (
            f"方案就绪：{spec_dir} 的 {args.tag} 已冻结（{len(versions)} 个版本 hash 一致），"
            f"计划书 {os.path.basename(plan)} 在，验收节点 {acc} 个"
            + ("，缺口已全部关闭" if not soft_fail else "；缺口未关完，不挡动手，挡出厂")
            + "。可以说「开始做件」了。"
        )
    else:
        if hard_fail:
            first = hard_fail[0]
            human = (
                f"还动不了：{first['id']} —— {first['detail']}。"
                "先回 spec-infer 出方案、用 commit_version 冻结，再来动手。"
            )
        else:
            first = soft_fail[0]
            human = (
                f"方案本身没问题，但缺口没关完：{first['detail']}。"
                "逐条关掉再跑；只想开工不要出厂，可把 strict 关掉。"
            )

    report = {
        "schema": "yuheng/plangate@1",
        "project": project,
        "tag": args.tag,
        "strict": strict,
        "pass": passed,
        "spec_dir": spec_dir,
        "plan": plan,
        "versions": len(versions),
        "acceptance_nodes": acc,
        "gap_summary": summary,
        "checks": checks,
        "hard_blocking": [c["id"] for c in hard_fail],
        "soft_pending": [c["id"] for c in soft_fail],
        "human": human,
    }

    # 通过写 <project>.json，不通过写 <project>.fail.json：
    # 技能第二步读前一个文件，读不到即整条技能失败，避免「门禁没过却显示成功」。
    out = args.out or os.path.join("runs", "plangate", f"{project}.json" if passed else f"{project}.fail.json")
    try:
        os.makedirs(os.path.dirname(out) or ".", exist_ok=True)
        with open(out, "w", encoding="utf-8") as f:
            json.dump(report, f, ensure_ascii=False, indent=2)
    except Exception as exc:
        report["report_error"] = str(exc)
    # 旧的成功/失败结论要清掉，否则上一轮的通过报告会让这一轮的门禁「看起来过了」
    stale = os.path.join("runs", "plangate", f"{project}.fail.json" if passed else f"{project}.json")
    if not args.out and os.path.isfile(stale):
        try:
            os.remove(stale)
        except Exception:
            pass

    print(json.dumps({k: report[k] for k in ("pass", "project", "tag", "hard_blocking", "soft_pending", "human")} | {"report": out}, ensure_ascii=False))
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
