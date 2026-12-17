// WP0.F 最小恢复状态测试：node ui/app/recovery_state.test.js
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
const __dirname = path.dirname(fileURLToPath(import.meta.url));
import assert from 'node:assert';

const src = fs.readFileSync(path.join(__dirname, 'main.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, 'index.html'), 'utf8');
const match = src.match(/function recoveryState\([\s\S]*?\n  \}/);
assert.ok(match, 'main.js 应包含 recoveryState 纯函数');
const recoveryState = new Function(`${match[0]}; return recoveryState;`)();

const normal = recoveryState({
  health: { db_available: true, root_missing: false },
  project: { root_missing: false },
  projectList: { projects: [] },
  config: { routes: [] },
});
assert.strictEqual(normal.visible, false);
assert.strictEqual(normal.kind, '');

const missing = recoveryState({
  health: { db_available: true },
  project: { root_missing: true, root: 'T:\\deleted\\workspace' },
  projectList: { projects: [{ slug: 'workspace' }] },
});
assert.strictEqual(missing.visible, true);
assert.strictEqual(missing.kind, 'root_missing');
assert.ok(missing.detail.includes('T:\\deleted\\workspace'));

const storage = recoveryState({
  health: { db_available: false, storage_error: '数据库无法打开或路径不可访问' },
  project: null,
  projectList: { degraded: true, storage_error: '数据库无法打开或路径不可访问' },
  config: { storage_error: '数据库无法打开或路径不可访问' },
});
assert.strictEqual(storage.visible, true);
assert.strictEqual(storage.kind, 'storage');
assert.ok(storage.title.includes('不能据此判断'));

for (const id of [
  'recoveryBanner',
  'recoverySwitch',
  'recoveryRechoose',
  'recoverySettings',
]) {
  assert.ok(html.includes(`id="${id}"`), `index.html 缺少 ${id}`);
}
for (const needle of [
  'recoverySwitch.addEventListener',
  'recoveryRechoose.addEventListener',
  'recoverySettings.addEventListener',
  'function renderRecoveryBanner()',
  '存储不可用：模型路由未知',
]) {
  assert.ok(src.includes(needle), `main.js 缺少 ${needle}`);
}

const sessionMatch = src.match(/function sessionListState\([\s\S]*?\n  \}/);
assert.ok(sessionMatch, 'main.js 应包含 sessionListState 纯函数');
const sessionListState = new Function(`${sessionMatch[0]}; return sessionListState;`)();
const textMatch = src.match(/function sessionEmptyText\([\s\S]*?\n  \}/);
assert.ok(textMatch, 'main.js 应包含 sessionEmptyText 纯函数');
const sessionEmptyText = new Function(`${textMatch[0]}; return sessionEmptyText;`)();

assert.strictEqual(sessionListState({ sessions: [] }).known, true);
assert.strictEqual(sessionEmptyText(sessionListState({ sessions: [] })), '暂无会话');
const unknown = sessionListState({ sessions: [], sessions_known: false, storage_error: 'db' });
assert.strictEqual(unknown.known, false);
assert.ok(sessionEmptyText(unknown).includes('会话列表未知'));
const failed = sessionListState(null, new Error('network'));
assert.strictEqual(failed.known, false);
assert.ok(sessionEmptyText(failed).includes('存储不可用'));
const recentToolsDown = sessionListState({
  sessions: [],
  sessions_known: true,
  recent_tools_known: false,
  degraded: true,
  storage_error: 'recent tool runs unavailable',
});
assert.strictEqual(recentToolsDown.known, true, '仅 recent_tools 故障不能把已知空会话改成未知');
assert.strictEqual(recentToolsDown.degraded, true);
assert.strictEqual(sessionEmptyText(recentToolsDown), '暂无会话');
const missingSessions = sessionListState({ sessions: [], sessions_known: true, root_missing: true });
assert.strictEqual(missingSessions.rootMissing, true);
assert.ok(sessionEmptyText(missingSessions).includes('工作区目录不存在'));

// WP6 只读判定与按操作权限
const roMatch = src.match(/function computeReadOnly\([\s\S]*?\n  \}/);
assert.ok(roMatch, 'main.js 应包含 computeReadOnly 纯函数');
const computeReadOnly = new Function(`${roMatch[0]}; return computeReadOnly;`)();
const canRunMatch = src.match(/function canRun\([\s\S]*?\n  \}/);
assert.ok(canRunMatch, 'main.js 应包含 canRun 纯函数');
const canRun = new Function(`${canRunMatch[0]}; return canRun;`)();

const roNone = computeReadOnly({ db_available: true }, { configured: false }, false);
assert.strictEqual(roNone.readOnly, true);
assert.strictEqual(roNone.reason, 'no_model');
assert.ok(roNone.title.includes('未配置模型'));
assert.strictEqual(canRun('chat', roNone), false);
assert.strictEqual(canRun('fs_write', roNone), false);
assert.strictEqual(canRun('model_config', roNone), true, '模型配置入口在只读态也必须可用');
assert.strictEqual(canRun('workspace_switch', roNone), true, '切换工作区入口在只读态也必须可用');

const roDown = computeReadOnly({ db_available: true }, { configured: true, usable: false }, false);
assert.strictEqual(roDown.reason, 'model_down');
const roDemo = computeReadOnly({ db_available: true }, { configured: true, usable: true }, true);
assert.strictEqual(roDemo.reason, 'readonly_demo');
assert.strictEqual(canRun('chain_run', roDemo), false);
const roStorage = computeReadOnly({ db_available: false, storage_error: 'db down' }, { configured: true, usable: true }, false);
assert.strictEqual(roStorage.reason, 'storage_error');
const roOk = computeReadOnly({ db_available: true }, { configured: true, usable: true }, false);
assert.strictEqual(roOk.readOnly, false);
assert.strictEqual(canRun('chat', roOk), true);

for (const id of ['readonlyBanner', 'readonlyConfig', 'readonlyJudge', 'modelPickerBtn', 'btnReopenOnboarding', 'btnJudgePath']) {
  assert.ok(html.includes(`id="${id}"`), `index.html 缺少 ${id}`);
}
assert.ok(html.includes('styles/model-center.css') && html.includes('styles/onboarding.css'), 'index.html 应外链模型中心与引导样式');

console.log('recovery_state.test.js: ok');
