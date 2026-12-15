"""术语白话化：把专业名词与判据翻成「是什么 + 为什么重要 + 怎么改」。

读 config/glossary.json（唯一词表），三种用法可一次组合：
  --term 安全系数                 查一个词
  --file docs/atlas4/PLAN_v1.md   给文档里每个术语首次出现加「（白话：…）」
  --text "G8 门禁要求 spec.lock"   同上，直接给一段话
  --metrics                       把超限判据翻成「哪里超了 → 怎么改」的表

产物落 runs/plain/，stdout 只回一段紧凑 JSON，便于 Agent 转述。
"""

from __future__ import annotations

import argparse
import json
import os
import re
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


def glossary_path() -> str:
    here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    for cand in (os.path.join(here, "config", "glossary.json"), os.path.join("config", "glossary.json")):
        if os.path.isfile(cand):
            return cand
    return ""


def load_glossary() -> dict:
    p = glossary_path()
    if not p:
        raise SystemExit("找不到 config/glossary.json")
    with open(p, "r", encoding="utf-8") as f:
        return json.load(f)


def annotate(text: str, terms: list[dict]) -> tuple[str, list[str]]:
    """给每个术语的首次出现补一句白话，代码块内不动；长词优先，避免「G8 门禁」又被「门禁」重复注一次。"""
    by_word = {str(t.get("term", "")).strip(): t for t in terms if str(t.get("term", "")).strip()}
    if not by_word:
        return text, []
    pattern = re.compile("|".join(re.escape(w) for w in sorted(by_word, key=len, reverse=True)))
    used: list[str] = []
    out_lines, in_code = [], False
    for line in text.splitlines():
        if line.strip().startswith("```"):
            in_code = not in_code
            out_lines.append(line)
            continue
        if in_code:
            out_lines.append(line)
            continue
        spans = []
        for m in pattern.finditer(line):
            word = m.group(0)
            if word in used:
                continue
            tail = line[m.end():]
            if tail.startswith("（白话") or tail.startswith("(白话"):
                used.append(word)
                continue
            spans.append((m.start(), m.end(), word))
            used.append(word)
        new = line
        for _s, end, word in sorted(spans, reverse=True):
            plain = str(by_word[word].get("plain", "")).strip()
            new = f"{new[:end]}（白话：{plain}）{new[end:]}"
        out_lines.append(new)
    return "\n".join(out_lines) + ("\n" if text.endswith("\n") else ""), used


def write_out(rel: str, content: str) -> str:
    path = rel
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(content)
    return path


def metrics_table(rows: list[dict]) -> str:
    lines = ["| 判据 | 说人话 | 没过怎么改 |", "|---|---|---|"]
    for r in rows:
        label = str(r.get("label") or r.get("key") or "")
        plain = str(r.get("plain") or "")
        action = str(r.get("action") or "")
        lines.append(f"| {label} | {plain} | {action} |")
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    enter_project_root()
    ap = argparse.ArgumentParser(description="把术语与判据翻成大白话")
    ap.add_argument("--term", default="", help="要解释的词，支持部分匹配")
    ap.add_argument("--file", default="", help="要加白话注解的 Markdown，工程根相对路径")
    ap.add_argument("--text", default="", help="要加白话注解的一段文字")
    ap.add_argument("--metrics", nargs="?", const="1", default="0", help="1 = 输出判据白话表")
    ap.add_argument("--out", default="", help="注解稿落盘路径，留空用 runs/plain/<名字>.白话.md")
    ap.add_argument("--list", action="store_true", help="列出词表")
    args = ap.parse_args()

    g = load_glossary()
    terms = g.get("terms") or []
    metrics = g.get("metrics") or []
    result: dict = {"ok": True, "glossary": os.path.basename(glossary_path()), "terms_total": len(terms)}
    done: list[str] = []
    msgs: list[str] = []

    if args.list:
        groups: dict[str, list[str]] = {}
        for t in terms:
            groups.setdefault(str(t.get("group") or "其它"), []).append(str(t.get("term")))
        result["groups"] = groups
        msgs.append(f"词表 {len(terms)} 条，按 {'、'.join(groups)} 分组。")
        done.append("list")

    if args.term.strip():
        q = args.term.strip()
        hit = [t for t in terms if q in str(t.get("term", "")) or str(t.get("term", "")) in q]
        if hit:
            t = hit[0]
            result["term"] = {
                "term": t.get("term"),
                "plain": t.get("plain"),
                "why": t.get("why"),
                "group": t.get("group"),
            }
            msgs.append(f"{t.get('term')}：{t.get('plain')}（为什么重要：{t.get('why')}）")
        else:
            result["ok"] = False
            msgs.append(f"词表里没有「{q}」；先补 config/glossary.json 再翻。")
        done.append("term")

    if args.file.strip():
        src = args.file.strip()
        if not os.path.isfile(src):
            result["ok"] = False
            msgs.append(f"文件不存在：{src}")
        else:
            with open(src, "r", encoding="utf-8") as f:
                text = f.read()
            new_text, used = annotate(text, terms)
            stem = os.path.splitext(os.path.basename(src))[0]
            out = args.out or os.path.join("runs", "plain", f"{stem}.白话.md")
            result["file"] = {"src": src, "out": write_out(out, new_text), "terms_hit": used[:12], "hit": len(used)}
            msgs.append(f"注解了 {len(used)} 个词（{'、'.join(used[:6])}{'…' if len(used) > 6 else ''}）→ {out}")
        done.append("file")

    if args.text.strip():
        new_text, used = annotate(args.text, terms)
        out = args.out or os.path.join("runs", "plain", "text.白话.md")
        write_out(out, new_text + "\n")
        result["text"] = {"out": out, "terms_hit": used[:12], "hit": len(used), "annotated": new_text[:600]}
        msgs.append(f"注解了 {len(used)} 个词：{'、'.join(used) if used else '没撞上新术语'}。")
        done.append("text")

    if str(args.metrics).strip() in ("1", "true", "yes", "on"):
        out = os.path.join("runs", "plain", "判据白话.md")
        write_out(out, "# 判据白话表\n\n" + metrics_table(metrics))
        result["metrics"] = {"rows": len(metrics), "out": out, "table": metrics_table(metrics)}
        msgs.append(f"判据白话表 {len(metrics)} 行 → {out}")
        done.append("metrics")

    result["human"] = "；".join(msgs) if msgs else "没给要做的事：用 --term / --file / --text / --metrics / --list 之一。"

    print(json.dumps(result, ensure_ascii=False))
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
