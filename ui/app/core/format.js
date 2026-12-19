/* 纯格式化函数（无 DOM 依赖，可在 Node 中直接测试）。 */

export function esc(s) {
  return String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
  }[c]));
}

export function num(n, dec) {
  if (n == null || n === '' || Number.isNaN(Number(n))) return '—';
  const v = Number(n);
  return dec == null ? v.toLocaleString('zh-CN') : v.toFixed(dec);
}

export function bytes(n) {
  n = Number(n) || 0;
  if (n < 1024) return n + ' B';
  if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
  if (n < 1073741824) return (n / 1048576).toFixed(1) + ' MB';
  return (n / 1073741824).toFixed(2) + ' GB';
}

export function clock(ts) {
  if (!ts) return '—';
  const d = new Date(ts * 1000);
  const p = (v) => String(v).padStart(2, '0');
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

export function ago(ts) {
  if (!ts) return '—';
  const s = Math.max(0, Date.now() / 1000 - Number(ts));
  if (s < 60) return Math.floor(s) + ' 秒前';
  if (s < 3600) return Math.floor(s / 60) + ' 分钟前';
  if (s < 86400) return Math.floor(s / 3600) + ' 小时前';
  return Math.floor(s / 86400) + ' 天前';
}

export function nowClock() {
  const d = new Date();
  const p = (v) => String(v).padStart(2, '0');
  return `${p(d.getHours())}:${p(d.getMinutes())}`;
}

export function truncate(text, max) {
  const s = String(text == null ? '' : text);
  const n = Number(max) || 0;
  if (n <= 0 || s.length <= n) return s;
  return s.slice(0, n) + '…';
}

/* ---------- 上下文用量 / 每轮 token 展示（纯函数，可在 Node 中测试） ---------- */

/** 紧凑 token 数：9,444 -> 9.4k；500,000 -> 500k。 */
export function shortTokens(n) {
  const v = Number(n);
  if (!Number.isFinite(v) || v < 0) return '—';
  if (v < 1000) return String(Math.round(v));
  if (v < 100000) return (v / 1000).toFixed(1).replace(/\.0$/, '') + 'k';
  return Math.round(v / 1000) + 'k';
}

/** 每轮对话下方的 token 用量说明；缺数据返回空串，不显示假 0。 */
export function usageSummary(u) {
  if (!u || !(Number(u.total) > 0)) return '';
  const src = u.source === 'api'
    ? 'API 计费口径'
    : (u.source === 'mixed' ? '混合口径（API + 估算）' : '按字符估算');
  const calls = Number(u.calls) > 1 ? ` · ${u.calls} 次调用` : '';
  const detail = `（输入 ${num(u.prompt)} · 输出 ${num(u.completion)}）`;
  return `本轮 ${num(u.total)} tokens${detail}${calls} · ${src}`;
}

/** 上下文用量摘要：已用 / 模型窗口 · 百分比（分母是模型窗口，不是历史预算）。 */
export function contextMeter(info) {
  const plan = info && info.plan;
  if (!plan) return null;
  const ctx = (info && info.context) || {};
  const used = Math.max(0, Number(ctx.used_tokens) || 0);
  const window = Number(plan.context_window) || 0;
  if (!window) return null;
  const rawPct = (used / window) * 100;
  const pct = Math.max(0, Math.round(rawPct));
  const tone = rawPct >= 95 ? 'danger' : (rawPct >= 80 ? 'warn' : 'ok');
  return {
    used,
    window,
    pct,
    tone,
    usedText: shortTokens(used),
    windowText: shortTokens(window),
    pctText: `${pct}%`,
    text: `${shortTokens(used)} / ${shortTokens(window)} · ${pct}%`,
    width: Math.max(0, Math.min(100, rawPct)),
  };
}

/** 手动历史上限夹取：0=自动；正数夹在 [min(512, max), max]。 */
export function clampCtxLimit(value, max) {
  const m = Math.floor(Number(max) || 0);
  const v = Math.round(Number(value) || 0);
  if (!(m > 0) || v <= 0) return 0;
  const min = Math.min(512, m);
  return Math.min(m, Math.max(min, v));
}

/** 滑杆步长随窗口规模调整：大窗口步长大，小窗口步长细。 */
export function ctxStepFor(max) {
  const m = Number(max) || 0;
  if (m > 65536) return 2048;
  if (m > 16384) return 512;
  if (m > 4096) return 256;
  return 64;
}
