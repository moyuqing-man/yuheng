#!/usr/bin/env python3
"""品牌防回流检查（PC-25）：旧名称除白名单外不得再出现在仓库。

用法：
  python tools/check_brand.py          # 扫已跟踪文件 + 未跟踪未忽略文件
  python tools/check_brand.py --tracked  # 只看已跟踪文件（CI 用）

白名单（历史冻结文档 / 迁移 shim / 本脚本）：
  docs/总策划案_v1.md、docs/archive/、workspace/、yuheng-daemon/src/legacy.rs、tools/check_brand.py
退出码：0 = 0 命中；1 = 有命中。
"""
from __future__ import annotations

import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PATTERN = re.compile(r"tuzhu|\u56fe\u94f8|\u56fe\u6ce8|\u7269\u5e8f", re.IGNORECASE)

WHITELIST_PREFIXES = (
    "docs/\u603b\u7b56\u5212\u6848_v1.md",
    "docs/archive/",
    "workspace/",
    "yuheng-daemon/src/legacy.rs",
    "tools/check_brand.py",
    # 忽略规则需要写出旧本地状态目录名，避免旧状态目录回流；不对用户展示。
    ".gitignore",
)

# 运行期目录 / 依赖目录：不是仓库内容，扫描时跳过
SKIP_PREFIXES = (
    "deliverables/", "output/", "runs/", "work/", "sandbox/",
    ".tuzhu/", ".yuheng/", "node_modules/", "dist/", "ui/vendor/",
    "yuheng-daemon/target/",
)
SKIP_EXT = {
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".zip", ".glb", ".gltf",
    ".stl", ".step", ".brep", ".blend", ".mp3", ".mp4", ".mov", ".pdf", ".exe",
    ".dll", ".pdb", ".rlib", ".rmeta", ".woff", ".woff2", ".ttf",
}


def git_files(*args: str) -> list[str]:
    out = subprocess.run(
        ["git", "-c", "core.quotepath=false", *args],
        cwd=ROOT, capture_output=True,
    ).stdout
    return [p for p in out.decode("utf-8", "replace").split("\0") if p]


def whitelisted(path: str) -> bool:
    return any(path == w or path.startswith(w) for w in WHITELIST_PREFIXES)


def skipped(path: str) -> bool:
    if any(path.startswith(p) for p in SKIP_PREFIXES):
        return True
    return os.path.splitext(path)[1].lower() in SKIP_EXT


def scan(tracked_only: bool) -> list[tuple[str, int, str]]:
    files = git_files("ls-files", "-z")
    if not tracked_only:
        files += git_files("ls-files", "--others", "--exclude-standard", "-z")
    hits: list[tuple[str, int, str]] = []
    seen: set[str] = set()
    for rel in sorted(set(files)):
        if rel in seen or whitelisted(rel) or skipped(rel):
            continue
        seen.add(rel)
        # 文件名本身也纳入检查（防止旧目录/旧文件回流）
        if PATTERN.search(rel):
            hits.append((rel, 0, "path: " + rel))
        full = os.path.join(ROOT, rel)
        if not os.path.isfile(full):
            continue
        try:
            with open(full, "r", encoding="utf-8", errors="ignore") as fh:
                for i, line in enumerate(fh, 1):
                    if PATTERN.search(line):
                        hits.append((rel, i, line.strip()[:160]))
        except OSError:
            continue
    return hits


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    tracked_only = "--tracked" in sys.argv[1:]
    hits = scan(tracked_only)
    if hits:
        print(f"[check_brand] FAIL: {len(hits)} hit(s)")
        for rel, line, text in hits[:200]:
            print(f"  {rel}:{line}: {text}")
        return 1
    print("[check_brand] OK: 0 hits")
    return 0


if __name__ == "__main__":
    sys.exit(main())
