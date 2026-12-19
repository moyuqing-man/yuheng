// M6 界面结构回归：4 组导航、侧栏折叠、右手抽屉、顶栏瘦身、默认对话页。
// 只读文件做静态断言，避免为了测试起浏览器。
import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';
import url from 'node:url';

const here = path.dirname(url.fileURLToPath(import.meta.url));
const html = fs.readFileSync(path.join(here, 'index.html'), 'utf8');
const js = fs.readFileSync(path.join(here, 'main.js'), 'utf8');
const css = fs.readFileSync(path.join(here, 'styles', 'base.css'), 'utf8');

// 1) 侧栏只留 4 个主项，默认对话
const primary = [...html.matchAll(/<button[^>]*class="nav__item[^"]*"[^>]*data-nav="([^"]+)"/g)].map((m) => m[1]);
assert.deepStrictEqual(primary, ['chat', 'bench', 'runs', 'skill']);
assert.ok(/class="nav__item is-active"[^>]*data-nav="chat"/.test(html), '对话应是默认高亮项');
assert.ok(!/class="nav__item[^"]*"[^>]*data-nav="health"/.test(html), '健康自检不应再占一级导航');

// 2) 三组子 Tab + 折叠/抽屉按钮 + 诊断入口
for (const group of ['bench', 'runs', 'skill']) {
  assert.ok(html.includes(`data-sub="${group}"`), `缺少 ${group} 子 Tab`);
}
for (const id of ['railToggle', 'btnInspector', 'chatAssistBtn', 'footVersion']) {
  assert.ok(html.includes(`id="${id}"`), `缺少 #${id}`);
}
assert.ok(html.includes('data-jump="health"'), '设置里应保留诊断入口');

// 3) JS：折叠记忆、快捷键、默认视图、组内高亮
assert.ok(js.includes("RAIL_KEY = 'yuheng.railCollapsed'"), '折叠状态要落 localStorage');
assert.ok(js.includes("k === 'b'") && js.includes("k === 'j'"), 'Ctrl+B / Ctrl+J 快捷键缺失');
assert.ok(js.includes('switchView(\'chat\', { load: false })'), '启动应固定落在对话页');
assert.ok(js.includes('NAV_GROUP'), '主项与子项的归属表缺失');
assert.ok(js.includes("sub.hidden = sub.dataset.sub !== group"), '子 Tab 应按当前组显示');

// 4) CSS：折叠轨道与抽屉
assert.ok(css.includes('.app.is-railed{grid-template-columns:56px'), '缺少 56px 折叠轨道');
assert.ok(css.includes('.app.show-inspector .inspector'), '缺少检查面板抽屉样式');
assert.ok(css.includes('@media (max-width:640px)') && css.includes('grid-row:3'), '窄屏应改成底部 Tab');

// 5) 顶栏瘦身：模式/上下文/手机入口隐藏
assert.ok(css.includes('#modeChip,#ctxChip,#btnMobile{display:none!important}'), '顶栏多余入口应隐藏');

console.log('m6_shell.test.js: all assertions passed');
