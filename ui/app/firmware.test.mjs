/* 固件实验台纯逻辑测试：node ui/app/firmware.test.js（仅 Node 内置模块）。 */
'use strict';

import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
const __dirname = path.dirname(fileURLToPath(import.meta.url));
import vm from 'node:vm';

const sourcePath = path.join(__dirname, 'firmware.js');
const source = fs.readFileSync(sourcePath, 'utf8');
const context = { console, setTimeout, clearTimeout };
vm.createContext(context);
vm.runInNewContext(source, context, { filename: 'firmware.js' });
const ui = context.YuhengFirmwareUI;
assert.ok(ui, 'firmware.js 必须暴露 globalThis.YuhengFirmwareUI');

let passed = 0;
function test(name, fn) {
  fn();
  passed += 1;
  console.log('ok - ' + name);
}

test('visual 即使伪造 pass/g7_eligible 也永远没有 G7 资格', () => {
  const report = {
    mode: 'visual', verdict: 'pass', executed: true,
    evidence_level: 'visual_only', g7_eligible: true, error: null,
  };
  assert.strictEqual(ui.g7Eligible(report), false);
  assert.strictEqual(ui.evidenceLabel(report).g7, false);
  assert.strictEqual(ui.evidenceLabel(report).tone, 'visual');
  assert.ok(ui.evidenceLabel(report).text.includes('演练'));
});

test('simulate 只有真实执行、通过、指令仿真证据且无错误才有 G7 资格', () => {
  const base = {
    mode: 'simulate', verdict: 'pass', executed: true,
    evidence_level: 'instruction_simulation', g7_eligible: true, error: null,
  };
  assert.strictEqual(ui.g7Eligible(base), true);
  for (const patch of [
    { verdict: 'blocked' }, { executed: false },
    { evidence_level: 'visual_only' }, { error: { code: 'X' } },
    { mode: 'flash' }, { g7_eligible: false },
  ]) {
    assert.strictEqual(ui.g7Eligible({ ...base, ...patch }), false);
  }
});

test('flash 缺少 port/probe/物理确认/人工核对/审批任一条件都不能开始', () => {
  const ready = {
    target: 'atl-fc405', port: 'COM7', probe: 'stlink', physicalConfirm: true,
    checked: true, approved: true, eraseAll: false,
  };
  assert.strictEqual(ui.canStartFlash(ready), true);
  for (const patch of [
    { port: '' }, { probe: '' }, { physicalConfirm: false },
    { checked: false }, { approved: false },
  ]) {
    const input = { ...ready, ...patch };
    assert.strictEqual(ui.canStartFlash(input), false, JSON.stringify(patch));
    assert.ok(ui.flashBlockReason(input));
  }
  assert.strictEqual(ui.canStartFlash({ ...ready, eraseAll: true, eraseSupported: false }), false);
  assert.ok(ui.flashBlockReason({ ...ready, eraseAll: true, eraseSupported: false }).includes('不支持'));
});

test('相同日志 offset 与重叠轮询不重复追加；推进 offset 后只追加新文本', () => {
  const first = { task_id: 'fw-1', offset: 0, next_offset: 6, text: 'boot\n' };
  let log = ui.appendLog(undefined, first);
  assert.strictEqual(log.text, 'boot\n');
  assert.strictEqual(log.offset, 6);
  log = ui.appendLog(log, first);
  assert.strictEqual(log.text, 'boot\n');
  assert.strictEqual(log.offset, 6);
  const state = ui.reduceTask(undefined, { type: 'log', chunk: first });
  const again = ui.reduceTask(state, { type: 'log', chunk: first });
  assert.strictEqual(again.log.text, 'boot\n');
  assert.strictEqual(again.log.offset, 6);
  const next = ui.reduceTask(again, {
    type: 'log', chunk: { task_id: 'fw-1', offset: 6, next_offset: 12, text: 'self\n' },
  });
  assert.strictEqual(next.log.text, 'boot\nself\n');
  assert.strictEqual(next.log.offset, 12);
});

