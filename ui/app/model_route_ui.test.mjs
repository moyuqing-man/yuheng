// WP2/WP3 模型状态与降级提示纯函数测试：node ui/app/model_route_ui.test.js
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
const __dirname = path.dirname(fileURLToPath(import.meta.url));
import assert from 'node:assert';

const src = fs.readFileSync(path.join(__dirname, 'main.js'), 'utf8');

function extract(name) {
  const m = src.match(new RegExp(`function ${name}\\([\\s\\S]*?\\n  \\}`));
  assert.ok(m, `main.js 应包含 ${name} 纯函数`);
  return new Function(`${m[0]}; return ${name};`)();
}

const activeModelInfo = extract('activeModelInfo');
const fallbackNoticeText = extract('fallbackNoticeText');

// 1) 优先显示 selected_model / selected_route_id，而不是旧 config.model
const cfg = {
  configured: true,
  model: 'old-model',
  base_url: 'http://127.0.0.1:8090/v1',
  local: true,
  selected_route_id: 2,
  selected_model: 'cloud-model',
  selected_label: '云端',
  routes: [
    { id: 1, label: '首选', model: 'first-model', local: true },
    { id: 2, label: '云端', model: 'cloud-model', local: false },
  ],
};
const info = activeModelInfo(cfg);
assert.strictEqual(info.model, 'cloud-model');
assert.strictEqual(info.local, false);
assert.strictEqual(info.label, 'cloud-model · 云端');
assert.strictEqual(info.route.id, 2);

// 2) 降级提示：首次/最后一次与累计次数
const fb = fallbackNoticeText({ from: '首选', to: '备用', count: 2 });
assert.ok(fb.includes('首选失败，已切换'));
assert.ok(fb.includes('首选 → 备用'));
assert.ok(fb.includes('累计 2 次'));
assert.strictEqual(fallbackNoticeText(null), '');

const withFb = activeModelInfo({ ...cfg, active_fallback: true, fallback_from_label: '首选', fallback_to_label: '云端', fallback_count: 3 });
assert.strictEqual(withFb.fallback.from, '首选');
assert.strictEqual(withFb.fallback.to, '云端');
assert.strictEqual(withFb.fallback.count, 3);

// 3) 未配置/空配置不伪造模型
assert.strictEqual(activeModelInfo(null).label, '');
assert.strictEqual(activeModelInfo({ configured: false }).label, '');

// 4) SSE route 事件与结果降级处理已接线
for (const needle of [
  "ev.event === 'route'",
  'S.routeFallback =',
  'result.fallback_count > 0',
  'activeModelInfo(S.config)',
  'fallbackNoticeText',
]) {
  assert.ok(src.includes(needle), `main.js 缺少 ${needle}`);
}

console.log('model_route_ui.test.js: ok');
