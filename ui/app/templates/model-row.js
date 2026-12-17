import { esc } from '../core/format.js';

/** 模型行模板：名称/服务商/状态全部转义；仅输出 data-action 与 id，不拼接行内事件。 */
export function modelRow(model = {}) {
  const id = esc(model.id == null ? '' : model.id);
  const name = esc(model.name || model.model || '未命名模型');
  const meta = esc(model.meta || model.provider || model.base_url || '');
  const status = esc(model.status || '');
  const tone = ['ok', 'warn', 'bad', 'idle'].includes(model.tone) ? model.tone : 'idle';
  const tags = Array.isArray(model.tags)
    ? model.tags.map((t) => `<span class="pill">${esc(t)}</span>`).join('')
    : '';
  const error = model.error
    ? `<div class="model-row__err" role="alert">${esc(model.error)}</div>`
    : '';
  return `<div class="model-row" data-model-id="${id}" data-kind="${esc(model.kind || '')}">
  <div class="model-row__main">
    <b class="model-row__name">${name}</b>
    ${meta ? `<span class="model-row__meta">${meta}</span>` : ''}
    ${tags}
  </div>
  <span class="model-row__status is-${tone}" data-status="${status}">${status}</span>
  <button class="ghost-btn ghost-btn--sm" type="button" data-action="more" data-model-id="${id}" aria-label="更多操作">更多</button>
  ${error}
</div>`;
}
