# MCP 接线（E3）

> 生成于 mcp_smoke.json · 结论 **pass**

`.trae/mcp.json` 里挂了两个 stdio server：`designchain`（本项目门禁/复跑/PMI）与 `meshforge`（3D 资产编排）。冒烟测试真的起了进程，依次发 `initialize` → `tools/list` → `tools/call`。

| 编号 | 检查 | 实测 | 判定 |
|---|---|---|---|
| MCP-1 | initialize 返回 serverInfo | designchain | pass |
| MCP-2 | tools/list 工具数 | 6 | pass |
| MCP-3 | tools/call designchain_gates | True | pass |

- 工具：designchain_env, designchain_gates, designchain_steps, designchain_run, designchain_gap_register, designchain_pmi

边界：只证明服务端协议连通与一个只读工具可用；没有在 AI 客户端里做完整编排。
