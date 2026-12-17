// WP4 上下文预算展示纯函数测试：node ui/app/context_budget.test.mjs
import assert from 'node:assert';
import { budgetRows } from './views/model-center.js';

// 1) 已知窗口：显示数值，不标“估算上限”
const known = budgetRows({
  context_window: 8192,
  window_known: true,
  output_reserve: 2048,
  system_tools_tokens: 1200,
  history_limit: 4154,
  history_limit_source: 'auto',
  context_auto: true,
});
assert.strictEqual(known.length, 6);
const knownWindow = known.find(([k]) => k === '模型窗口')[1];
assert.ok(knownWindow.includes('8,192'), '应显示真实窗口值');
assert.ok(!knownWindow.includes('估算'), '已知窗口不得标注估算上限');

// 2) 未知窗口：必须显式标“估算上限”，不能冒充真实窗口
const unknown = budgetRows({
  context_window: 12000,
  window_known: false,
  history_limit_source: 'auto',
  context_auto: true,
});
const unknownWindow = unknown.find(([k]) => k === '模型窗口')[1];
assert.ok(unknownWindow.includes('估算上限'), '未知窗口必须标注估算上限');
assert.ok(unknownWindow.includes('12,000'));

// 3) 手动口径与自动开关如实展示
const manual = budgetRows({
  window_known: true,
  context_window: 4096,
  history_limit_source: 'manual',
  context_auto: false,
});
assert.strictEqual(manual.find(([k]) => k === '历史口径')[1], '手动上限');
assert.strictEqual(manual.find(([k]) => k === '自动调节')[1], '关');

// 4) 空输入不崩溃，缺值显示占位而不是 0
const empty = budgetRows(null);
assert.strictEqual(empty.length, 6);
assert.ok(empty.find(([k]) => k === '输出预留')[1].includes('—'));

console.log('context_budget.test.mjs: ok');
