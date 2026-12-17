/* DOM 小工具与图标（仅浏览器运行时使用；导入本身不访问 DOM）。 */

export const $ = (id) => (typeof document !== 'undefined' ? document.getElementById(id) : null);

export const $$ = (sel, root) => Array.from((root || (typeof document !== 'undefined' ? document : { querySelectorAll: () => [] })).querySelectorAll(sel));

export const ICON = (name, cls) => `<svg class="${cls || 'ico ico--sm'}" aria-hidden="true"><use href="#${name}"></use></svg>`;

export function on(target, type, handler, options) {
  if (!target || typeof target.addEventListener !== 'function') return () => {};
  target.addEventListener(type, handler, options);
  return () => target.removeEventListener(type, handler, options);
}

export function delegate(root, selector, type, handler) {
  if (!root) return () => {};
  const fn = (ev) => {
    const hit = ev.target && typeof ev.target.closest === 'function' ? ev.target.closest(selector) : null;
    if (hit && root.contains(hit)) handler(ev, hit);
  };
  root.addEventListener(type, fn);
  return () => root.removeEventListener(type, fn);
}
