// WP4 上下文预算展示纯函数测试：node ui/app/context_budget.test.mjs
import assert from 'node:assert';
import { budgetRows } from './views/model-center.js';
import {
  shortTokens,
  usageSummary,
  contextMeter,
  clampCtxLimit,
  ctxStepFor,
} from './core/format.js';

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

// 5) 紧凑 token 数：9,444 -> 9.4k，500,000 -> 500k
assert.strictEqual(shortTokens(9444), '9.4k');
assert.strictEqual(shortTokens(500000), '500k');
assert.strictEqual(shortTokens(2100), '2.1k');
assert.strictEqual(shortTokens(900), '900');
assert.strictEqual(shortTokens(NaN), '—');

// 6) 每轮用量行：输入/输出/合计 + 口径；缺失不显示假 0
const line = usageSummary({ prompt: 900, completion: 334, total: 1234, calls: 2, source: 'api' });
assert.ok(line.includes('1,234 tokens'));
assert.ok(line.includes('输入 900') && line.includes('输出 334'));
assert.ok(line.includes('2 次调用') && line.includes('API 计费口径'));
assert.strictEqual(usageSummary({ total: 0 }), '');
assert.strictEqual(usageSummary(null), '');
assert.ok(usageSummary({ prompt: 10, completion: 5, total: 15, calls: 1, source: 'estimate' }).includes('按字符估算'));

// 7) 上下文用量百分比：分母是模型窗口（500k），不是历史预算
const meter = contextMeter({
  plan: { context_window: 500000, available_input: 487000 },
  context: { used_tokens: 9444 },
});
assert.strictEqual(meter.pctText, '2%');
assert.strictEqual(meter.usedText, '9.4k');
assert.strictEqual(meter.windowText, '500k');
assert.strictEqual(meter.tone, 'ok');
assert.ok(meter.text.includes('9.4k / 500k'));
const hot = contextMeter({
  plan: { context_window: 8192 },
  context: { used_tokens: 8000 },
});
assert.strictEqual(hot.tone, 'danger');
assert.strictEqual(hot.pct, 98);
assert.strictEqual(hot.width, 97.65625);

// 8) 滑杆上限夹取：最大不能超过模型可用上限；0=自动
assert.strictEqual(clampCtxLimit(0, 8192), 0);
assert.strictEqual(clampCtxLimit(999999, 4096), 4096);
assert.strictEqual(clampCtxLimit(10, 4096), 512);
assert.strictEqual(clampCtxLimit(3000, 4096), 3000);
assert.strictEqual(clampCtxLimit(1234.6, 0), 0);
assert.strictEqual(ctxStepFor(500000), 2048);
assert.strictEqual(ctxStepFor(8192), 256);
assert.strictEqual(ctxStepFor(2048), 64);

console.log('context_budget.test.mjs: ok');
