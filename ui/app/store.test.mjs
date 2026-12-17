// store 与 format 单元测试：node ui/app/store.test.mjs
import assert from 'node:assert';
import { createStore, initialState, PREF_KEYS } from './core/store.js';
import { esc, num, bytes, truncate } from './core/format.js';

// 1) 状态树与订阅
const store = createStore(initialState());
assert.strictEqual(store.getState().view, 'bench');
let seen = [];
const off = store.subscribe((state, key) => seen.push([key, state.view]));
store.set('view', 'chat');
store.update({ health: { ok: true } });
assert.deepStrictEqual(seen.map((x) => x[0]), ['view', '*']);
assert.strictEqual(store.select((s) => s.view), 'chat');
assert.strictEqual(store.getState().health.ok, true);
off();
store.set('view', 'team');
assert.strictEqual(seen.length, 2, '取消订阅后不应再收到通知');

// 2) 只有本机 UI 偏好键才允许写 localStorage；服务端数据/密钥键不在白名单
assert.ok(PREF_KEYS.has('view'));
assert.ok(PREF_KEYS.has('session'));
for (const forbidden of ['config', 'health', 'project', 'chat', 'usage']) {
  assert.ok(!PREF_KEYS.has(forbidden), `${forbidden} 不应进入本机偏好白名单`);
}

// 3) 浏览器环境下偏好持久化、非偏好不落盘
const mem = new Map();
globalThis.localStorage = {
  getItem: (k) => (mem.has(k) ? mem.get(k) : null),
  setItem: (k, v) => mem.set(k, String(v)),
  removeItem: (k) => mem.delete(k),
};
const store2 = createStore(initialState());
store2.set('view', 'flow');
assert.strictEqual(mem.get('yuheng.view'), 'flow');
store2.set('config', { api_key: 'sk-should-not-persist' });
assert.strictEqual(mem.has('yuheng.config'), false, '服务端配置/密钥不得写入 localStorage');
delete globalThis.localStorage;

// 4) 格式化纯函数
assert.strictEqual(esc('<script>"x"&\'</script>'), '&lt;script&gt;&quot;x&quot;&amp;&#39;&lt;/script&gt;');
assert.strictEqual(esc(null), '');
assert.strictEqual(num(null), '—');
assert.strictEqual(num(1024), '1,024');
assert.strictEqual(bytes(2048), '2.0 KB');
assert.strictEqual(truncate('abcdef', 3), 'abc…');
assert.strictEqual(truncate('abc', 5), 'abc');

console.log('store.test.mjs: ok');
