#!/usr/bin/env python3
"""API 契约快照校验（WP8）：启动隔离 daemon → Cookie 访问关键只读接口 → JSON Schema 校验 → 脱敏快照比对。

用法：
  python tests/contract/run_contract_snapshots.py --exe yuheng-daemon/target/debug/yuheng.exe
  python tests/contract/run_contract_snapshots.py --exe ... --update   # 显式更新快照（需评审 diff）

约束：
- 使用独立临时 DB、配置目录、密钥路径、临时项目根；`--ui-root` 指向仓库根，不读写真实用户数据。
- 快照只保留关键布尔/类型/枚举字段，不记录 token、绝对路径、用户名、时间戳、Key。
"""
from __future__ import annotations

import argparse
import http.cookiejar
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CONTRACT_DIR = Path(__file__).resolve().parent
SCHEMAS = CONTRACT_DIR / "schemas"
SNAPSHOTS = CONTRACT_DIR / "snapshots"


def load_json(path: Path):
    with path.open("r", encoding="utf-8") as f:
        return json.load(f)


def type_ok(value, ty):
    if isinstance(ty, list):
        return any(type_ok(value, t) for t in ty)
    if ty == "object":
        return isinstance(value, dict)
    if ty == "array":
        return isinstance(value, list)
    if ty == "string":
        return isinstance(value, str)
    if ty == "boolean":
        return isinstance(value, bool)
    if ty == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if ty == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if ty == "null":
        return value is None
    return True


def validate(value, schema, path="$"):
    """JSON Schema 的轻量校验子集（type/required/properties/items/const/enum/anyOf）。"""
    errors = []
    if "anyOf" in schema:
        if not any(not validate(value, s, path) for s in schema["anyOf"]):
            errors.append(f"{path}: 不满足 anyOf")
        return errors
    if "const" in schema and value != schema["const"]:
        errors.append(f"{path}: 期望常量 {schema['const']!r}，实际 {value!r}")
    if "enum" in schema and value not in schema["enum"]:
        errors.append(f"{path}: 不在枚举 {schema['enum']} 中")
    if "type" in schema and not type_ok(value, schema["type"]):
        errors.append(f"{path}: 类型应为 {schema['type']}，实际 {type(value).__name__}")
        return errors
    if isinstance(value, dict):
        for key in schema.get("required", []):
            if key not in value:
                errors.append(f"{path}: 缺少必填字段 {key}")
        for key, sub in (schema.get("properties") or {}).items():
            if key in value:
                errors += validate(value[key], sub, f"{path}.{key}")
    if isinstance(value, list) and isinstance(schema.get("items"), dict):
        for i, item in enumerate(value[:5]):
            errors += validate(item, schema["items"], f"{path}[{i}]")
    return errors


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class IsolatedDaemon:
    def __init__(self, exe: Path):
        self.exe = exe
        self.tmp = Path(tempfile.mkdtemp(prefix="yh-contract-"))
        self.port = free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        self.proc = None
        self.opener = None

    def __enter__(self):
        proj = self.tmp / "project"
        proj.mkdir(parents=True, exist_ok=True)
        env = os.environ.copy()
        for k in ("LOCALAPPDATA", "APPDATA", "USERPROFILE", "TEMP", "TMP"):
            env[k] = str(self.tmp)
        env["YUHENG_DB"] = str(self.tmp / "contract.db")
        env["YUHENG_CONFIG_DIR"] = str(self.tmp / "config")
        env["YUHENG_SECRETS_PATH"] = str(self.tmp / "secrets.dat")
        env["YUHENG_MOBILE_PORT"] = str(free_port())
        self.proc = subprocess.Popen(
            [str(self.exe), "serve", "--port", str(self.port), "--root", str(proj), "--ui-root", str(ROOT)],
            cwd=str(ROOT), env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        cj = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(cj))
        deadline = time.time() + 20
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"daemon 提前退出 code={self.proc.returncode}")
            try:
                with self.opener.open(self.base + "/health", timeout=1.5) as r:
                    health = json.loads(r.read().decode("utf-8"))
                if health.get("ok") is True and str(self.tmp) in str(health.get("root", "")):
                    break
            except Exception:
                pass
            time.sleep(0.25)
        else:
            raise RuntimeError("daemon 未在 20 秒内就绪")
        # 获取同源会话 Cookie（敏感接口需要）
        self.opener.open(self.base + "/", timeout=5).read()
        return self

    def get_json(self, path: str):
        with self.opener.open(self.base + path, timeout=10) as r:
            return json.loads(r.read().decode("utf-8"))

    def __exit__(self, *exc):
        try:
            if self.proc and self.proc.poll() is None:
                self.proc.terminate()
                try:
                    self.proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    self.proc.wait(timeout=5)
        except Exception:
            pass
        shutil.rmtree(self.tmp, ignore_errors=True)


def sanitize_health(v):
    return {
        "name": v.get("name"),
        "ok": v.get("ok"),
        "db": bool(v.get("db")),
        "db_available": bool(v.get("db_available")),
        "has_root": bool(v.get("root")),
        "has_server_root": bool(v.get("server_root")),
        "has_ui_root": bool(v.get("ui_root")),
        "root_exists": bool(v.get("root_exists")),
        "root_missing": bool(v.get("root_missing")),
        "has_schema_version": "schema_version" in v,
    }


