/* 轻量发布订阅 store：收拢跨视图状态。
   迁移期 `S` 仍被旧视图直接读写，因此 update/set 原地修改同一对象引用，避免 S 失效；
   新代码应通过 store.set/subscribe/select 访问。本机 UI 偏好才写 localStorage。 */

export const VIEW_KEY = 'yuheng.view';
export const SESSION_KEY = 'yuheng.session';

export const PREF_KEYS = new Set(['view', 'session', 'sidebarCollapsed', 'onboarding']);

export function initialState() {
  return {
    view: 'bench',
    health: null,
    tools: [],
    project: null,
    projects: [],
    projectList: null,
    sessions: [],
    sessionState: { known: true, degraded: false, error: '', rootMissing: false },
    gates: null,
    chain: null,
    tasks: [],
    audit: [],
    bench: null,
    scene: null,
    physics: null,
    aero: null,
    rig: null,
    sim: null,
    model: null,
    config: null,
    rag: null,
    local: null,
    usage: null,
    asset: null,
    chat: { session: 'main', busy: false, pending: null },
    notify: { entries: [], unread: 0, settings: null },
    mode: null,
    approvals: null,
    healthReport: null,
    caseId: '__unit__',
    booted: false,
    ui: { readOnly: false, readOnlyReason: null, banner: null },
    errors: {},
  };
}

export function createStore(initial) {
  const state = initial || initialState();
  const listeners = new Set();
  function notify(key) {
    for (const fn of Array.from(listeners)) {
      try { fn(state, key); } catch (e) { /* 单个订阅失败不影响其他视图 */ }
    }
  }
  return {
    getState: () => state,
    select: (selector) => selector(state),
    /* 白名单键才持久化本机 UI 偏好；服务端数据/Key/令牌绝不写 localStorage。 */
    set(key, value) {
      state[key] = value;
      if (PREF_KEYS.has(key) && typeof localStorage !== 'undefined') {
        try {
          if (value == null) localStorage.removeItem('yuheng.' + key);
          else localStorage.setItem('yuheng.' + key, typeof value === 'string' ? value : JSON.stringify(value));
        } catch (e) { /* 隐私模式等场景忽略持久化失败 */ }
      }
      notify(key);
    },
    update(patch) {
      Object.assign(state, patch || {});
      notify('*');
    },
    subscribe(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
  };
}
