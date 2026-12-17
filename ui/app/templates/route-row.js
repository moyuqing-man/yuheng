import { esc } from '../core/format.js';

/** 路由行模板：默认转义所有字段，事件通过 data-action/data-id 委托。 */
export function routeRow(route = {}) {
  const id = esc(route.id == null ? '' : route.id);
  const label = esc(route.label || '未命名路由');
  const model = esc(route.model || '');
  const base = esc(route.base_url || '');
  const status = esc(route.last_status || 'idle');
  const tone = route.last_status === 'ok' ? 'ok' : (route.last_status === 'fail' ? 'bad' : 'idle');
  const tags = [];
  if (route.legacy) tags.push('<span class="pill">旧配置</span>');
  if (route.local || route.is_local) tags.push('<span class="pill">本地</span>');
  if (route.selected) tags.push('<span class="pill pill--live">当前</span>');
  return `<div class="route-row" data-route-id="${id}" data-status="${status}">
  <div class="route-row__main">
    <b>${label}</b>${model ? `<span class="route-row__model">${model}</span>` : ''}
    ${base ? `<span class="route-row__base">${base}</span>` : ''}
    ${tags.join('')}
  </div>
  <span class="route-row__dot is-${tone}"></span>
  <button class="ghost-btn ghost-btn--sm" type="button" data-action="route-more" data-route-id="${id}" aria-label="路由操作">更多</button>
</div>`;
}
