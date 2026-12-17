// 模板 XSS 边界测试：node ui/app/templates.test.mjs
import assert from 'node:assert';
import { modelRow } from './templates/model-row.js';
import { routeRow } from './templates/route-row.js';
import { emptyState } from './templates/empty-state.js';
import { errorState } from './templates/error-state.js';

const evil = '<script>alert(1)</script>"\'&';
const url = 'javascript:alert(1)';

// 1) 模型行：名称/服务商/状态/错误全部转义，不出现原始脚本或 javascript: 链接
const row = modelRow({
  id: 'm1" onmouseover="x',
  name: evil,
  meta: url,
  status: evil,
  tone: 'bad',
  tags: [evil],
  error: evil,
  kind: 'cloud',
});
assert.ok(!row.includes('<script>'), 'modelRow 不得包含未转义 script');
assert.ok(row.includes('&lt;script&gt;'), 'modelRow 应转义尖括号');
assert.ok(!/onmouseover\s*=\s*"/.test(row), 'modelRow 属性必须转义引号');
assert.ok(!row.includes('href="javascript:'), '不得生成 javascript: 链接');

// 2) 路由行
const rrow = routeRow({ id: 'r" onclick="x', label: evil, model: url, base_url: evil, last_status: 'fail', legacy: true });
assert.ok(!rrow.includes('<script>'));
assert.ok(!rrow.includes('onclick="'));
assert.ok(rrow.includes('旧配置'));

// 3) 空状态/错误状态：空值、超长文本与引号安全
const e = emptyState({ title: evil, detail: url, action: { label: evil, action: 'go' } });
assert.ok(!e.includes('<script>'));
assert.ok(e.includes('&lt;script&gt;'));
assert.ok(emptyState().includes('暂无数据'));
const long = 'x'.repeat(100000);
assert.ok(emptyState({ title: long }).length > 100000);
const err = errorState({ title: evil, detail: evil, code: evil });
assert.ok(!err.includes('<script>'));
assert.ok(err.includes('role="alert"'));
assert.ok(errorState({}).includes('加载失败'));

console.log('templates.test.mjs: ok');
