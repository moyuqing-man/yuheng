"""第三方 CAD 后端：探测与无界面执行（FreeCAD / OpenCASCADE）。

为什么要这一层：
  上一版 STEP 由自建写出器生成，只有平面 + 圆柱面，四角圆角是折面，
  也没有任何第三方 CAD 读过。本模块把「曲面圆角 + 真实 B-rep + 公差属性」
  交给真 CAD 内核（FreeCAD 的 OCC），并保留探测结论：没装就自动退回自建链，
  绝不假装做过。

调用约定：
  find_backend() → {"status": "ready"|"missing", "cmd": ..., "version": ...}
  run_script(body, timeout) → 在独立进程里跑 FreeCAD Python 脚本，
                               结果从脚本写出的 JSON 文件读回，stdout 只当日志。
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
# 保持历史 work/cad_backend.json 位置不变；venv 发现必须回到真正仓库根。
PROJECT_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(SCRIPT_DIR)))
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(SCRIPT_DIR))))

CANDIDATE_DIRS = [
    r"C:\Program Files\FreeCAD*\bin",
    r"C:\Program Files (x86)\FreeCAD*\bin",
    os.path.join(os.environ.get("LOCALAPPDATA", ""), "Programs", "FreeCAD*", "bin"),
    os.path.join(os.environ.get("LOCALAPPDATA", ""), "FreeCAD*", "bin"),
    os.path.join(os.environ.get("APPDATA", ""), "FreeCAD*", "bin"),
    os.path.join(os.environ.get("USERPROFILE", ""), "FreeCAD*", "bin"),
    os.path.join(os.environ.get("USERPROFILE", ""), "AppData", "Local", "FreeCAD*", "bin"),
]

EXE_NAMES = ("FreeCADCmd.exe", "freecadcmd.exe", "FreeCADCmd")


def _glob_exe(pattern: str) -> str:
    import glob
    hits = sorted(glob.glob(pattern), key=lambda p: os.path.getmtime(p), reverse=True)
    return hits[0] if hits else ""


def config_path() -> str:
    return os.path.join(PROJECT_ROOT, "work", "cad_backend.json")


def _from_config() -> dict:
    p = config_path()
    if not os.path.exists(p):
        return {}
    try:
        return load_json(p)
    except Exception:
        return {}


def find_backend() -> dict:
    """按 env → 配置 → PATH → 常见安装目录 的顺序找 FreeCADCmd。"""
    env = os.environ.get("PRODUCTCHAIN_FREECAD", "")
    cfg = _from_config()
    tried = []
    for cand, source in [(env, "env:PRODUCTCHAIN_FREECAD"),
                         (cfg.get("freecad_cmd", ""), "work/cad_backend.json")]:
        if cand and os.path.exists(cand):
            return {"status": "ready", "cmd": cand, "source": source,
                    "searched": tried, "checked_at": now_iso()}
        if cand:
            tried.append(cand)
    for name in EXE_NAMES:
        hit = shutil.which(name)
        if hit:
            return {"status": "ready", "cmd": hit, "source": "PATH",
                    "searched": tried, "checked_at": now_iso()}
    for pattern in CANDIDATE_DIRS:
        if not pattern:
            continue
        for name in EXE_NAMES[:2]:
            hit = _glob_exe(os.path.join(pattern, name))
            if hit:
                return {"status": "ready", "cmd": hit, "source": "install-dir",
                        "searched": tried, "checked_at": now_iso()}
    return {"status": "missing", "cmd": "", "source": "",
            "searched": tried, "checked_at": now_iso(),
            "hint": "装 FreeCAD 后重跑，或在 work/cad_backend.json 写 {\"freecad_cmd\": \"...\"}"}


def run_script(body: str, timeout: int = 900, tag: str = "cad") -> dict:
    """跑一段 FreeCAD Python 脚本；脚本必须把结果写到 RESULT_JSON。"""
    backend = find_backend()
    if backend["status"] != "ready":
        return {"ok": False, "status": "missing", "backend": backend, "log": ""}
    tmp = tempfile.mkdtemp(prefix=f"pc_{tag}_")
    script_path = os.path.join(tmp, "run.py")
    out_path = os.path.join(tmp, "result.json")
    header = ("import sys\nRESULT_JSON = r" + repr(out_path) + "\n")
    with open(script_path, "w", encoding="utf-8", newline="\n") as f:
        f.write(header + body)
    cmd = [backend["cmd"], script_path]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout,
                              cwd=tmp, encoding="utf-8", errors="replace")
        log = (proc.stdout or "") + (proc.stderr or "")
        code = proc.returncode
    except subprocess.TimeoutExpired as exc:
        return {"ok": False, "status": "timeout", "backend": backend,
                "log": str(exc)[:4000], "script": script_path}
    result = {}
    if os.path.exists(out_path):
        try:
            result = load_json(out_path)
        except Exception as exc:
            result = {"parse_error": str(exc)}
    return {"ok": code == 0 and bool(result), "status": "ok" if code == 0 else "error",
            "backend": backend, "exit_code": code, "result": result,
            "log": log[-4000:], "script_dir": tmp}


# ---------------------------------------------------------------- OCP（OpenCASCADE）后端

OCP_PROBE = ("import importlib.metadata as m;"
             "from OCP.BRepCheck import BRepCheck_Analyzer;"
             "print(m.version('cadquery-ocp'))")


def _current_python_has_ocp() -> bool:
    """只查 spec，不在父进程真正加载 OCP/DLL；find_ocp 随后会做 -c 实测。"""
    try:
        import importlib.util
        return importlib.util.find_spec("OCP") is not None
    except Exception:
        return False


def _dedupe_commands(commands: list[list[str]]) -> list[list[str]]:
    out = []
    seen = set()
    for cmd in commands:
        if not cmd or not cmd[0]:
            continue
        normalized = list(cmd)
        first = normalized[0]
        if os.path.isabs(first) or "/" in first or "\\" in first:
            normalized[0] = os.path.normcase(os.path.abspath(first))
        key = tuple(normalized)
        if key in seen:
            continue
        seen.add(key)
        out.append([str(part) for part in cmd])
    return out


def _python_candidates(probe_current: bool = True) -> list[list[str]]:
    """统一 OCP 子进程发现顺序；不新增机器专属绝对路径。"""
    out: list[list[str]] = []
    configured = os.environ.get("YUHENG_PYTHON", "").strip()
    if configured:
        out.append([configured])
    if not probe_current or _current_python_has_ocp():
        out.append([sys.executable])
    venv_python = os.path.join(
        REPO_ROOT, ".venv",
        "Scripts", "python.exe" if os.name == "nt" else "python",
    ) if os.name == "nt" else os.path.join(REPO_ROOT, ".venv", "bin", "python")
    if os.path.isfile(venv_python):
        out.append([venv_python])
    for exe, args in (("py", ["-3.11"]), ("py", ["-3.12"]), ("python3.11", []),
                      ("python3.12", []), ("python", [])):
        hit = shutil.which(exe)
        if hit:
            out.append([hit] + args)
    return _dedupe_commands(out)


def find_ocp() -> dict:
    """找带 OCP（OpenCASCADE 官方 Python 绑定）的解释器。"""
    try:
        cfg = _from_config()
    except Exception:
        cfg = {}
    forced = cfg.get("ocp_python") or []
    cands = [[forced] if isinstance(forced, str) else list(forced)] if forced else []
    cands += _python_candidates()
    cands = _dedupe_commands(cands)
    tried = []
    for cmd in cands:
        if not cmd or not cmd[0]:
            continue
        try:
            proc = subprocess.run(cmd + ["-c", OCP_PROBE], capture_output=True, text=True,
                                  timeout=60, encoding="utf-8", errors="replace")
            if proc.returncode == 0:
                ver = (proc.stdout or "").strip().splitlines()[-1] if proc.stdout else ""
                return {"status": "ready", "cmd": cmd, "version": ver,
                        "source": "config" if forced else "auto",
                        "checked_at": now_iso()}
            tried.append({"cmd": cmd, "err": (proc.stderr or "")[-200:]})
        except Exception as exc:
            tried.append({"cmd": cmd, "err": str(exc)[:200]})
    return {"status": "missing", "cmd": [], "tried": tried, "checked_at": now_iso()}


def run_ocp(script_path: str, args: list, timeout: int = 1800, tag: str = "ocp") -> dict:
    ocp = find_ocp()
    if ocp["status"] != "ready":
        return {"ok": False, "status": "missing", "backend": ocp, "log": ""}
    script = os.path.abspath(script_path)
    try:
        proc = subprocess.run(ocp["cmd"] + [script] + [str(a) for a in args],
                              capture_output=True, text=True, timeout=timeout,
                              encoding="utf-8", errors="replace")
    except subprocess.TimeoutExpired as exc:
        return {"ok": False, "status": "timeout", "backend": ocp, "log": str(exc)[:2000]}
    return {"ok": proc.returncode == 0, "status": "ok" if proc.returncode == 0 else "error",
            "backend": ocp, "exit_code": proc.returncode,
            "log": ((proc.stdout or "") + (proc.stderr or ""))[-4000:]}


def probe() -> dict:
    """只取版本号，成本低；写进报告作为“确实装了”的证据。"""
    backend = find_backend()
    if backend["status"] != "ready":
        return backend
    body = """
import FreeCAD
info = {"version": ".".join(str(x) for x in FreeCAD.Version()[:3]),
        "build": FreeCAD.Version()[3] if len(FreeCAD.Version()) > 3 else ""}
import json
open(RESULT_JSON, "w", encoding="utf-8").write(json.dumps(info))
"""
    out = run_script(body, timeout=120, tag="probe")
    backend.update({"version": (out.get("result") or {}).get("version"),
                    "build": (out.get("result") or {}).get("build"),
                    "probe_ok": out.get("ok", False),
                    "log_tail": (out.get("log") or "")[-600:]})
    return backend


if __name__ == "__main__":
    import pprint
    pprint.pprint(probe())