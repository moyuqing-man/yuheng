// WP3 模型中心纯函数测试：node ui/app/model_center.test.mjs
import assert from 'node:assert';
import { PROVIDERS, providerPreset, groupRoutes, routeTone, modelRowModel } from './views/model-center.js';
import { modelRow } from './templates/model-row.js';

// 1) 服务商预设只填 base_url，不内置共享 Key
assert.ok(PROVIDERS.length >= 5);
for (const p of PROVIDERS) {
  assert.ok(!('api_key' in p) && !('key' in p), '预设不得内置任何共享 Key');
}
assert.strictEqual(providerPreset('deepseek').base, 'https://api.deepseek.com/v1');
assert.strictEqual(providerPreset('unknown-id').id, 'custom');

// 2) 本地/云端始终上下分组，空分组保留
const routes = [
  { id: 1, label: '本地', model: 'qwen', local: true, enabled: true, last_status: 'ok', context_window: 8192 },
  { id: 2, label: '云端', model: 'deepseek-chat', base_url: 'https://api.deepseek.com/v1', enabled: true, last_status: 'idle' },
  { id: 3, label: '停用', model: 'gpt-4o', enabled: false, last_status: 'fail' },
];
const g = groupRoutes(routes);
assert.strictEqual(g.local.length, 1);
assert.strictEqual(g.cloud.length, 2);
assert.strictEqual(groupRoutes([]).local.length, 0);
assert.strictEqual(groupRoutes([]).cloud.length, 0);

// 3) 行模型：当前标签、上下文标签、失败原因、停用态
const m1 = modelRowModel(routes[0], 1);
assert.strictEqual(m1.tone, 'ok');
assert.ok(m1.tags.includes('当前'));
assert.ok(m1.tags.includes('ctx 8192'));
const m3 = modelRowModel(routes[2], 1);
assert.strictEqual(m3.status, '已停用');
assert.strictEqual(m3.tone, 'idle');
assert.strictEqual(m3.error, '');
assert.strictEqual(routeTone({ enabled: true, last_status: 'fail' }), 'bad');

// 4) 行模板转义用户/服务端字段（模型名、错误、base_url）
const evil = '<img src=x onerror=alert(1)>"';
const row = modelRow(modelRowModel({ id: 9, label: evil, model: evil, base_url: evil, enabled: true, last_status: 'fail', last_error: evil }, 9));
assert.ok(!row.includes('<img'), '模型行不得包含未转义 HTML');
assert.ok(row.includes('&lt;img'));
assert.ok(row.includes('role="alert"'));

console.log('model_center.test.mjs: ok');
