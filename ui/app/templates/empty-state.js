import { esc } from '../core/format.js';

/** 空状态：默认转义所有字段；action 仅允许 {label, action} 形式的数据属性。 */
export function emptyState({ title, detail, action } = {}) {
  const btn = action && action.label
    ? `<button class="btn" type="button" data-action="${esc(action.action || '')}">${esc(action.label)}</button>`
    : '';
  return `<div class="empty"><b>${esc(title || '暂无数据')}</b>${detail ? `<p>${esc(detail)}</p>` : ''}${btn ? `<div class="empty__chips">${btn}</div>` : ''}</div>`;
}
