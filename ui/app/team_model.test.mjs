// PC-34 / PC-52 前端渲染基本测试：node ui/app/team_model.test.js
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
const __dirname = path.dirname(fileURLToPath(import.meta.url));
import assert from 'node:assert';

const src = fs.readFileSync(path.join(__dirname, 'main.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, 'index.html'), 'utf8');

// 1) 提取纯函数 modelInfo 并实际执行（同模型多角色如实显示同一模型名）
const m = src.match(/function modelInfo\(a\) \{[\s\S]*?\n    \}/);
assert.ok(m, 'main.js 应有 modelInfo(a)');
const modelInfo = new Function(`${m[0]}; return modelInfo;`)();
const a1 = { identity: { model: { status: 'bound', model: 'deepseek-chat', provider: 'deepseek' } } };
const a2 = { identity: { model: { status: 'bound', model: 'deepseek-chat', provider: 'deepseek' } } };
assert.strictEqual(modelInfo(a1).name, 'deepseek-chat');
assert.strictEqual(modelInfo(a2).name, 'deepseek-chat');
assert.strictEqual(modelInfo(a1).statusText, '已绑定');
const unbound = modelInfo({ model: { status: 'unbound', model: '' } });
assert.strictEqual(unbound.name, '');
assert.ok(unbound.statusText.includes('未绑定'));
const invalid = modelInfo({ model: { status: 'invalid', model: 'deepseek-chat' } });
assert.ok(invalid.statusText.includes('失效'));
assert.strictEqual(invalid.tone, 'is-bad');

// 2) 渲染入口与详情弹层存在
for (const needle of [
  'data-member="${esc(a.agent_id)}"',
  'function openMember(id)',
  'openMember(m.dataset.member)',
  'bub__model',
  'dec__model',
  'memberDetail',
]) {
  assert.ok(src.includes(needle), `main.js 缺少 ${needle}`);
}
const css = ['tokens', 'base', 'components', 'views']
  .map((n) => fs.readFileSync(path.join(__dirname, 'styles', `${n}.css`), 'utf8'))
  .join('\n');
for (const needle of ['id="mMember"', 'id="teamModelTags"', 'id="memberDetail"']) {
  assert.ok(html.includes(needle), `index.html 缺少 ${needle}`);
}
assert.ok(css.includes('.md__kv'), '外链 CSS 缺少 .md__kv');

// 3) openMember 渲染内容检查（最小 DOM 桩）
const fnOpen = src.match(/function openMember\(id\) \{[\s\S]*?\n    \}/);
assert.ok(fnOpen, 'main.js 应有 openMember(id)');
const els = { mMember: { hidden: true }, memberDetail: { innerHTML: '' }, mmTitle: { textContent: '' } };
const sandbox = {
  $: (id) => els[id] || null,
  agentOf: (id) =>
    id === 'agent_a'
      ? {
          agent_id: 'agent_a',
          name: '寻真',
          role_title: '搜索',
          slot: 'search',
          capabilities: { search: 0.9 },
          identity: {
            schema: 'team.identity@1',
            can_write: false,
            duties: '检索与查证资料，给出带出处的事实与证据路径。',
            permissions: { approval: '写/执行类工具仍需用户确认' },
            output_contract: { schema: 'opinion.card@1', headline_max_chars: 40 },
            tools: { count: 30, readonly_count: 30, write_count: 0 },
            model: {
              status: 'bound',
              model: 'deepseek-chat',
              provider: 'deepseek',
              base_url_masked: 'https://api.deepseek.com/…',
              requested_route_id: 2,
              bound: true,
            },
          },
          usage: { tokens: 120, calls: 2 },
          history: [],
        }
      : null,
  avatarOf: () => '',
  esc: (x) => String(x == null ? '' : x),
  num: (n, d) =>
    n == null || n === '' || Number.isNaN(Number(n))
      ? '—'
      : d == null
        ? String(Number(n))
        : Number(n).toFixed(d),
  ago: () => '刚刚',
  modelInfo,
};
const render = new Function(
  'sandbox',
  `
  with (sandbox) {
    ${fnOpen[0]}
    openMember('agent_a');
    return $('memberDetail').innerHTML;
  }
`,
);
const rendered = render(sandbox);
for (const needle of [
  '寻真',
  '搜索',
  '检索与查证资料',
  '只读（禁止写/执行工具）',
  'deepseek-chat',
  'provider',
  'deepseek',
  'https://api.deepseek.com/…',
  '120',
  'opinion.card@1',
]) {
  assert.ok(rendered.includes(needle), `成员详情卡缺少 ${needle}`);
}
assert.strictEqual(els.mMember.hidden, false);
console.log('team_model.test.js: all assertions passed');
