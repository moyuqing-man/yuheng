// WP6 新手引导/评委路径纯函数测试：node ui/app/onboarding.test.mjs
import assert from 'node:assert';
import { ONBOARDING_KEY, ONBOARDING_STEPS, judgeSteps, shouldShowOnboarding } from './onboarding.js';

function memStorage(init = {}) {
  const m = new Map(Object.entries(init));
  return {
    getItem: (k) => (m.has(k) ? m.get(k) : null),
    setItem: (k, v) => m.set(k, String(v)),
    removeItem: (k) => m.delete(k),
  };
}

// 1) 四步引导：欢迎/边界、连接模型、认识工作区、第一个任务
assert.strictEqual(ONBOARDING_STEPS.length, 4);
assert.ok(ONBOARDING_STEPS[0].body.includes('属于你自己'));
assert.ok(ONBOARDING_STEPS[0].body.includes('数据默认留在本机'));
assert.ok(ONBOARDING_STEPS[0].body.includes('写文件/执行命令需要你批准'));
assert.ok(ONBOARDING_STEPS[1].body.includes('模型中心'));
assert.ok(ONBOARDING_STEPS[2].body.includes('工作区'));
assert.ok(ONBOARDING_STEPS[3].body.includes('门禁'));
assert.ok(!ONBOARDING_STEPS.map((s) => s.body).join(' ').includes('Atlas-4'), '引导不得再引导到已删除的无人机样件');

// 2) 首启展示一次；跳过/完成后不再打扰；?tour=judge 不自动弹首启
assert.strictEqual(shouldShowOnboarding(memStorage(), ''), true);
assert.strictEqual(shouldShowOnboarding(memStorage({ [ONBOARDING_KEY]: 'skipped' }), ''), false);
assert.strictEqual(shouldShowOnboarding(memStorage({ [ONBOARDING_KEY]: 'done' }), ''), false);
assert.strictEqual(shouldShowOnboarding(memStorage(), '?tour=judge'), false);

// 3) 评委 3 分钟路径：4 步，含“去这里”动作 id，且不自动执行写操作
const js = judgeSteps();
assert.strictEqual(js.length, 4);
assert.deepStrictEqual(js.map((s) => s.id), ['bench', 'flow', 'health', 'run']);
assert.ok(js[3].label.includes('取消确认框'));

console.log('onboarding.test.mjs: ok');
