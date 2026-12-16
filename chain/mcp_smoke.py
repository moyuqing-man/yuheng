#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""E3 · MCP 接线冒烟：真的起一个 stdio server，走 initialize → tools/list → tools/call。

只证明「能连通一次」，不证明 AI 客户端里的完整编排；结论写
`work/atlas4/mcp_smoke.json`，并生成 `docs/MCP.md`。

用法：
  py -3.11 chain/mcp_smoke.py
"""

from __future__ import annotations

import json
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SERVER = os.path.join(ROOT, "chain", "mcp_server.py")
_MCP_OUT = os.environ.get("PRODUCTCHAIN_MCP_OUT", "").strip()
OUT = (os.path.abspath(_MCP_OUT) if _MCP_OUT
       else os.path.join(ROOT, "work", "atlas4", "mcp_smoke.json"))


def main() -> int:
    msgs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize",
         "params": {"protocolVersion": "2024-11-05", "capabilities": {},
                    "clientInfo": {"name": "mcp-smoke", "version": "1.0"}}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
        {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
         "params": {"name": "designchain_gates", "arguments": {}}},
    ]
    stdin = "\n".join(json.dumps(m, ensure_ascii=False) for m in msgs) + "\n"
    proc = subprocess.run([sys.executable, SERVER], input=stdin, cwd=ROOT,
                          capture_output=True, text=True, encoding="utf-8",
                          errors="replace", timeout=180)
    replies = []
    for line in (proc.stdout or "").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            replies.append(json.loads(line))
        except Exception:
            pass
    by_id = {r.get("id"): r for r in replies if isinstance(r, dict)}
    init = by_id.get(1, {}).get("result") or {}
    tools = ((by_id.get(2, {}).get("result") or {}).get("tools") or [])
    call = by_id.get(3, {}).get("result") or {}
    content = call.get("content") or []
    gate_payload = {}
    try:
        gate_payload = json.loads(content[0]["text"]) if content else {}
    except Exception:
        pass
    checks = [
        {"id": "MCP-1", "name": "initialize 返回 serverInfo",
         "value": init.get("serverInfo", {}).get("name"),
         "pass": init.get("serverInfo", {}).get("name") == "designchain"},
        {"id": "MCP-2", "name": "tools/list 工具数", "value": len(tools),
         "pass": len(tools) >= 6},
        {"id": "MCP-3", "name": "tools/call designchain_gates",
         "value": bool(gate_payload.get("gates")),
         "pass": bool(gate_payload.get("gates")) and not call.get("isError")},
    ]
    ok = all(c["pass"] for c in checks) and proc.returncode == 0
    report = {"schema": "designchain/mcp-smoke@1", "server": SERVER,
              "config": os.path.join(ROOT, "config", "mcp.json"),
              "checks": checks, "pass": ok,
              "stderr_tail": (proc.stderr or "")[-800:],
              "tool_names": [t.get("name") for t in tools]}
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8") as f:
        json.dump(report, f, ensure_ascii=False, indent=2)
    md = ["# MCP 接线（E3）", "",
          f'> 生成于 {os.path.basename(OUT)} · 结论 **{"pass" if ok else "fail"}**', "",
          "`config/mcp.json`（同步自 `.trae/mcp.json`）里挂了两个 stdio server：`designchain`（本项目门禁/复跑/PMI）"
          "与 `meshforge`（3D 资产编排）。冒烟测试真的起了进程，依次发 "
          "`initialize` → `tools/list` → `tools/call`。", "",
          "| 编号 | 检查 | 实测 | 判定 |", "|---|---|---|---|"]
    for c in checks:
        md.append(f'| {c["id"]} | {c["name"]} | {c["value"]} | {"pass" if c["pass"] else "fail"} |')
    md += ["", f'- 工具：{", ".join(report["tool_names"])}', "",
           "边界：只证明服务端协议连通与一个只读工具可用；没有在 AI 客户端里做完整编排。", ""]
    _docs_env = os.environ.get("PRODUCTCHAIN_MCP_DOCS", "").strip()
    doc_dirs = ([d for d in _docs_env.split(os.pathsep) if d.strip()] if _docs_env
                else [os.path.join(ROOT, "docs", "atlas4"),
                      os.path.join(ROOT, "output", "drone-full", "docs")])
    for d in doc_dirs:
        if os.path.isdir(d):
            with open(os.path.join(d, "MCP.md"), "w", encoding="utf-8") as f:
                f.write("\n".join(md))
    print(json.dumps({"pass": ok, "tools": len(tools),
                      "checks": {c["id"]: c["pass"] for c in checks}}, ensure_ascii=False))
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
