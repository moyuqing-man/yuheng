// 自动审批回归：挂起卡片「自动批准此类」一键建规则 + 在线演示版白名单自动放行。
// 静态断言 + 抽出纯函数 autoRuleScopeFor 做行为校验，避免为测试起浏览器。
import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';
import url from 'node:url';

const here = path.dirname(url.fileURLToPath(import.meta.url));
const js = fs.readFileSync(path.join(here, 'main.js'), 'utf8');
const html = fs.readFileSync(path.join(here, 'index.html'), 'utf8');

// 1) 挂起卡片：三个操作按钮（批准执行 / 自动批准此类 / 拒绝）
assert.ok(js.includes('data-pending="approve"'), '缺少「批准执行」按钮');
assert.ok(js.includes('data-pending="auto"'), '缺少「自动批准此类」按钮');
assert.ok(js.includes('data-pending="deny"'), '缺少「拒绝」按钮');
assert.ok(js.includes('自动批准此类'), '按钮文案缺失');

// 2) 一键建规则：走既有 /approval/rules（真实规则 + 规则 id 审计），建立后批准本次并刷新审批中心
assert.ok(js.includes("await api.control('/approval/rules', { action: 'save', tool: pending.name, scope,"), '一键建规则未走 /approval/rules save');
assert.ok(js.includes("note: '挂起卡片一键建立'"), '规则缺少来源备注');
assert.ok(js.includes("toast(`已建立自动审批规则："), '建立规则后缺少提示');
assert.ok(js.includes('await Approvals.reload()'), '建立规则后应刷新审批中心');
assert.ok(js.includes("await proceed('approve', b, '自动审批')"), '建规则后应同时批准本次执行');
assert.ok(js.includes('该工具禁止自动审批'), '禁止类工具应有明确拒绝提示');
assert.ok(js.includes('路径写工具缺少 path'), '路径写工具缺 path 时不应建万能范围规则');

// 3) autoRuleScopeFor 行为：路径工具取目录 /**，根级文件精确匹配，非路径工具 project
const m = js.match(/function autoRuleScopeFor\(tool, args\) \{[\s\S]*?\n    \}/);
assert.ok(m, '缺少 autoRuleScopeFor');
const autoRuleScopeFor = new Function('return ' + m[0])();
assert.strictEqual(autoRuleScopeFor('fs.write', { path: 'labs/demo/a.md' }), 'labs/demo/**');
assert.strictEqual(autoRuleScopeFor('fs.write', { path: './deliverables/x.json' }), 'deliverables/**');
assert.strictEqual(autoRuleScopeFor('fs.write', { path: 'README.md' }), 'README.md');
assert.strictEqual(autoRuleScopeFor('fs.write', {}), '');
assert.strictEqual(autoRuleScopeFor('fs.write', { path: '**/*' }), '');
assert.strictEqual(autoRuleScopeFor('sandbox.write', { path: 'C:\\work\\x\\y.txt' }), 'C:/work/x/**');
assert.strictEqual(autoRuleScopeFor('fs.edit', { path: 'a.md' }), 'project');
assert.strictEqual(autoRuleScopeFor('memory.add', {}), 'project');

// 4) 在线演示版：探测 /__demo/quota 的 auto_approve，仅白名单工具自动放行；本地完整版不触发
assert.ok(js.includes("fetch('/__demo/quota'"), '缺少演示模式探测');
assert.ok(js.includes('j.auto_approve'), '未读取 auto_approve 标志');
assert.ok(js.includes('j.auto_approve_tools'), '未读取网关下发的白名单');
assert.ok(js.includes('演示版自动审批：已自动批准'), '自动放行缺少提示');
const wl = js.match(/const DEMO_AUTO_TOOLS = \[([^\]]+)\]/);
assert.ok(wl, '缺少 DEMO_AUTO_TOOLS');
const tools = [...wl[1].matchAll(/'([^']+)'/g)].map((x) => x[1]);
for (const t of ['fs.write', 'fs.edit', 'doc.render', 'memory.add', 'todo.set']) assert.ok(tools.includes(t), `白名单应包含 ${t}`);
for (const t of ['fs.rm', 'fs.mv', 'shell.run', 'exec', 'msg.send']) assert.ok(!tools.includes(t), `白名单不应包含高危工具 ${t}`);
assert.ok(js.includes("proceed('approve', box.querySelector('[data-pending=\"approve\"]'), '自动审批')"), '自动放行应复用批准续跑流程');
assert.ok(js.includes('!box.isConnected || S.chat.busy'), '自动放行前应确认卡片仍在且未在对话中');
assert.ok(js.includes('let deciding = false;') && js.includes('if (deciding) return;'), '手动批准与自动放行不能同时触发两次续跑');

// 5) 页面版本与缓存标签
assert.ok(html.includes('玉衡 v0.4.3'), '页脚版本未更新');
assert.ok(html.includes('/ui/app/main.js?v=m12'), 'main.js 缓存版本未升级');

console.log('approval_auto.test.mjs: all assertions passed');
