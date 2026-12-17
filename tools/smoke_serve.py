#!/usr/bin/env python3
"""启动冒烟（PC-03）：起内核 serve，仅匿名访问公开 /health 与 GET /。

敏感接口授权请运行 tools/http_security_smoke.py（默认启动隔离实例）。

可本地单独运行：
  python tools/smoke_serve.py
  python tools/smoke_serve.py --port 7420 --exe yuheng-daemon/target/release/yuheng.exe

退出码：0 通过；1 失败。
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def find_exe(arg: str) -> str:
    if arg:
        p = arg if os.path.isabs(arg) else os.path.join(ROOT, arg)
        if os.path.isfile(p):
            return p
        raise SystemExit(f"[smoke] exe 不存在: {p}")
    cands = [
        os.path.join(ROOT, "yuheng-daemon", "target", "release", "yuheng.exe"),
        os.path.join(ROOT, "yuheng-daemon", "target", "debug", "yuheng.exe"),
    ]
    for c in cands:
        if os.path.isfile(c):
            return c
    raise SystemExit("[smoke] 找不到 yuheng.exe（先 cargo build --release --locked）")


def port_free(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.settimeout(0.3)
        return s.connect_ex(("127.0.0.1", port)) != 0


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def pick_port(want: int) -> int:
    if port_free(want):
        return want
    for p in range(want + 1, want + 40):
        if port_free(p):
            return p
    raise SystemExit("[smoke] 找不到空闲端口")


def get(url: str, timeout: float = 5.0) -> tuple[int, str]:
    try:
        with urllib.request.urlopen(url, timeout=timeout) as r:
            return r.status, r.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", "replace")


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default="")
    ap.add_argument("--port", type=int, default=7420)
    ap.add_argument("--timeout", type=float, default=20.0)
    args = ap.parse_args()
    exe = find_exe(args.exe)
    port = pick_port(args.port)

    tmp = tempfile.mkdtemp(prefix="yuheng-smoke-")
    project_root = os.path.join(tmp, "workspace")
    for directory in (
        project_root,
        os.path.join(tmp, "localappdata"),
        os.path.join(tmp, "appdata"),
        os.path.join(tmp, "userprofile"),
        os.path.join(tmp, "temp"),
    ):
        os.makedirs(directory, exist_ok=True)
    env = os.environ.copy()
    # 不继承真实用户目录：legacy::migrate、agent.json、channels、DPAPI 密文、
    # 临时文件和 SQLite 全部落在本次临时目录，也不会登记真实仓库项目。
    env.update(
        {
            "LOCALAPPDATA": os.path.join(tmp, "localappdata"),
            "APPDATA": os.path.join(tmp, "appdata"),
            "USERPROFILE": os.path.join(tmp, "userprofile"),
            "TEMP": os.path.join(tmp, "temp"),
            "TMP": os.path.join(tmp, "temp"),
            "YUHENG_DB": os.path.join(tmp, "db", "smoke.db"),
            "YUHENG_CONFIG_DIR": os.path.join(tmp, "config"),
            "YUHENG_USER_DIR": os.path.join(tmp, "config"),
            "YUHENG_SECRETS_PATH": os.path.join(tmp, "secrets.dat"),
            "YUHENG_MOBILE_PORT": str(free_port()),
        }
    )
    proc = subprocess.Popen(
        [
            exe,
            "serve",
            "--port",
            str(port),
            "--root",
            project_root,
            "--ui-root",
            ROOT,
        ],
        cwd=project_root,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    base = f"http://127.0.0.1:{port}"
    checks: list[tuple[str, bool, str]] = []
    try:
        health = None
        deadline = time.time() + args.timeout
        while time.time() < deadline:
            if proc.poll() is not None:
                print(f"[smoke] FAIL: 内核提前退出 code={proc.returncode}")
                return 1
            try:
                code, body = get(base + "/health", timeout=1.0)
                if code == 200:
                    health = json.loads(body)
                    break
            except Exception:
                pass
            time.sleep(0.25)
        if health is None:
            print("[smoke] FAIL: /health 在超时内未就绪")
            return 1

        checks.append(("GET /health 200 & ok", health.get("ok") is True, str(health.get("name"))))
        checks.append(("health.name 为 yuheng-daemon", health.get("name") == "yuheng-daemon", str(health.get("name"))))
        checks.append(("health.tool_count > 0", int(health.get("tool_count") or 0) > 0, str(health.get("tool_count"))))
        health_root = os.path.normcase(os.path.abspath(str(health.get("root") or "")))
        health_ui = os.path.normcase(os.path.abspath(str(health.get("ui_root") or "")))
        expected_root = os.path.normcase(os.path.abspath(project_root))
        expected_ui = os.path.normcase(os.path.abspath(ROOT))
        checks.append(
            (
                "health.root 为隔离项目 root",
                health_root == expected_root,
                "isolated" if health_root == expected_root else "unexpected root",
            )
        )
        checks.append(
            (
                "health.ui_root 为仓库/发布 UI root",
                health_ui == expected_ui,
                "ui-root separated" if health_ui == expected_ui else "unexpected ui root",
            )
        )

        # SEC-02：本脚本只做公开启动冒烟，不匿名请求 /tools 或任何工程数据接口。
        code, body = get(base + "/")
        ok_ui = code == 200 and ("玉衡" in body or "YUHENG" in body)
        checks.append(("GET / 200 & 玉衡界面", ok_ui, f"{code}, {len(body)} bytes"))
    finally:
        try:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    print("[smoke] WARNING: 内核进程 kill 后仍未退出")
        except Exception:
            pass
        try:
            shutil.rmtree(tmp)
        except OSError:
            print("[smoke] WARNING: 临时目录清理失败（可能有进程仍占用文件）")

    ok = all(c[1] for c in checks)
    for name, passed, detail in checks:
        print(f"[smoke] {'PASS' if passed else 'FAIL'}  {name}  ({detail})")
    print(f"[smoke] {'ALL PASS' if ok else 'FAILED'}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