def sanitize_project(v):
    d = v.get("data") or {}
    return {
        "tool": v.get("tool"),
        "ok": bool(v.get("ok")),
        "source": d.get("source"),
        "root_missing": bool(d.get("root_missing")),
        "has_root": bool(d.get("root")),
        "has_slug": bool(d.get("slug")),
        "has_projects": "projects" in d,
    }


def sanitize_routes(v):
    d = v.get("data") or {}
    return {
        "tool": v.get("tool"),
        "ok": bool(v.get("ok")),
        "configured": bool(d.get("configured")),
        "usable": d.get("usable"),
        "usable_known": bool(d.get("usable_known")),
        "selected_route_id": d.get("selected_route_id"),
        "selected_model": d.get("selected_model"),
        "active_fallback": bool(d.get("active_fallback")),
        "route_count": len(d.get("routes") or []),
        "routes_known": bool(d.get("routes_known")),
    }


def sanitize_agent_config(v):
    d = v.get("data") or {}
    return {
        "tool": v.get("tool"),
        "ok": bool(v.get("ok")),
        "configured": bool(d.get("configured")),
        "local": bool(d.get("local")),
        "usable": d.get("usable"),
        "usable_known": bool(d.get("usable_known")),
        "selected_route_id": d.get("selected_route_id"),
        "selected_model": d.get("selected_model"),
        "active_fallback": bool(d.get("active_fallback")),
        "route_count": len(d.get("routes") or []),
        "routes_known": bool(d.get("routes_known")),
        "api_key_masked": isinstance(d.get("api_key"), str) and "sk-" not in (d.get("api_key") or ""),
    }


def sanitize_assets(v):
    d = v.get("data") or {}
    return {
        "tool": v.get("tool"),
        "ok": bool(v.get("ok")),
        "total": d.get("total"),
        "asset_count": len(d.get("assets") or []),
    }


def sanitize_tool_or_error(v):
    out = {"tool": v.get("tool"), "ok": bool(v.get("ok"))}
    if v.get("ok") is True:
        out["data_type"] = type(v.get("data")).__name__
        out["data_keys"] = sorted((v.get("data") or {}).keys()) if isinstance(v.get("data"), dict) else []
    else:
        out["error_code"] = (v.get("error") or {}).get("code")
    return out


def sanitize_assistant_state(v):
    d = v.get("data") or {}
    mode = d.get("mode") or {}
    stats = mode.get("stats") or {}
    return {
        "tool": v.get("tool"),
        "ok": bool(v.get("ok")),
        "schema": d.get("schema"),
        "mode_effective": mode.get("effective"),
        "mode_pref": mode.get("pref"),
        "routes_total": stats.get("routes_total"),
        "routes_enabled": stats.get("routes_enabled"),
        "routes_usable": stats.get("routes_usable"),
        "distinct": stats.get("distinct"),
        "has_top_route": isinstance(d.get("top_route"), dict),
    }


ENDPOINTS = [
    ("health", "/health", "health.schema.json", sanitize_health),
    ("project", "/project", "project.schema.json", sanitize_project),
    ("agentConfig", "/agent/config", "agent_config.schema.json", sanitize_agent_config),
    ("modelRoutes", "/models/routes", "model_routes.schema.json", sanitize_routes),
    ("assets", "/assets", "assets.schema.json", sanitize_assets),
    ("gates", "/gates", "gates_or_error.schema.json", sanitize_tool_or_error),
    ("bench", "/bench", "gates_or_error.schema.json", sanitize_tool_or_error),
    ("assistantState", "/assistant/state", "assistant_state.schema.json", sanitize_assistant_state),
]


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default=os.path.join(ROOT, "yuheng-daemon", "target", "debug", "yuheng.exe"))
    ap.add_argument("--update", action="store_true", help="显式更新脱敏快照")
    args = ap.parse_args()
    exe = Path(args.exe)
    if not exe.is_file():
        print(f"[contract] FAIL: exe 不存在: {exe}")
        return 1

    SNAPSHOTS.mkdir(parents=True, exist_ok=True)
    snapshots = {}
    failures = []
    with IsolatedDaemon(exe) as daemon:
        for name, path, schema_file, sanitizer in ENDPOINTS:
            schema = load_json(SCHEMAS / schema_file)
            try:
                payload = daemon.get_json(path)
            except Exception as e:
                failures.append(f"{name} ({path}): 请求失败 {e}")
                continue
            errs = validate(payload, schema)
            if errs:
                failures.append(f"{name} ({path}) schema 校验失败: {errs[:5]}")
            snapshots[name] = sanitizer(payload)

    if failures:
        for f in failures:
            print("[contract] FAIL:", f)
        return 1

    manifest = {"schema_version": 1, "contract": "yuheng/http-contract@1", "endpoints": [e[1] for e in ENDPOINTS]}
    if args.update:
        (SNAPSHOTS / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        for name, snap in snapshots.items():
            (SNAPSHOTS / f"{name}.snapshot.json").write_text(json.dumps(snap, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(f"[contract] 已更新 {len(snapshots)} 个脱敏快照")
        return 0

    for name, snap in snapshots.items():
        path = SNAPSHOTS / f"{name}.snapshot.json"
        if not path.is_file():
            failures.append(f"缺少快照文件 {path.name}（先运行 --update 并评审）")
            continue
        expected = load_json(path)
        if expected != snap:
            failures.append(f"{name} 快照漂移：expected={expected} actual={snap}")
    for f in failures:
        print("[contract] FAIL:", f)
    if failures:
        return 1
    print(f"[contract] OK: {len(snapshots)} endpoints schema + snapshot 一致")
    return 0


if __name__ == "__main__":
    sys.exit(main())
