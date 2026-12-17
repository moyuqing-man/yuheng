import { esc } from '../core/format.js';

/** 错误状态：所有服务端/用户文本统一转义，不把 error.message 当 HTML。 */
export function errorState({ title, detail, code } = {}) {
  return `<div class="empty empty--error" role="alert"><b>${esc(title || '加载失败')}</b>${detail ? `<p>${esc(detail)}</p>` : ''}${code ? `<span class="pill">${esc(code)}</span>` : ''}</div>`;
}