test('cancelled/timed_out 不会被后续旧轮询的 succeeded 改回', () => {
  for (const terminal of ['cancelled', 'timed_out']) {
    const current = {
      id: 'fw-old', state: terminal, verdict: terminal,
      report_path: 'tasks/fw-old/report.json', progress: null,
    };
    const reduced = ui.reduceTask({ task: current }, {
      type: 'status',
      task: { id: 'fw-old', state: 'succeeded', verdict: 'pass', progress: 100 },
    });
    assert.strictEqual(reduced.task.state, terminal);
    assert.strictEqual(reduced.task.verdict, terminal);
    assert.strictEqual(reduced.task.progress, null);
  }
  const done = ui.reduceTask(undefined, {
    type: 'status', task: { id: 'fw-1', state: 'succeeded', verdict: 'pass' },
  });
  assert.strictEqual(ui.isTerminal(done.task.state), true);
});

test('日志清除 ANSI/控制字符，HTML 转义后 <script> 不可能成为元素', () => {
  const dirty = '<script>alert("x")</script>\x1b[31mERR\x1b[0m\x00';
  const clean = ui.sanitizeLog(dirty);
  assert.ok(!clean.includes('\x1b'));
  assert.ok(!clean.includes('\x00'));
  assert.ok(clean.includes('<script>'));
  const escaped = ui.escapeHtml(clean);
  assert.ok(!escaped.includes('<script>'));
  assert.ok(escaped.includes('&lt;script&gt;'));
  assert.ok(escaped.includes('&quot;x&quot;'));
});

test('长 hash 与错误文本有确定短格式，完整值可用于 title/复制且不爆布局', () => {
  const hash = 'a'.repeat(64);
  const short = ui.formatHash(hash);
  assert.ok(short.length <= 24, short);
  assert.ok(short.startsWith('aaaaaaaaaaaa'));
  assert.strictEqual(ui.formatHash(null), '—');
  const longError = '<script>' + 'E'.repeat(5000);
  const error = ui.formatError({ code: 'FW_X', message: longError });
  assert.ok(error.includes('FW_X'));
  assert.ok(error.length <= 1800, String(error.length));
  assert.ok(ui.escapeHtml(error).includes('&lt;script&gt;'));
  assert.ok(ui.textClass('long-error').includes('fw-text-wrap'));
  assert.ok(ui.textClass(hash).includes('fw-text-wrap'));
});

test('证据标签区分 simulate/visual/real_flash/hardware_boot 与未执行', () => {
  assert.strictEqual(ui.evidenceLabel({ mode: 'simulate', verdict: 'blocked', executed: false }).code, 'simulate_blocked');
  assert.strictEqual(ui.evidenceLabel({ mode: 'simulate', verdict: 'fail', executed: true }).code, 'simulate_fail');
  assert.strictEqual(ui.evidenceLabel({ mode: 'flash', verdict: 'pass', executed: true, real_flash: { write_pass: true, verify_pass: true }, hardware_boot: { pass: false } }).flash, true);
  assert.strictEqual(ui.evidenceLabel({ mode: 'flash', verdict: 'pass', executed: true, real_flash: { write_pass: true, verify_pass: true }, hardware_boot: { pass: true } }).boot, true);
  assert.strictEqual(ui.evidenceLabel({ mode: 'flash', verdict: 'blocked', executed: false }).flash, false);
  assert.ok(ui.evidenceLabel({ mode: 'flash', verdict: 'pass', executed: true, real_flash: { write_pass: true, verify_pass: true } }).text.includes('不证明启动'));
});

test('未知 progress 不伪造百分比；断连两次才提示且不断言任务失败', () => {
  const unknownProgress = ui.progressLabel({ state: 'running', stage: 'execute', progress: null });
  assert.strictEqual(unknownProgress.percent, null);
  assert.strictEqual(unknownProgress.text, '执行中 · 进行中');
  assert.strictEqual(ui.progressLabel({ state: 'running', stage: 'execute', progress: 42 }).percent, 42);
  let conn = ui.reduceConnection(undefined, { ok: false });
  assert.strictEqual(conn.offlineStreak, 1);
  assert.strictEqual(conn.showWarning, false);
  conn = ui.reduceConnection(conn, { ok: false });
  assert.strictEqual(conn.showWarning, true);
  assert.ok(conn.message.includes('任务可能仍在运行'));
  conn = ui.reduceConnection(conn, { ok: true });
  assert.strictEqual(conn.showWarning, false);
  assert.strictEqual(conn.offlineStreak, 0);
});

console.log(`firmware.test.js: ok (${passed} tests)`);
