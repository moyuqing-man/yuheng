"""E3 · 项目 MCP server（stdio，零依赖 JSON-RPC）。

把「设计资产编译器」的只读查询与受控复跑包成 MCP 工具，供 AI 客户端直接调用：
  - designchain_env          锁版本环境自检（不含 import，秒级）
  - designchain_gates        读 deliverables/drone-product/gates 的总账
  - designchain_steps        列出 chain/pipeline.atlas4.json 的步骤
  - designchain_run          受控复跑（只允许跑 pipeline 里登记的步骤）
  - designchain_gap_register 读 spec gap 登记册
  - designchain_pmi          读 AP242 PMI 报告

协议：MCP 2024-11-05，stdio 按行 JSON。启动：
  py -3.11 chain/mcp_server.py

安全边界：没有任意 shell；`designchain_run` 只接受 pipeline 里的 step id，
底层仍走 `chain/run_chain.py --all --skip ...`，不会执行用户拼接的命令。
"""

from __future__ import annotations

import json
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROTOCOL = "2024-11-05"
SERVER = {"name": "designchain", "version": "1.0.0"}

TOOLS = [
    {
        "name": "designchain_env",
        "description": "锁版本环境自检：Python 版本、必需/可选包、外部工具（kicad-cli/Blender/ffmpeg）。",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "designchain_gates",
        "description": "读 G7–G13 门禁总账（deliverables/drone-product/gates/index.json 与逐门 JSON）。",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "designchain_steps",
        "description": "列出 chain/pipeline.atlas4.json 的步骤 id / 名称 / 是否慢步骤。",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "designchain_run",
        "description": "受控复跑：只跑 pipeline 中登记的步骤；可 skip 指定 id，fast 跳过 3D 重建。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "skip": {"type": "array", "items": {"type": "string"},
                         "description": "要跳过的 step id"},
                "fast": {"type": "boolean", "default": False},
            },
        },
    },
    {
        "name": "designchain_gap_register",
        "description": "读 spec gap 登记册（owner / 关闭判据 / 关联门禁 / 状态）。",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "designchain_pmi",
        "description": "读单件 AP242 语义 PMI 报告（基准/标注/关联与校验结果）。",
        "inputSchema": {"type": "object", "properties": {}},
    },
]


def load_json(rel: str):
    p = os.path.join(ROOT, rel)
    if not os.path.exists(p):
        return {"exists": False, "path": p}
    with open(p, "r", encoding="utf-8-sig") as f:
        return json.load(f)


def run_script(script: str, args: list, timeout: int = 180) -> dict:
    cmd = [sys.executable, os.path.join(ROOT, script), *args]
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True,
                          encoding="utf-8", errors="replace", timeout=timeout)
    return {"code": proc.returncode, "stdout": (proc.stdout or "")[-4000:],
            "stderr": (proc.stderr or "")[-1500:]}


def call_tool(name: str, args: dict) -> dict:
    if name == "designchain_env":
        out = os.path.join(ROOT, "work", "atlas4", "env_selfcheck.json")
        r = run_script("chain/env_lock.py", ["--skip-import", "--out", out, "--json"])
        try:
            data = json.loads(r["stdout"])
        except Exception:
            data = {"raw": r["stdout"], "stderr": r["stderr"], "code": r["code"]}
        return {"env": data}
    if name == "designchain_gates":
        idx = load_json("deliverables/drone-product/gates/index.json")
        gates = {}
        gdir = os.path.join(ROOT, "deliverables", "drone-product", "gates")
        if os.path.isdir(gdir):
            for fn in sorted(os.listdir(gdir)):
                if fn.startswith("G") and fn.endswith(".json"):
                    d = load_json(os.path.join("deliverables/drone-product/gates", fn))
                    gates[d.get("gate", fn[:-5])] = {
                        "status": d.get("status"), "pass": d.get("pass"),
                        "violations": len(d.get("violations") or [])}
        return {"index": idx, "gates": gates}
    if name == "designchain_steps":
        plan = load_json("chain/pipeline.atlas4.json")
        return {"steps": [{"id": s.get("id"), "name": s.get("name"),
                           "slow": bool(s.get("slow"))}
                          for s in plan.get("steps") or []]}
    if name == "designchain_run":
        plan = load_json("chain/pipeline.atlas4.json")
        ids = [s.get("id") for s in plan.get("steps") or []]
        skip = [s for s in (args.get("skip") or []) if s in ids]
        argv = ["--all"]
        if args.get("fast"):
            argv.append("--fast")
        if skip:
            argv += ["--skip", ",".join(skip)]
        r = run_script("chain/run_chain.py", argv, timeout=3600)
        return {"run": r, "report": load_json("work/atlas4/onecmd_report.json")}
    if name == "designchain_gap_register":
        return {"gap_register": load_json("work/atlas4/gap_register.json")}
    if name == "designchain_pmi":
        return {"pmi": load_json("work/atlas4/parts/pmi_report.json")}
    raise KeyError(f"未知工具：{name}")


def reply(obj: dict) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def handle(msg: dict):
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "initialize":
        return reply({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": PROTOCOL,
            "capabilities": {"tools": {"listChanged": False}},
            "serverInfo": SERVER}})
    if method in ("notifications/initialized", "notifications/cancelled"):
        return None
    if method == "ping":
        return reply({"jsonrpc": "2.0", "id": mid, "result": {}})
    if method == "tools/list":
        return reply({"jsonrpc": "2.0", "id": mid, "result": {"tools": TOOLS}})
    if method == "tools/call":
        name = params.get("name")
        try:
            data = call_tool(name, params.get("arguments") or {})
            text = json.dumps(data, ensure_ascii=False)[:20000]
            return reply({"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": text}], "isError": False}})
        except Exception as exc:  # noqa: BLE001 - MCP 需要把错误回给客户端
            return reply({"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": f"{type(exc).__name__}: {exc}"}],
                "isError": True}})
    if mid is not None:
        reply({"jsonrpc": "2.0", "id": mid,
               "error": {"code": -32601, "message": f"Method not found: {method}"}})
    return None


def main() -> int:
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            reply({"jsonrpc": "2.0", "id": None,
                   "error": {"code": -32700, "message": "Parse error"}})
            continue
        handle(msg)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
