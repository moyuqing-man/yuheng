#!/usr/bin/env python3
"""模型权重 / 内核体积守卫（PC-35）。

检查三件事：
  1. 仓库不得出现模型权重文件（*.gguf / *.bin / *.onnx / *.pt / *.safetensors / *.ggml / *.tflite 等）
  2. 可选：发布 zip 内不得出现同样的权重文件（--zip dist/Yuheng-x-win64.zip）
  3. 可选：内核可执行文件体积预算（--exe ... --max-mb 5）

用法：
  python tools/check_weights.py
  python tools/check_weights.py --exe yuheng-daemon/target/release/yuheng.exe --max-mb 5
  python tools/check_weights.py --zip dist/Yuheng-0.4.0-win64.zip
  python tools/check_weights.py --all          # 同时扫未跟踪未忽略文件
退出码：0 通过；1 有命中或超预算。
"""
from __future__ import annotations

import os
import subprocess
import sys
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WEIGHT_EXT = {
    ".gguf", ".ggml", ".bin", ".onnx", ".pt", ".pth", ".safetensors",
    ".tflite", ".h5", ".pb", ".caffemodel", ".npy", ".npz",
}
# 跳过运行期/依赖目录：本地用户可能把模型放在 output/models 等未跟踪目录
SKIP_PREFIXES = (
    "output/", "runs/", "work/", "sandbox/", "deliverables/",
    ".yuheng/", "node_modules/", "dist/", "yuheng-daemon/target/",
)


def git_files(*args: str) -> list[str]:
    out = subprocess.run(
        ["git", "-c", "core.quotepath=false", *args],
        cwd=ROOT, capture_output=True,
    ).stdout
    return [p for p in out.decode("utf-8", "replace").split("\0") if p]


def scan_repo(include_untracked: bool) -> list[str]:
    files = git_files("ls-files", "-z")
    if include_untracked:
        files += git_files("ls-files", "--others", "--exclude-standard", "-z")
    hits = []
    for rel in sorted(set(files)):
        if rel.startswith(SKIP_PREFIXES):
            continue
        if os.path.splitext(rel)[1].lower() in WEIGHT_EXT:
            hits.append(rel)
    return hits


def scan_zip(path: str) -> list[str]:
    hits = []
    with zipfile.ZipFile(path) as z:
        for name in z.namelist():
            if os.path.splitext(name)[1].lower() in WEIGHT_EXT:
                hits.append(name)
    return hits


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    argv = sys.argv[1:]
    include_untracked = "--all" in argv
    failed = False

    hits = scan_repo(include_untracked)
    if hits:
        failed = True
        print(f"[check_weights] FAIL: 仓库发现 {len(hits)} 个权重文件")
        for h in hits[:100]:
            print("  -", h)
    else:
        print("[check_weights] OK: 仓库权重文件 0 个")

    for i, a in enumerate(argv):
        if a == "--zip" and i + 1 < len(argv):
            zp = argv[i + 1]
            if not os.path.isabs(zp):
                zp = os.path.join(ROOT, zp)
            if not os.path.isfile(zp):
                failed = True
                print(f"[check_weights] FAIL: zip 不存在 {zp}")
                continue
            zh = scan_zip(zp)
            if zh:
                failed = True
                print(f"[check_weights] FAIL: 发布包内发现 {len(zh)} 个权重文件")
                for h in zh[:100]:
                    print("  -", h)
            else:
                print(f"[check_weights] OK: 发布包无权重文件 ({os.path.basename(zp)})")
        if a == "--exe" and i + 1 < len(argv):
            exe = argv[i + 1]
            if not os.path.isabs(exe):
                exe = os.path.join(ROOT, exe)
            max_mb = 5.0
            if "--max-mb" in argv:
                try:
                    max_mb = float(argv[argv.index("--max-mb") + 1])
                except (ValueError, IndexError):
                    pass
            if not os.path.isfile(exe):
                failed = True
                print(f"[check_weights] FAIL: exe 不存在 {exe}")
                continue
            mb = os.path.getsize(exe) / (1024 * 1024)
            ok = mb <= max_mb
            print(f"[check_weights] {'OK' if ok else 'FAIL'}: {os.path.basename(exe)} "
                  f"{mb:.2f}MB / 预算 {max_mb:.1f}MB")
            if not ok:
                failed = True

    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
