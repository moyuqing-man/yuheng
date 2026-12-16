// PC-26 / PC-27 / PC-22 前端基本测试：node ui/app/assistant_ui.test.js
const fs = require('fs');
const path = require('path');
const assert = require('assert');

const src = fs.readFileSync(path.join(__dirname, 'app.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, 'index.html'), 'utf8');

// 1) 助手视图 / 模式徽标 / 顶部路线条 / 团队真实通道与任务页签 结构存在
for (const needle of [
  'data-nav="assistant"',
  'data-view-panel="assistant"',
  'id="modeChip"',
  'id="modeChipLabel"',
  'id="topRoute"',
  'id="assistModeCard"',
  'id="assistSuggestions"',
  'id="assistReminders"',
  'id="assistGoals"',
  'id="assistChecklist"',
  'id="assistInbox"',
  'id="teamChannelStatus"',
  'id="teamChannelDeliveries"',
  'id="teamTasks"',
  'data-team-tab="tasks"',
  'data-team-pane="tasks"',
  'id="teamChannelReal"',
]) {
  assert.ok(html.includes(needle), `index.html 缺少 ${needle}`);
}
for (const needle of [
  'const Assistant = (function () {',
  'function applyMode(m)',
  'navTeam.hidden = solo',
  "v === 'team' && S.mode && S.mode.effective === 'solo'",
  'Assistant.start();',
  'Assistant.reload().catch',
  'function dlvBadge(d)',
  'async function loadTasks()',
  'function renderTasks()',
  'data-asg-approve',
  'data-mode-set="team"',
  'shared_model_confirm',
  'confirm_shared',
]) {
  assert.ok(src.includes(needle), `app.js 缺少 ${needle}`);
}
assert.ok(!src.includes('旧版自定义通道（outbox 桥接'), '旧版假 outbox 表单应从团队通道 UI 移除');
assert.ok(!html.includes('旧版自定义通道（outbox 桥接'), '旧版假 outbox 表单应从 index.html 移除');

// 2) 真实投递徽标纯函数：未连接/已发送/已回调/失败 状态文案
const m = src.match(/function dlvBadge\(d\) \{[\s\S]*?\n    \}/);
assert.ok(m, 'app.js 应有 dlvBadge(d)');
const dlvBadge = new Function('esc', `${m[0]}; return dlvBadge;`)((x) => String(x == null ? '' : x));
assert.ok(dlvBadge({ state: 'acked' }).includes('回调已确认'));
assert.ok(dlvBadge({ state: 'not_connected' }).includes('未外发'));
assert.ok(dlvBadge({ state: 'sent', callback: true }).includes('等待回调'));
assert.ok(dlvBadge({ state: 'sent', callback: false }).includes('仅通知'));
assert.ok(dlvBadge({ state: 'failed' }).includes('发送失败'));
assert.strictEqual(dlvBadge(null), '');

console.log('assistant_ui.test.js: all assertions passed');
