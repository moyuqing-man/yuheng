/* 玉衡 YUHENG · 控制台入口（原生 ES Modules，零构建）
   core 模块承载纯函数、API 客户端与状态 store；视图逻辑仍逐步从本文件迁移。 */
import { $, $$, ICON } from './core/dom.js';
import { esc, num, bytes, clock, ago, nowClock, usageSummary, contextMeter, clampCtxLimit, ctxStepFor } from './core/format.js';
import { api, ApiError, errCode, errMsg } from './core/api.js';
import { createStore, VIEW_KEY, SESSION_KEY } from './core/store.js';
import { mountModelCenter } from './views/model-center.js';
import { initOnboarding } from './onboarding.js';

/* =========================================================================
   玉衡 YUHENG · 控制台能力层
   ---------------------------------------------------------------------
   设计原则：
   1. 界面不内置任何业务数据；所有数值来自本机 daemon（默认 127.0.0.1:7420）。
   2. 只读走 GET /exec?tool=…（或固定路由），写/执行走 POST + confirm=1，
      且必须先经前端确认弹窗，用户点「批准」后才发出请求。
   3. 没有数据就显示空态，不编数字。
   ========================================================================= */
(function () {
  'use strict';

  /* ------------------------------ 全局状态 ------------------------------ */
  const S = {
    view: 'bench',
    health: null,
    tools: [],
    project: null,
    projects: [],
    projectList: null,
    sessions: [],
    archivedSessions: [],
    sessionState: { known: true, degraded: false, error: '', rootMissing: false },
    gates: null,        // gates.open 结果
    chain: null,        // chain.state
    tasks: [],          // task.history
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
    asset: null,        // 当前验证的资产包（asset.get 结果）
    chat: { session: localStorage.getItem(SESSION_KEY) || 'main', busy: false, pending: null, ctxInfo: null, ctxError: '', ctxLimit: 0 },
    notify: { entries: [], unread: 0, settings: null },
    mode: null,         // PC-27：当前模式（assistant.mode）
    approvals: null,
    healthReport: null,
    caseId: '__unit__',
    booted: false,
  };
  // 统一 store：视图后续通过 store.subscribe/select 消费；S 暂时保留为兼容引用。
  S.ui = S.ui || { readOnly: false, readOnlyReason: '', demoReadonly: false };
  const store = createStore(S);
  let modelCenter = null;
  let onboarding = null;

  /* ------------------------------ 提示与状态 ------------------------------ */
  let toastTimer = 0;
  function toast(msg, kind) {
    const box = $('toast');
    if (!box) return;
    box.textContent = msg;
    box.className = 'tz-toast is-on' + (kind ? ' is-' + kind : '');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { box.className = 'tz-toast'; }, 4600);
  }

  function setConn(ok, text, meta) {
    const dot = $('liveDot');
    const t = $('liveText');
    const m = $('liveMeta');
    if (dot) dot.className = 'status__dot' + (ok ? ' is-ok' : ' is-bad');
    if (t) t.textContent = text;
    if (m) m.textContent = meta || '';
    // M6：计数/版本等细节不再铺在顶栏，hover 状态点即可看到
    const box = dot && dot.closest ? dot.closest('.status') : null;
    if (box) box.title = meta ? `${text} · ${meta}` : text;
  }

  function showError(e, where) {
    const msg = (e && e.message) || String(e);
    toast((where ? where + '：' : '') + msg, 'bad');
    if (window.console) console.warn('[yuheng]', where || '', e);
  }

  // WP0.F：只决定恢复横幅，不把数据库故障伪装成空项目/空模型。
  function recoveryState({ health, project, projectList, config } = {}) {
    const storageError = (health && health.storage_error)
      || (project && project.storage_error)
      || (projectList && projectList.storage_error)
      || (config && config.storage_error)
      || '';
    const dbUnavailable = !!(health && health.db_available === false);
    if (storageError || dbUnavailable) {
      return {
        kind: 'storage',
        visible: true,
        title: '存储不可用；不能据此判断“暂无项目 / 暂无模型”',
        detail: storageError || '数据库无法打开或写入。请检查数据库路径、目录权限和是否被其他进程占用；模型配置恢复入口仍可打开。',
      };
    }
    const rootMissing = !!(project && project.root_missing)
      || !!(health && health.root_missing)
      || !!(config && config.root_missing);
    if (rootMissing) {
      const root = (project && project.root)
        || (health && health.active_project && health.active_project.root) || '';
      return {
        kind: 'root_missing',
        visible: true,
        title: '当前工作区目录不存在，已停止把它当作正常工作区',
        detail: root ? `原目录：${root}。请切换到已有工作区，或重新选择目录。` : '请切换到已有工作区，或重新选择目录。',
      };
    }
    return { kind: '', visible: false, title: '', detail: '' };
  }

  function renderRecoveryBanner() {
    const el = $('recoveryBanner');
    if (!el) return;
    const state = recoveryState({
      health: S.health,
      project: S.project,
      projectList: S.projectList,
      config: S.config,
    });
    el.hidden = !state.visible;
    el.classList.toggle('is-storage', state.kind === 'storage');
    const title = $('recoveryTitle');
    const detail = $('recoveryDetail');
    if (title) title.textContent = state.title;
    if (detail) detail.textContent = state.detail;
    const rechoose = $('recoveryRechoose');
    if (rechoose) rechoose.hidden = state.kind !== 'root_missing';
  }

  // WP6：统一只读判定（不只看 configured；同时考虑 usable / 存储 / 工作区 / 评委演示）。
  function computeReadOnly(health, config, demoReadonly) {
    if (demoReadonly) {
      return { readOnly: true, reason: 'readonly_demo', title: '评委只读演示模式', detail: '允许浏览验证台、门禁与报告；写/执行与配置修改已禁用。' };
    }
    const storageError = (health && health.storage_error) || (config && config.storage_error) || '';
    if (storageError || (health && health.db_available === false)) {
      return { readOnly: true, reason: 'storage_error', title: '存储不可用', detail: storageError || '数据库或工作区不可写；可查看只读报告或切换目录。' };
    }
    if (health && (health.root_missing || (health.active_project && health.active_project.root_missing))) {
      return { readOnly: true, reason: 'root_missing', title: '当前工作区不存在', detail: '请切换工作区或重新选择目录。' };
    }
    if (config && config.configured === false) {
      return { readOnly: true, reason: 'no_model', title: '只读浏览：未配置模型。', detail: '验证台、门禁和报告仍可查看；对话、总结和写操作不可用。' };
    }
    if (config && config.configured === true && config.usable === false) {
      return { readOnly: true, reason: 'model_down', title: '模型未连接：', detail: '已配置的模型当前不可用；保留浏览，对话与执行暂不可用。' };
    }
    return { readOnly: false, reason: '', title: '', detail: '' };
  }

  // 按操作声明所需条件，避免用一个布尔值误禁模型配置/工作区切换/只读导出等恢复入口。
  function canRun(action, state) {
    const st = state || S.ui || {};
    const always = ['model_config', 'workspace_switch', 'open_log', 'export_readonly', 'approval_history'];
    if (always.includes(action)) return true;
    return !st.readOnly;
  }

  function applyActionState() {
    const st = S.ui || {};
    for (const id of ['runFlow', 'sendBtn']) {
      const el = $(id);
      if (!el) continue;
      if (st.readOnly && !(id === 'sendBtn' && S.chat && S.chat.busy)) {
        el.disabled = true;
        el.setAttribute('aria-disabled', 'true');
        el.title = st.readOnlyReason ? `只读模式：${st.readOnlyTitle || st.readOnlyReason}` : '只读模式';
      } else if (!(S.chat && S.chat.busy && id === 'sendBtn')) {
        el.removeAttribute('aria-disabled');
        if (id !== 'sendBtn' || !S.chat.busy) el.disabled = false;
      }
    }
  }

  function renderReadonlyBanner() {
    const demo = !!(S.ui && S.ui.demoReadonly);
    const st = computeReadOnly(S.health, S.config, demo);
    S.ui.readOnly = st.readOnly;
    S.ui.readOnlyReason = st.reason;
    S.ui.readOnlyTitle = st.title;
    const el = $('readonlyBanner');
    if (el) {
      el.hidden = !st.readOnly || st.reason === 'storage_error' || st.reason === 'root_missing';
      el.classList.toggle('is-demo', st.reason === 'readonly_demo');
      const t = $('readonlyTitle');
      const d = $('readonlyDetail');
      if (t) t.textContent = st.title;
      if (d) d.textContent = st.detail;
      const cfgBtn = $('readonlyConfig');
      if (cfgBtn) cfgBtn.hidden = st.reason === 'readonly_demo' || st.reason === 'storage_error';
      const judgeBtn = $('readonlyJudge');
      if (judgeBtn) judgeBtn.hidden = st.reason !== 'no_model' && st.reason !== 'model_down';
    }
    applyActionState();
  }

  const empty = (title, desc) => `<div class="empty"><b>${esc(title)}</b><p>${esc(desc)}</p></div>`;

  /* ------------------------------ 观点卡详细文档（opinion.card@1 doc_path） ------------------------------ */
  async function openDoc(path, title) {
    const box = $('mDoc');
    if (!box) return;
    $('docTitle').textContent = title || '详细文档';
    $('docPath').textContent = path || '';
    const body = $('docBody');
    body.textContent = '读取中…';
    box.hidden = false;
    try {
      if (!path) throw new Error('这张卡没有详细文档（旧卡）');
      const d = await api.tool('fs.read', { path });
      body.textContent = d.content || '（空文档）';
    } catch (e) {
      body.textContent = '读取详细文档失败：' + ((e && e.message) || e);
    }
  }
  function closeDoc() { const b = $('mDoc'); if (b) b.hidden = true; }

  /* ------------------------------ 确认闸门 ------------------------------ */
  let confirmResolver = null;
  async function confirmGate(opt) {
    // PC-31：命中显式「自动审批规则」时免弹窗（默认关闭；范围外仍弹）
    if (opt && opt.tool) {
      try {
        const iss = await api.issueApproval({ tool: opt.tool, args: opt.args || {} });
        if (iss && iss.auto) { toast(`命中自动审批规则 ${iss.rule_id || ''}，免确认执行`, 'ok'); return true; }
      } catch (e) { /* 拿不到规则结果就照常弹窗 */ }
    }
    const box = $('mConfirm');
    $('cfTitle').textContent = opt.title || '确认执行';
    $('cfDesc').textContent = opt.desc || '';
    const detail = $('cfDetail');
    if (opt.detail) {
      detail.textContent = opt.detail;
      detail.hidden = false;
    } else {
      detail.textContent = '';
      detail.hidden = true;
    }
    $('cfYes').textContent = opt.okText || '批准并执行';
    $('cfYes').className = 'btn ' + (opt.danger === false ? 'btn--primary' : 'btn--danger');
    box.hidden = false;
    return new Promise((resolve) => { confirmResolver = resolve; });
  }
  function closeConfirm(v) {
    const box = $('mConfirm');
    if (box) box.hidden = true;
    if (confirmResolver) { const r = confirmResolver; confirmResolver = null; r(v); }
  }

  /* ------------------------------ 视图切换 ------------------------------ */
  // M6：侧栏只留 4 组（对话 / 验证 / 运行 / 扩展），其余视图作为组内子 Tab。
  const CRUMB = { assistant: '建议', chat: '对话', team: '团队', bench: '验证', firmware: '验证 · 固件', assets: '验证 · 资产', skill: '扩展 · 技能', plugins: '扩展 · 插件', code: '扩展 · 源码', flow: '运行 · 编排', runs: '运行', approvals: '运行 · 审批', health: '诊断' };
  const NAV_GROUP = { chat: 'chat', assistant: 'chat', team: 'chat', health: 'chat', bench: 'bench', firmware: 'bench', assets: 'bench', runs: 'runs', flow: 'runs', approvals: 'runs', skill: 'skill', plugins: 'skill', code: 'skill' };

  // 只向独立固件视图暴露五个受控动作，不暴露完整 api / host / 审批内部实现。
  window.YuhengFirmwareBridge = Object.freeze({
    tool: (...a) => api.tool(...a),
    route: (...a) => api.route(...a),
    post: (...a) => api.post(...a),
    confirm: (o) => confirmGate(o),
    toast,
  });

  function switchView(v, opts) {
    if (!CRUMB[v]) v = 'chat';
    // WP5：团队页始终可进入（零模型/单模型只限制执行操作，不隐藏历史与浏览）
    S.view = v;
    localStorage.setItem(VIEW_KEY, v);
    document.body.dataset.view = v;
    const group = NAV_GROUP[v] || 'chat';
    $$('.nav__item[data-nav]').forEach((b) => b.classList.toggle('is-active', b.dataset.nav === group));
    $$('.nav__sub[data-sub]').forEach((sub) => { sub.hidden = sub.dataset.sub !== group; });
    $$('.nav__subitem[data-nav]').forEach((b) => b.classList.toggle('is-active', b.dataset.nav === v));
    $$('.view[data-view-panel]').forEach((p) => {
      const on = p.dataset.viewPanel === v;
      p.hidden = !on;
      if (on) {
        p.classList.remove('is-entering');
        void p.offsetWidth;
        p.classList.add('is-entering');
      }
    });
    const now = $('crumbNow');
    if (now) now.textContent = CRUMB[v];
    if (!opts || opts.load !== false) {
      if (v === 'assistant') Assistant.activate();
      if (v === 'bench') Bench.activate();
      if (v === 'firmware' && window.YuhengFirmware && typeof window.YuhengFirmware.activate === 'function') {
        window.YuhengFirmware.activate();
      }
      if (v === 'assets') Assets.activate();
      if (v === 'skill') Skill.activate();
      if (v === 'plugins') Plugins.activate();
      if (v === 'code') Code.activate();
      if (v === 'flow') Flow.activate();
      if (v === 'runs') Runs.activate();
      if (v === 'chat') Chat.activate();
      if (v === 'team') Team.activate();
      if (v === 'approvals') Approvals.activate();
      if (v === 'health') Health.activate();
    }
  }

  /* ------------------------------ 左栏与状态 ------------------------------ */
  async function loadHealth() {
    try {
      const h = await api.route('/health');
      S.health = h;
      const plugins = (h.plugins || []).map((p) => p.name).join(' / ');
      // M6：顶栏只留状态点，详情走 hover（title）；计数类信息进诊断
      setConn(true, '在线',
        `${h.tool_count} 工具 · ${(h.plugins || []).length} 插件${plugins ? ' · ' + plugins : ''}`);
      renderRecoveryBanner();
      renderReadonlyBanner();
      const foot = $('footValue');
      if (foot) foot.textContent = '在线';
      const bar = $('footBar');
      if (bar) bar.style.setProperty('--p', '100%');
      const ver = $('footVersion');
      if (ver) ver.textContent = `玉衡 v${h.version || '0.4.0'}`;
      const fl = $('footLabel');
      if (fl) fl.textContent = '状态';
      return true;
    } catch (e) {
      S.health = null;
      setConn(false, '离线', '请先启动玉衡内核（yuheng-daemon）');
      const fl = $('footLabel');
      if (fl) fl.textContent = '状态';
      const fv = $('footValue');
      if (fv) fv.textContent = '离线';
      const bar = $('footBar');
      if (bar) bar.style.setProperty('--p', '0%');
      const chip = $('modelChip');
      if (chip) { const s = chip.querySelector('span'); if (s) s.textContent = '模型未连接'; }
      return false;
    }
  }

  async function loadProject() {
    try {
      S.project = await api.route('/project');
    } catch (e) {
      S.project = null;
    }
    try {
      const list = await api.route('/projects');
      S.projectList = list;
      S.projects = (list && list.projects) || [];
    } catch (e) {
      S.projectList = { degraded: true, storage_error: e.message || '项目列表读取失败' };
      S.projects = S.project ? [S.project] : [];
    }
    renderRecoveryBanner();
    renderReadonlyBanner();
    renderRailProjects();
    const name = $('projName');
    const root = $('projRoot');
    if (S.project) {
      name.textContent = S.project.name || S.project.slug || '未命名';
      root.textContent = S.project.root || '—';
    } else {
      name.textContent = '未连接';
      root.textContent = '—';
    }
    const chip = $('wsChipName');
    if (chip) chip.textContent = S.project ? (S.project.name || S.project.slug || '工作区') : '未连接';
    // M6：顶栏左侧合并成「项目名 / 当前视图」，工作区切换收进下拉
    const crumbRoot = $('crumbRoot');
    if (crumbRoot) crumbRoot.textContent = S.project ? (S.project.name || S.project.slug || '项目') : '项目';
    const chipBtn = $('wsChip');
    if (chipBtn) chipBtn.title = '切换工作区' + (S.project && S.project.root ? '：' + S.project.root : '');
    renderRecentSessions();
    updateChatSide();
  }

  const ARCHIVED_PROJ_OPEN_KEY = 'yuheng.projects.archivedOpen';

  function renderRailProjects() {
    const box = $('projList');
    if (!box) return;
    if (!S.projects.length) {
      const storageDown = (S.projectList && (S.projectList.degraded || S.projectList.storage_error))
        || (S.health && S.health.db_available === false);
      box.innerHTML = `<li class="rail__empty">${storageDown ? '存储不可用：项目列表未知，请检查数据库' : (S.health ? 'daemon 未登记工作区' : 'daemon 未连接')}</li>`;
      renderArchivedProjects();
      return;
    }
    const live = S.projects.filter((p) => !p.archived);
    box.innerHTML = live.length ? live.map((p) => `
      <li class="proj-row">
        <button class="agent${p.active ? ' is-active' : ''}" type="button" data-project="${esc(p.slug)}" title="${esc(p.root || '')}">
          <span class="agent__icon">${ICON('i-layers', 'ico ico--xs')}</span>
          <span class="agent__meta">
            <b>${p.pinned ? '<i class="recent-pin" title="已置顶">顶</i>' : ''}${esc(p.name || p.slug)}</b>
            <em>${p.deliverable_count ? `交付包 ${p.deliverable_pass || 0}/${p.deliverable_count}` : esc(p.slug || '')}</em>
          </span>
        </button>
        <span class="row-acts">
          <button class="row-act${p.pinned ? ' is-on' : ''}" type="button" data-proj-pin="${esc(p.slug)}" data-on="${p.pinned ? '0' : '1'}" title="${p.pinned ? '取消置顶' : '置顶工作区'}">${p.pinned ? '取消顶' : '顶'}</button>
          <button class="row-act" type="button" data-proj-arch="${esc(p.slug)}" title="${p.active ? '当前工作区不能归档：请先切换' : '归档工作区（收起，可恢复）'}">归</button>
          <button class="row-act" type="button" data-proj-del="${esc(p.slug)}" title="${p.active ? '当前工作区不能删除：请先切换' : '从玉衡移除登记（不删除磁盘文件）'}">删</button>
        </span>
      </li>`).join('') : `<li class="rail__empty">没有未归档的工作区</li>`;
    renderArchivedProjects();
  }

  function renderArchivedProjects() {
    const wrap = $('archivedProjWrap');
    const list = $('archivedProjList');
    const cnt = $('archivedProjCount');
    const btn = $('archivedProjToggle');
    if (!wrap || !list) return;
    const arch = (S.projects || []).filter((p) => p.archived);
    wrap.hidden = !arch.length;
    if (!arch.length) { list.innerHTML = ''; list.hidden = true; return; }
    if (cnt) cnt.textContent = String(arch.length);
    const open = localStorage.getItem(ARCHIVED_PROJ_OPEN_KEY) === '1';
    list.hidden = !open;
    if (btn) btn.setAttribute('aria-expanded', open ? 'true' : 'false');
    list.innerHTML = arch.map((p) => `
      <li class="proj-row proj-row--arch">
        <span class="agent agent--dim" title="${esc(p.root || '')}">
          <span class="agent__icon">${ICON('i-layers', 'ico ico--xs')}</span>
          <span class="agent__meta"><b>${esc(p.name || p.slug)}</b><em>${esc(p.slug || '')}</em></span>
        </span>
        <span class="row-acts">
          <button class="row-act" type="button" data-proj-restore="${esc(p.slug)}" title="恢复工作区">恢复</button>
          <button class="row-act" type="button" data-proj-del="${esc(p.slug)}" title="从玉衡移除登记（不删除磁盘文件）">删</button>
        </span>
      </li>`).join('');
  }

  async function manageProject(action, slug) {
    if (!slug) return false;
    const p = (S.projects || []).find((x) => x.slug === slug);
    const label = (p && (p.name || p.slug)) || slug;
    if ((action === 'archive' || action === 'delete') && p && p.active) {
      toast(action === 'archive' ? '当前工作区不能归档：请先切换到别的工作区' : '当前工作区不能删除：请先切换到别的工作区', 'bad');
      return false;
    }
    if (action === 'delete') {
      const ok = await confirmGate({
        title: '删除工作区登记',
        desc: `会把工作区「${label}」从玉衡的工作区列表里移除，并清掉库里的会话索引；磁盘上的目录与文件不会被删除。`,
        detail: p ? (p.root || '') : slug,
        okText: '确认移除',
      });
      if (!ok) return false;
    } else if (action === 'archive') {
      const ok = await confirmGate({
        title: '归档工作区',
        danger: false,
        desc: `工作区「${label}」会从工作区列表收起，可在「已归档工作区」里恢复；对话与产物文件原样保留。`,
        detail: p ? (p.root || '') : slug,
        okText: '归档',
      });
      if (!ok) return false;
    }
    try {
      await api.control('/project/manage', { action, slug });
      const verbs = { pin: '已置顶', unpin: '已取消置顶', archive: '已归档', unarchive: '已恢复', delete: '已从玉衡移除登记（磁盘文件保留）' };
      toast(`工作区「${label}」${verbs[action] || action}`, 'ok');
      await loadProject();
      const ws = $('mWorkspace');
      if (ws && !ws.hidden) renderWorkspaceList();
      if (S.view === 'chat') loadSessions().catch(() => {});
      return true;
    } catch (e) { showError(e, '工作区管理'); return false; }
  }

  function sessionListState(result, error) {
    if (error) {
      return {
        known: false,
        degraded: true,
        error: error.message || '会话列表读取失败',
        rootMissing: false,
      };
    }
    const degraded = !!(result && (result.degraded || result.storage_error));
    return {
      // recent_tools_known=false / 总 degraded 不影响已成功读取的 sessions 列表。
      known: !!(result && result.sessions_known !== false),
      degraded,
      error: (result && result.storage_error) || '',
      rootMissing: !!(result && result.root_missing),
    };
  }

  function sessionEmptyText(state) {
    if (state && !state.known) {
      return '存储不可用，会话列表未知；请检查数据库，不要据此判断暂无会话。';
    }
    if (state && state.rootMissing) {
      return '当前工作区目录不存在；会话列表仅含可读取内容，请先切换或恢复工作区。';
    }
    return '暂无会话';
  }

  const SESS_VISIBLE = 5;
  const SESS_EXPANDED_KEY = 'yuheng.sessions.expanded';
  const ARCHIVED_SESS_OPEN_KEY = 'yuheng.sessions.archivedOpen';

  async function loadSessions() {
    let result = null;
    let error = null;
    try {
      result = await api.route('/sessions?limit=100');
      S.sessions = (result && result.sessions) || [];
      S.archivedSessions = (result && result.archived) || [];
    } catch (e) {
      error = e;
      S.sessions = [];
      S.archivedSessions = [];
    }
    S.sessionState = sessionListState(result, error);
    const badge = $('navChatBadge');
    if (badge) {
      badge.hidden = !S.sessions.length;
      badge.textContent = String(S.sessions.length);
    }
    renderRecentSessions();
    updateChatSide();
  }

  // 日常只显示 5 个会话（置顶与当前会话始终可见）；超出部分收在「展开全部」里
  function renderRecentSessions() {
    const box = $('recentList');
    if (!box) return;
    const label = $('sessLabel');
    const pname = S.project ? (S.project.name || S.project.slug || '') : '';
    if (label) label.textContent = pname ? `会话 · ${pname}` : '项目会话';
    const collapse = $('sessCollapseBtn');
    const total = S.sessions.length;
    const expanded = localStorage.getItem(SESS_EXPANDED_KEY) === '1';
    if (collapse) {
      collapse.hidden = total <= SESS_VISIBLE;
      collapse.textContent = expanded ? `收起 ${SESS_VISIBLE}` : `展开全部 ${total}`;
      collapse.title = expanded ? `收起，只显示 ${SESS_VISIBLE} 个` : `展开全部 ${total} 个会话`;
    }
    if (!total) {
      box.innerHTML = `<li class="rail__empty">${esc(sessionEmptyText(S.sessionState))}</li>`;
      renderArchivedSessions();
      return;
    }
    const keep = new Set();
    const add = (s) => { if (s) keep.add(s.name); };
    S.sessions.filter((s) => s.pinned).forEach(add);
    add(S.sessions.find((s) => s.name === S.chat.session));
    for (const s of S.sessions) {
      if (keep.size >= Math.max(SESS_VISIBLE, S.sessions.filter((x) => x.pinned).length)) break;
      add(s);
    }
    const visible = expanded ? S.sessions : S.sessions.filter((s) => keep.has(s.name));
    box.innerHTML = visible.map((s) => `
      <li class="recent-item">
        <button class="recent${s.name === S.chat.session ? ' is-active' : ''}" type="button" data-session="${esc(s.name)}">
          <span>${s.pinned ? '<i class="recent-pin" title="已置顶">顶</i>' : ''}${esc(s.name)}</span><em class="mono-label">${s.messages || 0}</em>
        </button>
        <span class="row-acts">
          <button class="row-act${s.pinned ? ' is-on' : ''}" type="button" data-sess-pin="${esc(s.name)}" data-on="${s.pinned ? '0' : '1'}" title="${s.pinned ? '取消置顶' : '置顶会话'}">${s.pinned ? '取消顶' : '顶'}</button>
          <button class="row-act" type="button" data-sess-arch="${esc(s.name)}" title="归档（从列表收起，可恢复）">归</button>
          <button class="row-act" type="button" data-sess-del="${esc(s.name)}" title="删除会话">删</button>
        </span>
      </li>`).join('');
    renderArchivedSessions();
  }

  function renderArchivedSessions() {
    const wrap = $('archivedSessWrap');
    const list = $('archivedSessList');
    const btn = $('archivedSessToggle');
    const cnt = $('archivedSessCount');
    if (!wrap || !list) return;
    const arch = S.archivedSessions || [];
    wrap.hidden = !arch.length;
    if (!arch.length) { list.innerHTML = ''; list.hidden = true; return; }
    if (cnt) cnt.textContent = String(arch.length);
    const open = localStorage.getItem(ARCHIVED_SESS_OPEN_KEY) === '1';
    list.hidden = !open;
    if (btn) btn.setAttribute('aria-expanded', open ? 'true' : 'false');
    list.innerHTML = arch.map((s) => `
      <li class="recent-item">
        <span class="recent recent--dim"><span>${esc(s.name)}</span><em class="mono-label">${s.messages || 0}</em></span>
        <span class="row-acts">
          <button class="row-act" type="button" data-sess-restore="${esc(s.name)}" title="恢复到会话列表">恢复</button>
          <button class="row-act" type="button" data-sess-del="${esc(s.name)}" title="彻底删除归档会话">删</button>
        </span>
      </li>`).join('');
  }

  async function manageSession(action, name) {
    if (!name) return false;
    if (action === 'delete') {
      const ok = await confirmGate({
        title: '删除会话',
        desc: `将永久删除会话「${name}」的对话文件与索引（不可恢复）。想保留内容只是从列表收起，请用「归档」。`,
        okText: '确认删除',
      });
      if (!ok) return false;
    } else if (action === 'archive') {
      const ok = await confirmGate({
        title: '归档会话',
        danger: false,
        desc: `会话「${name}」会移到 .yuheng/sessions/archive/，从日常列表收起；可在「已归档会话」里恢复或彻底删除。`,
        okText: '归档',
      });
      if (!ok) return false;
    }
    try {
      await api.control('/session/manage', { action, name });
      const verbs = { pin: '已置顶', unpin: '已取消置顶', archive: '已归档', unarchive: '已恢复', delete: '已删除' };
      toast(`会话「${name}」${verbs[action] || action}`, 'ok');
      if ((action === 'archive' || action === 'delete') && S.chat.session === name) Chat.newChat();
      await loadSessions();
      return true;
    } catch (e) { showError(e, '会话管理'); return false; }
  }

  // WP2/WP3：当前实际选择的路由/模型与降级提示（优先 selected_*，回退旧 config.model）。
  function activeModelInfo(cfg) {
    const c = cfg || {};
    const routes = Array.isArray(c.routes) ? c.routes : [];
    const sel = routes.find((r) => r && r.id === c.selected_route_id) || null;
    const model = c.selected_model || (sel && sel.model) || c.model || '';
    const local = sel ? !!(sel.local || sel.is_local) : !!c.local;
    const fb = c.active_fallback ? {
      from: c.fallback_from_label || '',
      to: c.fallback_to_label || c.selected_label || (sel && sel.label) || '',
      count: Number(c.fallback_count) || 1,
    } : null;
    return { model, local, label: model ? `${model} · ${local ? '本地' : '云端'}` : '', fallback: fb, route: sel };
  }

  function fallbackNoticeText(fb) {
    if (!fb) return '';
    const from = fb.from || '首选';
    const to = fb.to || '备用';
    const extra = fb.count > 1 ? `（累计 ${fb.count} 次）` : '';
    return `首选失败，已切换：${from} → ${to}${extra}`;
  }

  /* ------------------------------ 对话 ------------------------------ */
  const Chat = (function () {
    let es = null;
    let answerEl = null;
    let traceEl = null;
    let pendingCard = null;
    let deltaBuf = '';
    let rafId = 0;
    let thinkBuf = '';
    let thinkRaf = 0;
    let thinkBody = null;
    let fallbackToasted = false;
    let followBottom = true; // 只有用户在底部附近时才自动跟随输出；向上翻看历史时不抢滚动位置

    function activate() {
      if (!S.config) loadConfig().catch(() => {});
      loadContextInfo().catch(() => {});
      renderHead();
      recoverPending().catch(() => {});
    }

    function renderHead() {
      const t = $('chatTitle');
      const s = $('chatSub');
      const info = activeModelInfo(S.config);
      const model = S.config && S.config.configured
        ? (info.label || '未命名模型')
        : '只读浏览模式 · 未配置模型';
      const routes = S.config && Array.isArray(S.config.routes) ? S.config.routes.length : 0;
      const fb = (S.routeFallback && S.routeFallback.count) ? S.routeFallback
        : (S.config && S.config.active_fallback ? info.fallback : null);
      const fbText = fallbackNoticeText(fb);
      if (t) t.textContent = S.chat.session === 'main' ? '新会话' : S.chat.session;
      if (s) s.textContent = `会话 ${S.chat.session} · ${model}${routes ? ` · ${routes} 条路由` : ''}${fbText ? ` · ${fbText}` : ''}`;
      renderContextMeter();
      const lc = $('btnCtxLocal');
      const cc = $('btnCtxCloud');
      const isLocal = !!(S.config && S.config.configured && info.local);
      if (lc) lc.classList.toggle('is-on', isLocal);
      if (cc) cc.classList.toggle('is-on', !!(S.config && S.config.configured && !isLocal));
    }

    function showEmpty(on) {
      const e = $('chatEmpty');
      if (e) e.hidden = !on;
    }

    function appendMsg(role, text, meta) {
      showEmpty(false);
      const art = document.createElement('article');
      art.className = 'msg msg--' + role;
      if (role === 'user') {
        art.innerHTML = `
          <div class="msg__gutter"><span class="avatar avatar--user">你</span></div>
          <div class="msg__body"><p>${esc(text)}</p></div>
          <time class="msg__time">${nowClock()}</time>`;
      } else {
        art.innerHTML = `
          <div class="msg__gutter"><span class="avatar avatar--agent">
            <svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="3"></circle><circle cx="12" cy="12" r="8.5" class="avatar__ring"></circle></svg>
          </span></div>
          <div class="msg__body">
            <div class="msg__meta">
              <b>${esc(meta && meta.agent || 'Agent')}</b>
              <span class="pill pill--live" data-pill>运行中</span>
              <span class="msg__model">${esc(meta && meta.model || 'daemon')}</span>
              <time>${nowClock()}</time>
            </div>
            <ol class="trace"></ol>
            <div class="answer"></div>
            <div class="msg__usage" hidden></div>
          </div>`;
      }
      $('thread').appendChild(art);
      scrollEnd();
      return art;
    }

    function scrollEnd(force) {
      const s = $('stream');
      if (!s) return;
      if (!force && !followBottom) return;
      s.scrollTop = s.scrollHeight;
    }

    function pill(el, text, live) {
      const p = el.querySelector('[data-pill]');
      if (!p) return;
      p.className = 'pill' + (live ? ' pill--live' : '');
      p.textContent = text;
    }

    function addStep(node, name, ok, summary) {
      const li = document.createElement('li');
      li.className = 'step';
      li.dataset.state = 'done';
      li.innerHTML = `
        <span class="step__mark">${ICON('i-check', 'ico')}</span>
        <div class="step__main">
          <div class="step__head">
            <span class="step__name">${esc(name)}</span>
            <span class="step__meta">${ok ? 'ok' : 'failed'}</span>
            <span class="step__time">${nowClock()}</span>
          </div>
          <div class="step__sub">${esc(summary || '')}</div>
        </div>`;
      node.appendChild(li);
      scrollEnd();
    }

    function flushDelta() {
      rafId = 0;
      if (!answerEl || !deltaBuf) return;
      answerEl.textContent += deltaBuf;
      deltaBuf = '';
      scrollEnd();
    }

    /* 可见思考过程（CoT）：只有模型返回思考内容时才出现，默认展开，可手动折叠 */
    function ensureThinkBox(body) {
      if (!body) return null;
      let box = body.querySelector('.think');
      if (!box) {
        box = document.createElement('details');
        box.className = 'think';
        box.hidden = true;
        box.innerHTML = `
          <summary>
            <svg class="ico ico--xs think__caret" aria-hidden="true"><use href="#i-chevron"></use></svg>
            <b>思考过程</b><em data-think-hint></em>
          </summary>
          <div class="think__body"><p data-think-text></p></div>`;
        const trace = body.querySelector('.trace');
        body.insertBefore(box, trace || body.querySelector('.answer'));
      }
      return box;
    }

    function flushThink() {
      thinkRaf = 0;
      if (!thinkBuf || !thinkBody) { thinkBuf = ''; return; }
      const p = thinkBody.querySelector('.think [data-think-text]');
      if (p) p.textContent += thinkBuf;
      thinkBuf = '';
      scrollEnd();
    }

    function onThink(text) {
      const body = answerEl && answerEl.closest('.msg__body');
      if (!body || !text) return;
      thinkBody = body;
      const box = ensureThinkBox(body);
      if (!box) return;
      box.hidden = false;
      if (!box.dataset.seen) { box.dataset.seen = '1'; box.open = true; }
      box.classList.add('is-live');
      const hint = box.querySelector('[data-think-hint]');
      if (hint) hint.textContent = '思考中…';
      thinkBuf += text;
      if (!thinkRaf) thinkRaf = requestAnimationFrame(flushThink);
    }

    function settleThink(authoritative, bodyArg) {
      if (thinkRaf) { cancelAnimationFrame(thinkRaf); thinkRaf = 0; }
      if (thinkBuf) flushThink();
      const body = bodyArg || (answerEl && answerEl.closest('.msg__body'));
      if (!body) return;
      let box = body.querySelector('.think');
      if (!box && authoritative) box = ensureThinkBox(body);
      if (!box) return;
      if (authoritative) {
        const p = box.querySelector('[data-think-text]');
        if (p && !p.textContent.trim()) p.textContent = authoritative;
      }
      const p = box.querySelector('[data-think-text]');
      const text = p ? p.textContent : '';
      box.classList.remove('is-live');
      if (!text.trim()) {
        if (!box.dataset.seen) box.hidden = true;
        return;
      }
      box.hidden = false;
      if (!box.dataset.seen) { box.dataset.seen = '1'; box.open = true; }
      const hint = box.querySelector('[data-think-hint]');
      if (hint) hint.textContent = `已思考 · ${text.length} 字`;
    }

    function renderTurnUsage(turnUsage, bodyArg) {
      const body = bodyArg || (answerEl && answerEl.closest('.msg__body'));
      if (!body) return;
      const line = usageSummary(turnUsage);
      if (!line) return;
      let el = body.querySelector('.msg__usage');
      if (!el) {
        el = document.createElement('div');
        el.className = 'msg__usage';
        el.hidden = true;
        body.appendChild(el);
      }
      el.hidden = false;
      el.textContent = line;
      el.title = '本轮模型调用合计：输入 prompt / 输出 completion；API 计费口径来自服务端 usage，估算口径按字符折算';
    }

    function openStream(params) {
      closeStream();
      S.chat.ctxLimit = readCtxLimit();
      const payload = Object.assign({ confirm: '1' }, params);
      if (S.chat.ctxLimit > 0) payload.history_input_tokens = String(S.chat.ctxLimit);
      const q = new URLSearchParams(payload);
      es = new EventSource(api.url('/agent/stream?' + q.toString()));
      es.onmessage = (m) => {
        let ev;
        try { ev = JSON.parse(m.data); } catch (e) { return; }
        handleEvent(ev);
      };
      es.onerror = () => {
        if (!es) return;
        if (es.readyState === EventSource.CLOSED) {
          // 以前这里调用 Chat.finish，但 Chat 没导出 finish：onerror 抛 TypeError，
          // 界面会永远停在「运行中」且没有任何提示（静默卡死）。现在直接调用闭包内的 finish。
          closeStream();
          finish('连接中断（模型流被中断或审批已失效）；已完成的步骤都保留，可点下方「继续这一轮」重试', false);
        }
      };
    }

    function closeStream() {
      if (es) { es.close(); es = null; }
    }

    function handleEvent(ev) {
      if (ev.event === 'start') {
        return;
      }
      if (ev.event === 'think') {
        onThink(ev.text || '');
        return;
      }
      if (ev.event === 'status') {
        const body = answerEl && answerEl.closest('.msg__body');
        if (body && body.parentElement) pill(body.parentElement, ev.text || '运行中', true);
        return;
      }
      if (ev.event === 'compressed') {
        if (traceEl) {
          const note = ev.note || `已压缩旧消息，估算释放 ${num(ev.tokens_freed_estimate)} tokens`;
          addStep(traceEl, '上下文压缩', true, note);
        }
        return;
      }
      if (ev.event === 'delta') {
        deltaBuf += ev.text || '';
        if (!rafId) rafId = requestAnimationFrame(flushDelta);
        return;
      }
      if (ev.event === 'route') {
        if (ev.selected_model && S.config) S.config.selected_model = ev.selected_model;
        const count = Number(ev.fallback_count) || 0;
        if (count > 0) {
          const fb = {
            from: ev.fallback_from_label || ev.last_fallback_from_label || '',
            to: ev.fallback_to_label || ev.last_fallback_to_label || '',
            count,
          };
          S.routeFallback = fb;
          renderHead();
          if (!fallbackToasted && fb.from && fb.to) {
            fallbackToasted = true;
            toast(`首选失败，已切换：${fb.from} → ${fb.to}`, 'bad');
          }
        }
        return;
      }
      if (ev.event === 'tool') {
        if (traceEl) addStep(traceEl, ev.tool || 'tool', !!ev.ok, ev.summary || '');
        return;
      }
      if (ev.event === 'diagnostics') {
        if (traceEl) {
          const checked = ev.checked !== false;
          const errs = Number(ev.errors || 0);
          const warns = Number(ev.warnings || 0);
          const file = ev.file || '';
          const title = checked ? `自动诊断 ${file}`.trim() : `自动诊断未完成 ${file}`.trim();
          let detail = checked
            ? `${errs} 错误 / ${warns} 警告（${ev.backend || '快检'}）`
            : (ev.note || '后端未返回结果');
          const list = Array.isArray(ev.diagnostics) ? ev.diagnostics : [];
          if (checked && list.length) {
            const d = list[0];
            detail += ` · L${d.line || 1}:${d.col || 1} ${d.severity || ''} ${d.message || ''}`;
          }
          addStep(traceEl, title, checked && errs === 0, detail);
        }
        return;
      }
      if (ev.event === 'done') {
        finish(null, true, ev.result);
        return;
      }
      if (ev.event === 'error') {
        finish(`[${ev.code || 'error'}] ${ev.message || ''}`, false);
      }
    }

    function finish(note, ok, result) {
      closeStream();
      S.chat.busy = false;
      setBusy(false);
      const body = answerEl ? answerEl.closest('.msg__body') : null;
      if (note && body) {
        const err = document.createElement('div');
        err.className = 'chat-error';
        err.textContent = note;
        body.appendChild(err);
        // 模型/网络中断时给出可点的「继续这一轮」：已完成的步骤与工具结果都在会话里，接着做即可
        if (!result) {
          const retry = document.createElement('button');
          retry.type = 'button';
          retry.className = 'ghost-btn btn--sm chat-retry';
          retry.dataset.retryContinue = '1';
          retry.textContent = '继续这一轮（已完成的步骤保留）';
          retry.addEventListener('click', () => { retry.disabled = true; send('继续'); });
          body.appendChild(retry);
        }
      }
      // 模型返回 done 却没有任何正文/步骤：明确提示，不留一片空白
      if (result && result.status === 'done' && !String(result.reply || '').trim()
        && !(Array.isArray(result.steps) && result.steps.length)
        && answerEl && !answerEl.textContent.trim() && body) {
        const gap = document.createElement('div');
        gap.className = 'chat-error';
        gap.textContent = '模型这一轮没有返回任何内容（上游中断或空响应时会出现）；已完成的步骤已保留，可点「继续这一轮」或再发一句「继续」。';
        body.appendChild(gap);
      }
      if (body) pill(body.parentElement, ok ? '已完成' : '失败', false);
      settleThink(result && result.reasoning ? result.reasoning : '', body);
      if (result) {
        if (answerEl && result.reply) answerEl.textContent = result.reply;
        if (Array.isArray(result.steps) && traceEl && !traceEl.children.length) {
          result.steps.forEach((s) => addStep(traceEl, s.tool || s.name || 'step', s.ok !== false, s.summary || ''));
        }
        if (result.status === 'need_confirm' && result.pending) {
          S.chat.pending = result.pending;
          renderPending(body, result.pending);
        }
        if (result.status === 'await_question' && result.question) {
          S.chat.pending = result.pending || null;
          pill(body && body.parentElement, '等待选择', true);
          renderQuestion(body, result.question);
        }
        if (result.usage && result.usage.turn) renderTurnUsage(result.usage.turn, body);
        if (result.fallback_count > 0 || result.active_fallback) {
          S.routeFallback = {
            from: result.fallback_from_label || '',
            to: result.fallback_to_label || '',
            count: Number(result.fallback_count) || 1,
          };
          renderHead();
        }
      }
      scrollEnd();
      loadSessions().catch(() => {});
      loadUsage().catch(() => {});
      loadContextInfo().catch(() => {});
    }

    /* ---------- 交互选项卡（question.card@1，PC-30；opinion.card@1 复用同一渲染，PC-33） ---------- */
    const qTimers = [];
    let activeQ = null;
    function clearQTimers() {
      while (qTimers.length) clearInterval(qTimers.pop());
      activeQ = null;
    }

    function renderQuestion(body, card, onCustom) {
      if (!body || !card || !card.id) return;
      const qid = String(card.id);
      if (body.querySelector('.qcard[data-qid="' + qid + '"]')) return;
      const isOpinion = card.schema === 'opinion.card@1';
      const opts = Array.isArray(card.options) ? card.options : [];
      const multi = !!card.multi;
      const allowFree = !!card.allow_free_text;
      const recId = card.recommendation || ((opts.find((o) => o.recommended) || {}).id) || '';
      const selected = new Set();
      const box = document.createElement('div');
      box.className = 'qcard' + (isOpinion ? ' is-opinion' : '');
      box.dataset.qid = qid;
      box.innerHTML = `
        <div class="qcard__head">${ICON('i-zap', 'ico ico--sm')}<b>${isOpinion ? '观点卡 · 需要你拍板' : '需要你拍板'}</b>
          <span class="pill pill--live" data-qpill>${multi ? '可多选' : '单选'}${allowFree ? ' · 可补充' : ''}</span></div>
        ${card.title ? `<div class="qcard__q">${esc(card.title)}</div>` : ''}
        <div class="qcard__q">${esc(isOpinion ? (card.headline || '') : (card.question || ''))}</div>
        ${isOpinion && card.summary ? `<div style="font-size:11.5px;color:var(--text-2);line-height:1.65;margin-bottom:4px">${esc(card.summary)}</div>` : ''}
        ${!isOpinion && card.context_doc ? `<div class="qcard__ctx">参考：${esc(card.context_doc)}</div>` : ''}
        ${isOpinion && card.doc_path ? `<div class="qcard__ctx">详细文档：${esc(card.doc_path)}</div>` : ''}
        <div class="qcard__opts"></div>
        ${allowFree ? `<div class="qcard__free"><input type="text" maxlength="400" placeholder="补充想法 / 理由（可留空）"></div>` : ''}
        <div class="qcard__foot">
          <button class="btn btn--primary" type="button" data-qact="submit">${isOpinion ? '就按这个办' : '提交选择'}</button>
          <button class="ghost-btn" type="button" data-qact="cancel">取消</button>
          <span class="qcard__status" data-qstatus></span>
          <span class="qcard__timer" data-qtimer></span>
        </div>`;
      const list = box.querySelector('.qcard__opts');
      opts.forEach((o, i) => {
        const b = document.createElement('button');
        b.type = 'button';
        b.className = 'qopt';
        b.dataset.oid = o.id;
        b.innerHTML = `
          <span class="qopt__key">${i < 9 ? i + 1 : '·'}</span>
          <span class="qopt__main">
            <span class="qopt__label">${esc(o.label || o.id)}${(o.recommended || o.id === recId) ? '<span class="qopt__rec">推荐</span>' : ''}</span>
            ${o.desc ? `<span class="qopt__desc">${esc(o.desc)}</span>` : ''}
            ${o.opinion ? `<span class="qopt__op">意见：${esc(o.opinion)}</span>` : ''}
          </span>`;
        b.addEventListener('click', () => {
          if (box.dataset.done === '1') return;
          if (multi) {
            if (selected.has(o.id)) selected.delete(o.id); else selected.add(o.id);
          } else {
            selected.clear();
            selected.add(o.id);
          }
          list.querySelectorAll('.qopt').forEach((x) => x.classList.toggle('is-on', selected.has(x.dataset.oid)));
          const st = box.querySelector('[data-qstatus]');
          if (st) { st.className = 'qcard__status'; st.textContent = ''; }
        });
        list.appendChild(b);
      });
      body.appendChild(box);
      scrollEnd();
      const freeInput = box.querySelector('.qcard__free input');
      const statusEl = box.querySelector('[data-qstatus]');
      const timerEl = box.querySelector('[data-qtimer]');

      function answerText(c) {
        const a = c && c.answer;
        if (!a) return '';
        if (c.status === 'cancelled') return '已取消（未选择）';
        if (c.status === 'expired') return '已超时（无默认选项）';
        const labels = ((a.labels && a.labels.length) ? a.labels : (a.selected || [])).map((x) => {
          const hit = opts.find((o) => o.id === x);
          return hit ? (hit.label || x) : x;
        }).join('、');
        let t = a.action === 'timeout' ? `已超时，采用默认：${labels}` : `已选择：${labels}`;
        if (a.free_text) t += `；补充：${a.free_text}`;
        return t;
      }
      function finishCard(c) {
        box.dataset.done = '1';
        box.classList.add('is-done');
        box.querySelectorAll('.qopt').forEach((x) => { x.disabled = true; });
        box.querySelectorAll('[data-qact]').forEach((x) => { x.disabled = true; });
        if (freeInput) freeInput.disabled = true;
        const ok = c && (c.status === 'answered' || c.status === 'timeout_default');
        statusEl.className = 'qcard__status ' + (ok ? 'is-ok' : 'is-warn');
        statusEl.textContent = answerText(c) || '已收口';
        timerEl.textContent = '';
        const p = box.querySelector('[data-qpill]');
        if (p) { p.className = 'pill'; p.textContent = ok ? '已选择' : (c && c.status === 'cancelled' ? '已取消' : '已关闭'); }
        if (activeQ && activeQ.id === qid) activeQ = null;
      }

      async function send(action) {
        if (box.dataset.done === '1') return;
        const ft = freeInput ? freeInput.value.trim() : '';
        if (action === 'submit' && selected.size === 0 && !ft) {
          statusEl.className = 'qcard__status is-warn';
          statusEl.textContent = multi ? '请至少选一项，或填写补充' : '请先选一个选项';
          return;
        }
        box.querySelectorAll('[data-qact]').forEach((x) => { x.disabled = true; });
        statusEl.className = 'qcard__status';
        statusEl.textContent = action === 'cancel' ? '取消中…' : (action === 'timeout' ? '超时处理中…' : '提交中…');
        const payload = {
          id: qid,
          session: S.chat.session,
          action: action === 'cancel' ? 'cancel' : (action === 'timeout' ? 'timeout' : 'submit'),
          selected: Array.from(selected),
          free_text: ft,
        };
        if (S.chat.ctxLimit > 0) payload.history_input_tokens = S.chat.ctxLimit;
        // 观点卡（opinion.card@1）等外部卡：复用同一选项渲染，但提交走自定义回调
        if (typeof onCustom === 'function') {
          try {
            if (payload.action !== 'cancel') await onCustom(payload);
            finishCard({
              status: payload.action === 'cancel' ? 'cancelled' : 'answered',
              answer: { selected: payload.selected, labels: payload.selected, free_text: ft, action: payload.action },
            });
          } catch (e) {
            statusEl.className = 'qcard__status is-warn';
            statusEl.textContent = (e && e.message) || '提交失败';
            box.querySelectorAll('[data-qact]').forEach((x) => { x.disabled = false; });
          }
          return;
        }
        try {
          const res = await api.post('/agent/answer', payload);
          const c = (res && res.question && res.question.id) ? res.question : {
            id: qid, status: action === 'cancel' ? 'cancelled' : (action === 'timeout' ? 'timeout_default' : 'answered'),
            answer: { selected: payload.selected, free_text: ft, action: payload.action },
          };
          finishCard(c);
          const node = appendMsg('agent', '', { agent: 'Agent', model: (S.config && S.config.model) || 'continue' });
          renderAnswerResult(node, res || {});
          loadSessions().catch(() => {});
          loadUsage().catch(() => {});
          loadContextInfo().catch(() => {});
        } catch (e) {
          // 已超时/已收口时以服务端状态为准刷新卡片
          try {
            const q = await api.route('/agent/question?id=' + encodeURIComponent(qid));
            if (q && q.id) finishCard(q);
          } catch (e2) {
            statusEl.className = 'qcard__status is-warn';
            statusEl.textContent = (e && e.message) || '提交失败';
            box.querySelectorAll('[data-qact]').forEach((x) => { x.disabled = false; });
          }
        }
      }

      box.querySelector('[data-qact="submit"]').addEventListener('click', () => send('submit'));
      box.querySelector('[data-qact="cancel"]').addEventListener('click', () => send('cancel'));
      if (freeInput) freeInput.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') { e.preventDefault(); send('submit'); }
      });
      activeQ = { id: qid, box, selected, multi, freeInput, send, opts };
      if (!S.chat.busy) {
        // 键盘：1–4 选对应选项，Enter 提交，Esc 取消（在输入框里打字时不抢键）
        activeQ.focusFirst = () => { const f = list.querySelector('.qopt'); if (f) f.focus(); };
      }
      const timeoutS = Number(card.timeout_s) || 0;
      if (timeoutS > 0) {
        const expires = Number(card.expires_at) > 0 ? Number(card.expires_at)
          : (Number(card.created_at || (Date.now() / 1000)) + timeoutS);
        const tick = () => {
          if (box.dataset.done === '1') return;
          const left = Math.max(0, Math.ceil(expires - Date.now() / 1000));
          const defOpt = card.default_option ? opts.find((o) => o.id === card.default_option) : null;
          timerEl.textContent = left > 0
            ? `${left}s 后${defOpt ? '按默认「' + (defOpt.label || defOpt.id) + '」处理' : '超时关闭'}`
            : '超时处理中…';
          timerEl.className = 'qcard__timer' + (left <= 10 ? ' is-soon' : '');
          if (left <= 0) send('timeout');
        };
        const timer = setInterval(tick, 500);
        qTimers.push(timer);
        tick();
      }
      scrollEnd();
    }

    function renderAnswerResult(node, res) {
      const body = node.querySelector('.msg__body');
      const trace = node.querySelector('.trace');
      const ans = node.querySelector('.answer');
      if (ans && res.reply) ans.textContent = res.reply;
      settleThink(res.reasoning || '', body);
      if (Array.isArray(res.steps)) {
        res.steps.forEach((s) => addStep(trace, s.tool || s.name || 'step', s.ok !== false, s.summary || ''));
      }
      if (res.status === 'need_confirm' && res.pending) {
        S.chat.pending = res.pending;
        pill(node, '待批准', true);
        renderPending(body, res.pending);
      } else if (res.status === 'await_question' && res.question) {
        S.chat.pending = res.pending || null;
        pill(node, '等待选择', true);
        renderQuestion(body, res.question);
      } else if (res.status === 'answer_recorded') {
        pill(node, '已记录', false);
        const err = document.createElement('div');
        err.className = 'chat-error';
        err.textContent = '作答已记录，但继续对话失败：[' + (res.resume_code || 'error') + '] ' + (res.resume_error || '');
        body.appendChild(err);
      } else {
        pill(node, res.status === 'done' ? '已完成' : String(res.status || '已完成'), false);
      }
      if (res.usage && res.usage.turn) renderTurnUsage(res.usage.turn, body);
      scrollEnd();
    }

    async function recoverPending() {
      if (S.chat.busy) return;
      try {
        const d = await api.route('/agent/pending?session=' + encodeURIComponent(S.chat.session));
        const card = d && d.pending;
        if (!card || !card.id) return;
        if (document.querySelector('.qcard[data-qid="' + card.id + '"]')) return;
        showEmpty(false);
        const node = appendMsg('agent', '', { agent: 'Agent', model: '恢复待答' });
        traceEl = node.querySelector('.trace');
        answerEl = node.querySelector('.answer');
        pill(node, '等待选择', true);
        renderQuestion(node.querySelector('.msg__body'), card);
      } catch (e) { /* 旧版 daemon 无此路由：忽略 */ }
    }

    // 在线演示版白名单：这些写/执行工具在演示环境自动批准，免去每步点击
    const DEMO_AUTO_TOOLS = ['fs.write', 'fs.edit', 'doc.render', 'code.index', 'rag.build', 'memory.add', 'todo.set'];
    let demoAutoFlag = null;
    let demoAutoTools = DEMO_AUTO_TOOLS;
    async function demoAutoEnabled() {
      if (demoAutoFlag !== null) return demoAutoFlag;
      try {
        const r = await fetch('/__demo/quota', { cache: 'no-store' });
        const j = r && r.ok ? await r.json() : null;
        demoAutoFlag = !!(j && j.ok && j.auto_approve);
        if (demoAutoFlag && Array.isArray(j.auto_approve_tools) && j.auto_approve_tools.length) demoAutoTools = j.auto_approve_tools.map(String);
      } catch (e) { demoAutoFlag = false; }
      return demoAutoFlag;
    }
    // 一键自动审批的规则范围：路径写工具取文件所在目录 /**（根级文件精确匹配），其余工具 scope=project
    function autoRuleScopeFor(tool, args) {
      if (!/^(fs\.write|sandbox\.write|sandbox\.rm)$/.test(tool)) return 'project';
      const raw = String((args && args.path) || '').trim().replace(/\\/g, '/').replace(/^\.\//, '').replace(/^\/+/, '');
      if (!raw || /[*?]/.test(raw)) return '';
      const idx = raw.lastIndexOf('/');
      return idx > 0 ? raw.slice(0, idx) + '/**' : raw;
    }

    function renderPending(body, pending) {
      if (!body) return;
      const box = document.createElement('div');
      box.className = 'pending';
      const args = pending.args ? JSON.stringify(pending.args, null, 2) : '';
      box.innerHTML = `
        <div class="pending__head">${ICON('i-zap', 'ico ico--sm')}<b>${esc(pending.name)}</b><span class="pill">待批准</span></div>
        <p class="pending__desc">这是写 / 执行类工具，daemon 已挂起；批准后才会真正执行。</p>
        ${args ? `<pre class="pending__args">${esc(args)}</pre>` : ''}
        <div class="pending__act">
          <button class="btn btn--danger" type="button" data-pending="approve">批准执行</button>
          <button class="ghost-btn" type="button" data-pending="auto">自动批准此类</button>
          <button class="ghost-btn" type="button" data-pending="deny">拒绝</button>
        </div>`;
      body.appendChild(box);
      pendingCard = box;
      let deciding = false; // 防止「手动批准」与「演示自动放行」同时触发两次续跑
      // 批准/拒绝后统一续跑：批准先拿一次性审批令牌（绑定 agent.stream + 参数）
      const proceed = async (act, b, modelLabel) => {
        if (deciding) return;
        deciding = true;
        let extra = {};
        if (act === 'approve') {
          // PC-04：批准会真实执行写/执行工具，先拿一次性审批令牌（绑定 agent.stream + 参数）
          const iss = await api.issueApproval({ tool: 'agent.stream', args: { session: S.chat.session, approve: '1' } });
          if (!iss || !iss.approval_id) { deciding = false; toast('申请一次性审批令牌失败：请刷新页面重试', 'bad'); return; }
          extra = { approval: iss.approval_id };
        }
        if (b) b.disabled = true;
        box.remove();
        S.chat.pending = null;
        pendingCard = null;
        followBottom = true;
        const node = appendMsg('agent', '', { agent: 'Agent', model: modelLabel || 'continue' });
        traceEl = node.querySelector('.trace');
        answerEl = node.querySelector('.answer');
        deltaBuf = '';
        thinkBuf = '';
        thinkBody = null;
        S.chat.busy = true;
        setBusy(true);
        openStream(Object.assign(act === 'approve' ? { session: S.chat.session, approve: '1' } : { session: S.chat.session, deny: '1' }, extra));
      };
      box.addEventListener('click', async (e) => {
        const b = e.target.closest('[data-pending]');
        if (!b) return;
        const act = b.dataset.pending;
        if (act === 'auto') {
          const scope = autoRuleScopeFor(pending.name, pending.args || {});
          const pol = (S.approvals && S.approvals.policy) || null;
          const bad = pol ? (pol.forbidden || []).find((f) => f.tool === pending.name) : null;
          if (bad) { toast(`该工具禁止自动审批：${bad.reason}`, 'bad'); return; }
          if (!scope) { toast('路径写工具缺少 path，无法限定自动审批范围，请手动批准', 'bad'); return; }
          const risky = /^(fs\.rm|fs\.mv|sandbox\.rm)$/.test(pending.name);
          const yes = await confirmGate({
            title: '自动批准此类操作',
            desc: `将建立自动审批规则：${pending.name}（范围 ${scope}），并批准本次执行。之后命中该规则的同类操作不再弹窗、直接执行并写审计（带规则 id）；可随时在「审批中心」停用或删除。`
              + (risky ? '注意：该工具会删除 / 移动文件，命中规则的后续同类操作将直接执行。' : ''),
            detail: args,
            okText: '建立规则并批准',
            danger: false,
          });
          if (!yes) return;
          try {
            await api.control('/approval/rules', { action: 'save', tool: pending.name, scope, max_size: 0, max_uses: 0, expires_at: 0, enabled: true, note: '挂起卡片一键建立' });
          } catch (err) { showError(err, '建立自动审批规则'); return; }
          toast(`已建立自动审批规则：${pending.name} · ${scope}`, 'ok');
          try { await Approvals.reload(); } catch (err) { /* 审批中心未激活时忽略 */ }
          await proceed('approve', b, '自动审批');
          return;
        }
        const yes = await confirmGate({
          title: act === 'approve' ? '批准执行工具' : '拒绝执行工具',
          desc: act === 'approve'
            ? `即将真实执行 ${pending.name}，可能写文件或启动进程。`
            : `不执行 ${pending.name}，并在对话里告知模型。`,
          detail: args,
          okText: act === 'approve' ? '批准并执行' : '确认拒绝',
        });
        if (!yes) return;
        await proceed(act, b);
      });
      // 在线演示版：白名单工具自动放行（本地完整版不触发）
      if (DEMO_AUTO_TOOLS.includes(pending.name)) {
        demoAutoEnabled().then((on) => {
          if (!on || deciding || !demoAutoTools.includes(pending.name) || !box.isConnected || S.chat.busy) return;
          toast(`演示版自动审批：已自动批准 ${pending.name}`, 'ok');
          proceed('approve', box.querySelector('[data-pending="approve"]'), '自动审批').catch(() => {});
        }).catch(() => {});
      }
    }

    function setBusy(on) {
      const send = $('sendBtn');
      const stop = $('stopBtn');
      if (send) send.disabled = on || !!(S.ui && S.ui.readOnly);
      if (stop) stop.hidden = !on;
    }

    async function send(text) {
      const msg = String(text || '').trim();
      if (!msg || S.chat.busy) return;
      if (!S.health) {
        const ok = await loadHealth();
        if (!ok) { toast('daemon 未连接：先启动 yuheng-daemon', 'bad'); return; }
      }
      // PC-35：未配置/停用模型时进入只读浏览模式，不报错、不假装可用
      if (!(S.config && S.config.configured)) {
        appendMsg('user', msg);
        const ro = appendMsg('agent', '', { agent: 'Agent', model: '只读浏览模式' });
        ro.querySelector('.answer').textContent =
          '当前未配置模型，处于只读浏览模式：可以浏览资产、门禁、仿真报告与验证台；对话、总结与工具循环不可用。\n' +
          '需要对话时，请在「设置」中启用本机模型或填写云端 base_url。';
        pill(ro, '只读浏览模式', false);
        scrollEnd();
        return;
      }
      S.chat.busy = true;
      setBusy(true);
      S.routeFallback = null;
      fallbackToasted = false;
      followBottom = true; // 自己发起新一轮对话：回到跟随底部
      appendMsg('user', msg);
      const node = appendMsg('agent', '', {
        agent: 'Agent',
        model: activeModelInfo(S.config).model || 'auto',
      });
      traceEl = node.querySelector('.trace');
      answerEl = node.querySelector('.answer');
      deltaBuf = '';
      thinkBuf = '';
      thinkBody = null;
      if (thinkRaf) { cancelAnimationFrame(thinkRaf); thinkRaf = 0; }
      const mode = ($('askMode') && $('askMode').value) || 'auto';
      if (mode === 'plan') { runPlan(msg, node); return; }
      if (mode === 'orchestrate') { runOrchestrate(msg, node); return; }
      // auto（默认）：交给模型自己判断——直接答 / 调工具 / task.explore / task.orchestrate / tool.create
      // 多模态：把已上传到 sandbox/uploads/ 的附件清单带给 agent（图片由服务端按模型能力决定直传或降级说明）
      const params = { session: S.chat.session, message: msg };
      if (uploaded.length) {
        params.attachments = JSON.stringify(uploaded.map((f) => ({
          name: f.name, path: f.path, mime: f.mime || '',
        })));
        const names = uploaded.map((f) => f.name).join('、');
        const ub = node.previousElementSibling && node.previousElementSibling.querySelector('.msg__body p');
        if (ub) ub.textContent = `${msg} ｜ 附件：${names}`;
        uploaded.length = 0;
        updateChatSide();
      }
      openStream(params);
    }

    async function runPlan(text, node) {
      const trace = node.querySelector('.trace');
      const ans = node.querySelector('.answer');
      pill(node, '拆解中…（CPU 模型约 1–2 分钟）', true);
      try {
        const d = await api.tool('agent.plan', { message: text });
        const tasks = d.tasks || [];
        tasks.forEach((t) => addStep(trace, `${t.id || ''} ${t.role || 'task'}`.trim(), true,
          `${t.goal || ''}${t.why ? ' · ' + t.why : ''}`));
        ans.textContent = `目标：${d.goal || text}\n共拆出 ${tasks.length} 个子任务（只拆解，不执行）。`;
        pill(node, '已拆解', false);
      } catch (e) {
        finish(`[plan] ${e.message}`, false);
        return;
      }
      S.chat.busy = false;
      setBusy(false);
      scrollEnd();
    }

    async function runOrchestrate(text, node) {
      const ok = await confirmGate({
        title: '主从编排',
        desc: '主管拆任务 → 子 agent 只读查证 → 主管汇总；写操作只会列成建议，不会直接执行。',
        detail: text.slice(0, 240),
        okText: '开始编排',
      });
      if (!ok) {
        node.remove();
        S.chat.busy = false;
        setBusy(false);
        return;
      }
      const trace = node.querySelector('.trace');
      const ans = node.querySelector('.answer');
      pill(node, '编排中…（只读查证，较慢）', true);
      try {
        const d = await api.post('/agent/orchestrate', { message: text, session: S.chat.session });
        (d.workers || []).forEach((w) => addStep(trace, `${w.id || ''} ${w.role || 'worker'}`.trim(), true,
          `${w.summary || ''}${w.verified ? ' · 已验证' : ''}`));
        let out = d.reply || '（没有回复）';
        const acts = d.proposed_actions || [];
        if (acts.length) {
          out += '\n\n建议动作（未执行）：\n' + acts.map((a) => `- ${a.tool || a.name || ''} ${a.why || a.detail || ''}`).join('\n');
        }
        ans.textContent = out;
        pill(node, d.status === 'done' ? '已完成' : String(d.status || ''), false);
      } catch (e) {
        finish(`[orchestrate] ${e.message}`, false);
        return;
      }
      S.chat.busy = false;
      setBusy(false);
      scrollEnd();
      loadSessions().catch(() => {});
      loadUsage().catch(() => {});
    }

    function newChat() {
      S.chat.session = 'main';
      localStorage.setItem(SESSION_KEY, 'main');
      followBottom = true;
      clearQTimers();
      $('thread').querySelectorAll('.msg').forEach((n) => n.remove());
      const pend = $('thread').querySelectorAll('.pending');
      pend.forEach((n) => n.remove());
      showEmpty(true);
      renderHead();
      loadContextInfo().catch(() => {});
      recoverPending().catch(() => {});
      $('composerInput').focus();
    }

    function selectSession(name) {
      if (!name) return;
      S.chat.session = name;
      localStorage.setItem(SESSION_KEY, name);
      followBottom = true;
      clearQTimers();
      const s = S.sessions.find((x) => x.name === name);
      $('thread').querySelectorAll('.msg').forEach((n) => n.remove());
      showEmpty(false);
      if (s && s.last) {
        const art = document.createElement('article');
        art.className = 'msg msg--agent';
        art.innerHTML = `
          <div class="msg__gutter"><span class="avatar avatar--agent">
            <svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="3"></circle><circle cx="12" cy="12" r="8.5" class="avatar__ring"></circle></svg>
          </span></div>
          <div class="msg__body">
            <div class="msg__meta"><b>会话记录</b><span class="pill">${s.messages || 0} 条</span>
              <span class="msg__model">${ago(s.updated_at)}</span></div>
            <div class="answer">${esc(s.last)}</div>
          </div>`;
        $('thread').appendChild(art);
      }
      switchView('chat');
      renderHead();
      loadSessions().catch(() => {});
      loadContextInfo().catch(() => {});
    }

    async function stop() {
      const ok = await confirmGate({
        title: '停止本轮',
        desc: '会终止正在跑的模型请求，本轮以「已取消」结束。',
        okText: '停止',
      });
      if (!ok) return;
      try {
        await api.post('/agent/cancel');
        toast('已发出停止', 'ok');
      } catch (e) { showError(e, '停止失败'); }
    }

    function bind() {
      const streamBox = $('stream');
      if (streamBox) streamBox.addEventListener('scroll', () => {
        // 距离底部 48px 内视为「跟随输出」；用户向上翻看时停止自动滚动，保持原本阅读位置
        followBottom = streamBox.scrollHeight - streamBox.scrollTop - streamBox.clientHeight <= 48;
      }, { passive: true });
      $('sendBtn').addEventListener('click', () => {
        const input = $('composerInput');
        const v = input.value;
        input.value = '';
        input.style.height = 'auto';
        send(v);
      });
      $('composerInput').addEventListener('input', (e) => {
        const el = e.target;
        el.style.height = 'auto';
        el.style.height = Math.min(el.scrollHeight, 132) + 'px';
      });
      $('composerInput').addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          $('sendBtn').click();
        }
      });
      $('stopBtn').addEventListener('click', stop);
      $('newChat').addEventListener('click', newChat);
      $('btnRefreshChat').addEventListener('click', () => {
        loadSessions().catch(() => {});
        loadUsage().catch(() => {});
        toast('已刷新会话列表', 'ok');
      });
      $('chatEmpty').addEventListener('click', (e) => {
        const b = e.target.closest('[data-ask]');
        if (!b) return;
        $('composerInput').value = b.dataset.ask;
        $('composerInput').focus();
      });
      // 交互选项卡键盘操作：1–4 选对应选项，Enter 提交，Esc 取消
      document.addEventListener('keydown', (e) => {
        if (!activeQ) return;
        const cur = activeQ;
        if (!cur.box.isConnected || cur.box.dataset.done === '1') { activeQ = null; return; }
        const tag = (e.target && e.target.tagName) || '';
        if (tag === 'TEXTAREA' || tag === 'SELECT' || (tag === 'INPUT' && e.target !== cur.freeInput)) return;
        if (e.key >= '1' && e.key <= '4' && !e.ctrlKey && !e.metaKey && !e.altKey) {
          const i = Number(e.key) - 1;
          if (i < cur.opts.length) {
            e.preventDefault();
            const btn = cur.box.querySelectorAll('.qopt')[i];
            if (btn) btn.click();
          }
          return;
        }
        if (e.key === 'Enter') {
          e.preventDefault();
          cur.send('submit');
          return;
        }
        if (e.key === 'Escape') {
          e.preventDefault();
          cur.send('cancel');
        }
      });
    }

    return {
      activate, bind, send, selectSession, newChat, renderHead, showEmpty, finish,
      renderOpinion: (body, card, onChoose) => renderQuestion(body, card, onChoose),
    };
  })();

  /* ------------------------------ 验证台 ------------------------------ */
  const Bench = (function () {
    let activated = false;
    let sel = '__unit__';
    let asmView = null;
    let asmPart = '';
    let asmJoint = '';

    let initP = null;
    async function activate() {
      if (!activated) {
        activated = true;
        initP = Bench3D.init();
      }
      if (initP) {
        try { await initP; } catch (e) { /* 降级路径已在 init 内处理 */ }
        initP = null;
      }
      Bench3D.resize();
      await reload();
    }

    /* 资产约定：deliverables/<name>/ + asset.json；具体文件由 asset.get 给路径，前端不拼目录 */
    async function resolveAsset() {
      if (S.asset) return S.asset;
      let list = [];
      try {
        const r = await api.tool('asset.list', {});
        list = (r && r.assets) || [];
      } catch (e) { list = []; }
      if (!list.length) return null;
      const want = localStorage.getItem('yuheng.asset') || '';
      const pick = list.find((a) => a.name === want) || list[0];
      S.asset = await api.tool('asset.get', { name: pick.name });
      localStorage.setItem('yuheng.asset', pick.name);
      return S.asset;
    }

    async function reload() {
      const sub = $('benchSub');
      if (!S.health) {
        const ok = await loadHealth();
        if (!ok) {
          $('benchSrc').textContent = 'daemon 离线';
          const be = $('benchEmpty');
          if (be) { be.hidden = false; be.innerHTML = empty('连不上 daemon', '先启动 yuheng-daemon，验证台的数据全部来自它的工具（bench.scene / sim.physics / asset.get）。'); }
          return;
        }
      }
      const be = $('benchEmpty');
      if (be) be.hidden = true;
      const jobs = [
        ['bench', () => api.route('/bench'), (v) => { S.bench = v; }],
        ['scene', () => api.route('/scene'), (v) => { S.scene = v; }],
        ['physics', () => api.route('/physics'), (v) => { S.physics = v; }],
        ['sim', () => api.route('/sim'), (v) => { S.sim = v; }],
        ['rig', () => api.route('/rig'), (v) => { S.rig = v; }],
        ['asset', () => resolveAsset(), (v) => { S.asset = v; S.model = v; }],
        ['aero', () => api.route('/aero'), (v) => { S.aero = v; }],
      ];
      const results = await Promise.all(jobs.map(async ([k, fn, set]) => {
        try { set(await fn()); return [k, null]; } catch (e) { return [k, e]; }
      }));
      const failed = results.filter((r) => r[1]);
      const scenesNow = (S.scene && S.scene.scenes) || [];
      if (sub) {
        // M6：面向用户只说结果；数据源与失败数收进 hover / 诊断
        sub.textContent = scenesNow.length ? `已加载 ${scenesNow.length} 个示例` : '还没有可展示的结果';
        sub.title = `数据源：bench.scene · sim.physics · asset.get${failed.length ? ` · ${failed.length} 项读取失败` : ''}`;
      }
      if (be) {
        if (!scenesNow.length && !S.asset) {
          be.hidden = false;
          be.innerHTML = empty('还没有可展示的结果', '完成一次设计或仿真后，这里会出现 3D 模型、仿真曲线和检查结论。');
        } else {
          be.hidden = true;
        }
      }
      // PC-16：验证台零件/接头只读视图（assembly.view：逐零件云图/SF + 接头反力/预紧）
      asmView = null;
      if (S.asset && S.asset.name) {
        try { asmView = await api.tool('assembly.view', { asset: S.asset.name }); } catch (e) { asmView = null; }
      }
      renderHUD();
      renderCases();
      renderRig();
      renderPhysics();
      renderAsmView();
      select(sel);
    }

    /* ---------------- PC-16 零件 / 接头视图 ---------------- */
    function renderAsmView() {
      const partsBox = $('asmParts'), jointsBox = $('asmJoints'), detail = $('asmDetail'), src = $('asmViewSrc');
      if (!partsBox) return;
      const parts = (asmView && asmView.parts) || [];
      const joints = (asmView && asmView.joints) || [];
      if (!asmView || (!parts.length && !joints.length)) {
        if (src) src.textContent = '无装配/零件数据';
        partsBox.innerHTML = '<span class="mono-label" style="padding:0 12px;color:var(--text-3)">当前资产没有 lab/part_fea.json 或 lab/assembly.json：先跑 lab.part_fea / lab.assembly</span>';
        if (jointsBox) jointsBox.innerHTML = '';
        if (detail) detail.innerHTML = '';
        return;
      }
      if (src) {
        src.textContent = (asmView.has_part_fea ? '逐零件子模型 FEA（最终判据）' : '仅概念初筛')
          + (asmView.has_assembly ? ` · 接头 ${joints.length}` : '');
      }
      if (!asmPart || !parts.some((p) => p.part_id === asmPart)) asmPart = parts.length ? parts[0].part_id : '';
      if (!asmJoint || !joints.some((j) => j.joint_id === asmJoint)) asmJoint = joints.length ? joints[0].joint_id : '';
      partsBox.innerHTML = parts.map((p) => {
        const col = p.color === 'red' ? '#ff6b63' : p.color === 'amber' ? '#ffb020' : p.color === 'yellow' ? '#ffe14d' : '#3ad17a';
        const sf = Number.isFinite(p.safety_factor) ? Number(p.safety_factor).toFixed(1) : '—';
        const sig = Number.isFinite(p.max_stress_mpa) ? Number(p.max_stress_mpa).toFixed(2) : '—';
        return `<button class="case-chip${asmPart === p.part_id ? ' is-on' : ''}" type="button" data-asm-part="${esc(p.part_id)}">
          <b><span style="color:${col}">●</span> ${esc(p.label || p.part_id)}</b><em>SF ${esc(sf)} · σ ${esc(sig)} MPa</em></button>`;
      }).join('');
      if (jointsBox) {
        jointsBox.innerHTML = joints.map((j) => `
          <button class="case-chip${asmJoint === j.joint_id ? ' is-on' : ''}" type="button" data-asm-joint="${esc(j.joint_id)}">
            <b>${esc(j.joint_id)} <span style="color:var(--text-3);font-weight:400">${esc(j.type || '')}</span></b>
            <em>${j.preload_n != null ? '预紧 ' + Number(j.preload_n).toFixed(0) + ' N' : ''}${j.normal_clamp_n != null ? ' · 夹紧 ' + Number(j.normal_clamp_n).toFixed(0) + ' N' : ''}</em>
          </button>`).join('');
        jointsBox.querySelectorAll('[data-asm-joint]').forEach((b) => b.addEventListener('click', () => { asmJoint = b.dataset.asmJoint; renderAsmView(); }));
      }
      partsBox.querySelectorAll('[data-asm-part]').forEach((b) => b.addEventListener('click', () => { asmPart = b.dataset.asmPart; renderAsmView(); }));
      if (!detail) return;
      const p = parts.find((x) => x.part_id === asmPart);
      const j = joints.find((x) => x.joint_id === asmJoint);
      let html = '';
      if (p) {
        const f = (v, d = 2) => (Number.isFinite(v) ? Number(v).toFixed(d) : '—');
        const hot = Array.isArray(p.hotspot_mm) ? p.hotspot_mm.map((v) => f(v, 1)).join(', ') : '—';
        const done = p.pass === true ? '<span class="state state--ok">pass</span>' : p.pass === false ? '<span class="state state--fail">fail</span>' : '';
        html += `<div class="panel__head" style="padding-left:0;padding-right:0"><span class="mono-label">零件 · ${esc(p.label || p.part_id)}（${esc(p.part_id)}） ${done}</span><span class="mono-label">${esc(p.geometry_source || '')} · ${esc(p.truth_level || '')}</span></div>`;
        html += `<div class="case-cols"><div><ul class="kv kv--tight">
          <li><span>最大应力</span><b class="mono-num">${f(p.max_stress_mpa, 3)} MPa</b></li>
          <li><span>安全系数</span><b class="mono-num">${f(p.safety_factor, 2)}（要求 ≥ ${f(p.required_safety, 1)}）</b></li>
          <li><span>危险度</span><b class="mono-num">${f(p.danger, 2)}</b></li>
          <li><span>固定面</span><b class="mono-num">${esc(p.fixed_face || '—')}</b></li>
          <li><span>热点位置</span><b class="mono-num">${esc(hot)} mm</b></li>
          </ul></div><div><canvas id="asmCloud" style="width:100%;height:132px;border-radius:7px;background:#070708;border:1px solid var(--line)"></canvas>
          <p class="mono-label" style="margin:4px 0 0">${esc(p.action || '')}</p></div></div>`;
        if (Array.isArray(p.assumptions) && p.assumptions.length) {
          html += `<p class="mono-label" style="margin:6px 0 0;line-height:1.7">假设：${p.assumptions.map(esc).join('；')}</p>`;
        }
      }
      if (j) {
        const f = (v, d = 1) => (Number.isFinite(v) ? Number(v).toFixed(d) : '—');
        html += `<div class="panel__head" style="padding-left:0;padding-right:0;margin-top:10px"><span class="mono-label">接头 · ${esc(j.joint_id)}（${esc(j.type || '')}）</span><span class="mono-label">${Array.isArray(j.parts) ? j.parts.map(esc).join(' ↔ ') : ''}</span></div>`;
        html += `<ul class="kv kv--tight">
          <li><span>接触反力</span><b class="mono-num">${f(j.reaction_n, 1)} N</b></li>
          <li><span>法向夹紧</span><b class="mono-num">${f(j.normal_clamp_n, 1)} N（预紧 ${f(j.preload_n, 0)} N）</b></li>
          <li><span>接触压力</span><b class="mono-num">${f(j.contact_pressure_mpa, 2)} MPa</b></li>
          <li><span>滑移裕度</span><b class="mono-num">${f(j.slip_margin, 2)} ×</b></li>
          <li><span>螺栓应力</span><b class="mono-num">${f(j.bolt_stress_mpa, 1)} MPa（许用 ${f(j.bolt_allowable_mpa, 0)}）</b></li>
        </ul>`;
      }
      detail.innerHTML = html || '<p class="mono-label" style="color:var(--text-3)">没有可显示的零件或接头</p>';
      drawAsmCloud(p);
    }

    function drawAsmCloud(part) {
      const cv = $('asmCloud');
      if (!cv || !part || !part.cloud) return;
      const c = part.cloud;
      const nx = c.nx, ny = c.ny, nz = c.nz;
      const vm = c.vm_mpa || [];
      if (!nx || !ny || !nz || !vm.length) return;
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const w = cv.clientWidth || 260;
      const h = cv.clientHeight || 132;
      cv.width = Math.round(w * dpr);
      cv.height = Math.round(h * dpr);
      const g = cv.getContext('2d');
      g.setTransform(dpr, 0, 0, dpr, 0, 0);
      g.clearRect(0, 0, w, h);
      const k = Math.floor(nz / 2);
      let max = 0;
      vm.forEach((v) => { if (v > max) max = v; });
      if (max <= 0) max = 1;
      const cw = Math.min((w - 78) / nx, (h - 22) / ny);
      const ox = 8, oy = 10;
      for (let iy = 0; iy < ny; iy += 1) {
        for (let ix = 0; ix < nx; ix += 1) {
          const v = vm[(k * ny + iy) * nx + ix] || 0;
          const t = Math.min(1, v / max);
          const r0 = Math.round(40 + 215 * t);
          const g0 = Math.round(120 - 90 * t);
          const b0 = Math.round(220 - 200 * t);
          g.fillStyle = `rgb(${r0},${g0},${b0})`;
          g.fillRect(ox + ix * cw, oy + (ny - 1 - iy) * cw, cw - 0.6, cw - 0.6);
        }
      }
      g.fillStyle = 'rgba(255,255,255,.6)';
      g.font = '9px monospace';
      g.fillText(part.part_id + ' · z 中截面', ox, h - 4);
      g.fillText(`${max.toFixed(3)} MPa`, ox + nx * cw + 8, 16);
      g.fillText('0', ox + nx * cw + 8, h - 6);
    }

    function renderHUD() {
      const p = S.physics;
      const set = (id, v) => { const el = $(id); if (el) el.textContent = v; };
      if (!p) {
        ['hudRpm', 'hudForce', 'hudSigma', 'hudFm'].forEach((id) => set(id, '—'));
        return;
      }
      set('hudRpm', num(p.rotor && p.rotor.rpm_hover, 0));
      set('hudForce', num(p.hover && p.hover.thrust_n, 2));
      set('hudSigma', num(p.strength && p.strength.sigma_plate_mpa, 1));
      set('hudFm', num(p.hover && p.hover.fm, 3));
      const note = $('hudNote');
      if (note) note.textContent = p.source ? '读数取自 sim.physics 报告，界面不重算' : '';
    }

    function renderCases() {
      const box = $('benchCases');
      if (!box) return;
      const scenes = (S.scene && S.scene.scenes) || [];
      const unit = `<button class="case-chip${sel === '__unit__' ? ' is-on' : ''}" type="button" data-case="__unit__">
          <b>整机装配</b><em>${S.model ? ((S.model.stats && S.model.stats.parts) || S.model.part_count || 0) + ' 部件' : 'GLB / 网格'}</em></button>`;
      const chips = scenes.map((s) => `
        <button class="case-chip${sel === s.id ? ' is-on' : ''}" type="button" data-case="${esc(s.id)}">
          <b>${esc(s.id)}</b><em>${esc(s.title || '')}</em>
        </button>`).join('');
      box.innerHTML = unit + chips;
      const cnt = $('benchCaseCount');
      if (cnt) { cnt.hidden = !scenes.length; cnt.textContent = scenes.length ? `${scenes.length} 个公开案例` : ''; }
      box.querySelectorAll('[data-case]').forEach((b) => {
        b.addEventListener('click', () => select(b.dataset.case));
      });
    }

    function select(id) {
      sel = id;
      $$('#benchCases [data-case]').forEach((b) => b.classList.toggle('is-on', b.dataset.case === id));
      const src = $('benchSrc');
      const hint = $('benchHint');
      if (id === '__unit__') {
        if (src) src.textContent = '整机装配';
        if (hint) hint.textContent = S.asset
          ? `来源：${S.asset.dir}${S.asset.glb_main ? ' · ' + S.asset.glb_main.file : ''} · 失败自动降级分解网格 / 几何基元`
          : '当前工作区暂无资产包：在 deliverables/<name>/ 放 asset.json 与 *.glb，或刷新 / 切换工作区';
        Bench3D.loadUnit();
      } else {
        const sc = ((S.scene && S.scene.scenes) || []).find((x) => x.id === id);
        if (src) src.textContent = id + (sc ? ' · ' + (sc.model || '') : '');
        if (hint) hint.textContent = sc ? (sc.geometry_note || sc.why || '') : '';
        Bench3D.loadScene(sc ? [sc] : []);
      }
      renderCaseDetail(id);
    }

    function renderCaseDetail(id) {
      const box = $('caseDetail');
      if (!box) return;
      if (id === '__unit__') {
        box.innerHTML = '';
        return;
      }
      const sc = ((S.scene && S.scene.scenes) || []).find((x) => x.id === id);
      if (!sc) { box.innerHTML = empty('没有这个案例', 'daemon 返回的案例里找不到该编号。'); return; }
      const params = (sc.params || []).map((p) => `
        <li><span>${esc(p.key)}</span><b class="mono-num">${esc(p.value)} ${esc(p.unit || '')}</b>
        <em>${esc(p.source || '')}</em></li>`).join('');
      const probes = (sc.probes || []).map((p) => `
        <li><span>${esc(p.label || p.id)}</span><b class="mono-num">${num(p.value, 4)} ${esc(p.unit || '')}</b></li>`).join('');
      const checks = (sc.checks || []).map((c) => `
        <li class="case-check" data-st="${esc(c.status || '')}">
          <span class="state state--${c.status === 'pass' ? 'ok' : c.status === 'fail' ? 'fail' : 'run'}">${esc(c.status || '')}</span>
          <b>${esc(c.name)}</b><em>${esc(c.substitution || '')}</em>
        </li>`).join('');
      box.innerHTML = `
        <div class="panel__head"><span class="mono-label">${esc(sc.id)} · ${esc(sc.title || '')}</span>
          <span class="mono-label">${esc(sc.kind || '')} · ${esc(sc.tier || '')}</span></div>
        <p class="case-why">${esc(sc.why || '')}</p>
        <div class="case-cols">
          <div><h4 class="mono-label">参数与来源</h4><ul class="kv kv--tight">${params || '<li><span>—</span></li>'}</ul></div>
          <div><h4 class="mono-label">读数</h4><ul class="kv kv--tight">${probes || '<li><span>—</span></li>'}</ul></div>
        </div>
        <h4 class="mono-label">判据</h4>
        <ul class="case-checks">${checks || '<li>—</li>'}</ul>`;
    }

    function renderRig() {
      const box = $('rigBody');
      if (!box) return;
      const p = S.physics;
      if (!p) { box.innerHTML = `<li><span>还没有仿真结果</span><b>—</b></li>`; return; }
      const rows = [
        ['机体质量', num(p.body && p.body.mass_kg, 2) + ' kg'],
        ['重力', num(p.body && p.body.gravity, 4) + ' m/s²'],
        ['总量重', num(p.body && p.body.weight_n, 2) + ' N'],
        ['旋转件', num(p.body && p.body.rotors)],
        ['桨径', num(p.rotor && p.rotor.diameter_m, 3) + ' m'],
        ['实度 σ', num(p.rotor && p.rotor.solidity, 4)],
        ['CT / CP', num(p.rotor && p.rotor.ct, 4) + ' / ' + num(p.rotor && p.rotor.cp, 4)],
        ['悬停 rpm', num(p.rotor && p.rotor.rpm_hover, 0)],
        ['悬停功率', num(p.hover && p.hover.p_elec_w, 1) + ' W'],
        ['推重比', num(p.hover && p.hover.thrust_to_weight, 3)],
        ['续航', num(p.hover && p.hover.endurance_min, 1) + ' min'],
        ['冲击载荷', num(p.impact && p.impact.f_n, 0) + ' N'],
        ['板 σ / SF', num(p.strength && p.strength.sigma_plate_mpa, 1) + ' MPa / ' + num(p.strength && p.strength.sf_plate, 2)],
        ['板挠度 w', num(p.strength && p.strength.w_plate_mm, 3) + ' mm'],
        ['FEM σ / f1', num(p.strength && p.strength.fem_sigma_plate_mpa, 1) + ' MPa / ' + num(p.strength && p.strength.fem_f1_hz, 0) + ' Hz'],
      ];
      box.innerHTML = rows.map((r) => `<li><span>${esc(r[0])}</span><b class="mono-num">${esc(r[1])}</b></li>`).join('');
    }

    function renderPhysics() {
      const pre = $('physJson');
      if (pre) {
        pre.textContent = S.physics ? JSON.stringify({
          body: S.physics.body,
          rotor: S.physics.rotor,
          hover: S.physics.hover,
          impact: S.physics.impact,
          strength: S.physics.strength,
          limits: S.physics.limits,
        }, null, 2) : '— 还没有仿真结果 —';
      }
      const list = $('physChecks');
      if (list) {
        const reports = (S.sim && S.sim.reports) || [];
        if (!reports.length) { list.innerHTML = `<li class="rail__empty">当前工作区暂无仿真报告（output/*/docs/sim）；请刷新或切换/新建工作区</li>`; }
        else {
          list.innerHTML = reports.map((r) => `
            <li>
              <span class="state state--${r.pass ? 'ok' : 'fail'}">${r.pass ? 'pass' : 'fail'}</span>
              <b>${esc(r.title || r.name)}</b>
              <em class="mono-label">${r.hard_pass != null ? `${r.hard_pass}/${r.hard_total}` : ''} ${r.measured ? '实测' : '未实测'}</em>
            </li>`).join('');
        }
      }
      const labBox = $('labBenchList');
      if (labBox) {
        const L = (S.asset && S.asset.lab) || null;
        if (!L) {
          labBox.innerHTML = `<li class="rail__empty">没有实验结论（到「实验台」跑有限元/返工/混合）</li>`;
        } else {
          const map = { pass: ['ok', '合格'], fail: ['fail', '不合格'], pending: ['run', '待返工'], missing: ['', '未跑'] };
          const rows = [['分支树', L.spec], ['有限元', L.fea], ['自动返工', L.rework], ['混合环境', L.mix]];
          labBox.innerHTML = rows.map(([k, v]) => {
            const m = map[v] || ['', '—'];
            return `<li><span class="state state--${m[0]}">${m[1]}</span><b>${esc(k)}</b><em class="mono-label">${L.profile ? esc(L.profile) : ''}</em></li>`;
          }).join('');
        }
      }
      const aeroBox = $('aeroList');
      if (aeroBox) {
        const levels = (S.aero && S.aero.levels) || [];
        aeroBox.innerHTML = levels.length ? levels.map((l) => `
          <li><span class="state state--${l.solved ? 'ok' : 'run'}">${l.solved ? '已算' : '未解'}</span>
            <b>${esc(l.id)} ${esc(l.name || '')}</b><em>${esc(l.cost || '')}</em></li>`).join('')
          : `<li class="rail__empty">无气动分级数据</li>`;
      }
    }

    function bind() {
      $('benchReset').addEventListener('click', () => { Bench3D.reset(); });
      $('benchExplode').addEventListener('click', () => { Bench3D.toggleExplode(); });
      $('benchReload').addEventListener('click', () => { reload().then(() => toast('验证台数据已刷新', 'ok')).catch((e) => showError(e, '刷新验证台')); });
    }

    return { activate, bind, reload, select };
  })();

  /* ------------------------------ 资产库 ------------------------------ */
  const Assets = (function () {
    let activated = false;
    let list = [];
    let cur = null;

    function currentName() {
      return localStorage.getItem('yuheng.asset') || (cur && cur.name) || '';
    }

    async function activate() {
      if (!activated) { activated = true; bind(); }
      await reload();
    }

    function bind() {
      const rl = $('assetReload');
      if (rl) {
        rl.addEventListener('click', () => reload()
          .then(() => toast('资产库已刷新', 'ok'))
          .catch((e) => showError(e, '刷新资产库')));
      }
      const grid = $('assetGrid');
      if (grid) {
        grid.addEventListener('click', (e) => {
          const card = e.target.closest('[data-asset]');
          if (card) select(card.dataset.asset).catch((err) => showError(err, '读取资产'));
        });
      }
      const pane = $('assetUsePane');
      if (pane) {
        pane.addEventListener('click', (e) => {
          if (e.target.closest('#assetUse')) setCurrent();
        });
      }
    }

    async function reload() {
      const ok = await loadHealth();
      const pill = $('assetSrc');
      if (!ok) {
        list = [];
        cur = null;
        if (pill) pill.textContent = '离线';
        render();
        renderDetail();
        return;
      }
      try {
        const r = await api.tool('asset.list', {});
        list = (r && r.assets) || [];
        if (pill) pill.textContent = `${(r && r.total) || 0} 个资产 · ${(r && r.dir) || 'deliverables'}`;
      } catch (e) {
        list = [];
        if (pill) pill.textContent = '读取失败';
        showError(e, '读取资产库');
      }
      const want = currentName();
      const pick = list.find((a) => a.name === want) || list[0];
      if (pick) {
        try { await select(pick.name, { keep: true }); } catch (e) { cur = null; }
      } else {
        cur = null;
      }
      render();
      renderDetail();
    }

    function render() {
      const box = $('assetGrid');
      const cnt = $('assetCount');
      const sub = $('assetSub');
      if (sub && S.project) {
        sub.textContent = `资产 = deliverables/<name>/asset.json + *.glb + meshes.js；库根目录：${S.project.root || ''}\\deliverables`;
      }
      if (!box) return;
      if (!list.length) {
        if (cnt) cnt.textContent = '—';
        box.innerHTML = empty('当前工作区暂无资产', '当前工作区 deliverables/<name>/ 下没有 asset.json；请点刷新重试，或切换/新建工作区后放入自有资产（asset.json 与 *.glb）。');
        return;
      }
      const want = currentName();
      const total = list.reduce((s, a) => s + (a.bytes || 0), 0);
      if (cnt) cnt.textContent = `${list.length} 个 · ${bytes(total)}`;
      box.innerHTML = list.map((a) => {
        const on = a.name === want;
        return `<button class="asset-card${on ? ' is-on' : ''}" type="button" data-asset="${esc(a.name)}">
          <span class="asset-card__top"><b>${esc(a.title || a.name)}</b><em>${esc(a.name)}</em></span>
          <p>${esc(a.dir || '')}</p>
          <span class="asset-card__tags">
            <span class="asset-tag">${esc(a.subject_type || 'asset')}</span>
            <span class="asset-tag">${a.part_count || 0} 部件</span>
            <span class="asset-tag${a.glb_main ? ' is-on' : ''}">GLB ${a.glb_count || 0}</span>
            ${a.meshes_js ? '<span class="asset-tag is-on">meshes.js</span>' : ''}
            ${on ? '<span class="asset-tag is-on">当前</span>' : ''}
          </span>
        </button>`;
      }).join('');
    }

    async function select(name, opts) {
      cur = await api.tool('asset.get', { name });
      render();
      renderDetail();
      if (!opts || !opts.keep) {
        // 只预览；「放到验证台」才改当前资产
      }
    }

    function renderDetail() {
      const box = $('assetDetail');
      const meta = $('assetDetailMeta');
      const files = $('assetFiles');
      const pane = $('assetUsePane');
      if (!cur) {
        if (meta) meta.textContent = '—';
        if (box) box.innerHTML = empty('未选择资产', '左侧点一个资产看详情。');
        if (files) files.innerHTML = '';
        if (pane) {
          pane.innerHTML = `<p class="asset-note" style="padding:12px">资产库是「放置资产」的地方：一个资产一个目录，验证台按目录名取用。</p>`;
        }
        return;
      }
      const glbs = (cur.glb || []).slice();
      if (meta) meta.textContent = `${cur.part_count || 0} 部件 · ${glbs.length} 个 GLB`;
      if (box) {
        const rows = [
          ['目录', cur.dir],
          ['标题', cur.title],
          ['类型', cur.subject_type || '—'],
          ['主网格', cur.glb_main ? `${cur.glb_main.file}（${bytes(cur.glb_main.bytes)}）` : '无'],
          ['分解网格', cur.glb_exploded ? cur.glb_exploded.file : '无'],
          ['文件数', String(cur.files || 0)],
        ];
        const parts = (cur.parts || []).slice(0, 24);
        box.innerHTML = `<ul class="kv kv--tight" style="padding:0 12px">${rows.map(([k, v]) => `<li><span>${esc(k)}</span><b>${esc(v == null ? '—' : v)}</b></li>`).join('')}</ul>
          ${parts.length ? `<div class="asset-parts">${parts.map((p) => `<span class="asset-part">${esc(p.label || p.id || '')}</span>`).join('')}</div>` : ''}
          ${(cur.parts || []).length > parts.length ? `<p class="asset-note">还有 ${(cur.parts || []).length - parts.length} 个部件未展开</p>` : ''}
          <p class="asset-note">meshes.js：${cur.meshes_js ? esc(cur.meshes_js) : '无'} · step_validate：${cur.step_validate ? esc(cur.step_validate) : '无'} · selfcheck：${cur.selfcheck ? esc(cur.selfcheck) : '无'}</p>`;
      }
      if (files) {
        files.innerHTML = glbs.length
          ? glbs.map((g) => `<li><svg class="ico ico--xs"><use href="#i-file"></use></svg><div><b>${esc(g.file)}</b><span>${esc(g.path)} · ${bytes(g.bytes)}</span></div></li>`).join('')
          : `<li><span>没有 GLB；验证台会退回 meshes.js 或几何基元</span></li>`;
      }
      if (pane) {
        const current = localStorage.getItem('yuheng.asset') || (S.asset && S.asset.name) || '';
        const on = current === cur.name;
        pane.innerHTML = `<div style="padding:12px;display:flex;flex-direction:column;gap:9px">
          <div class="mono-label">当前选中</div>
          <b style="font-size:13px">${esc(cur.title || cur.name)}</b>
          <div class="mono-label" style="color:var(--text-3);word-break:break-all">${esc(cur.dir || '')}</div>
          <button class="btn${on ? '' : ' btn--primary'}" type="button" id="assetUse"${on ? ' disabled' : ''}>${on ? '已是当前资产' : '放到验证台'}</button>
          <p class="mono-label" style="color:var(--text-3);line-height:1.7">「放到验证台」会把它记成当前资产；验证台按同一套 asset.get 读取，前端不拼目录。</p>
        </div>`;
      }
    }

    function setCurrent() {
      if (!cur) return;
      localStorage.setItem('yuheng.asset', cur.name);
      S.asset = cur;
      render();
      renderDetail();
      toast(`已选择资产：${cur.title || cur.name}`, 'ok');
      switchView('bench');
    }

    return { activate, reload, select };
  })();

  /* ------------------------------ 实验室 ------------------------------ */
  const Lab = (function () {
    const G = 9.80665;
    let bound = false;
    let running = false;
    let last = null;
    const state = { mass_kg: 2, thrust_factor: 1, drop_height_m: 8, wind_ms: 0, gust_ms: 14, impact_speed_ms: 8 };
    const SPEC = {
      drop: [
        ['mass_kg', '质量', 'kg', 0.2, 20, 0.1],
        ['drop_height_m', '投放高度', 'm', 0.5, 30, 0.5],
        ['wind_ms', '侧风', 'm/s', 0, 20, 0.5],
      ],
      impact: [
        ['mass_kg', '质量', 'kg', 0.2, 20, 0.1],
        ['drop_height_m', '离地高度', 'm', 0.1, 5, 0.1],
        ['impact_speed_ms', '触地速度', 'm/s', 1, 30, 0.5],
      ],
      hover: [
        ['mass_kg', '质量', 'kg', 0.2, 20, 0.1],
        ['thrust_factor', '推力系数', '×mg', 0.6, 1.6, 0.02],
        ['wind_ms', '侧风', 'm/s', 0, 20, 0.5],
      ],
      gust: [
        ['mass_kg', '质量', 'kg', 0.2, 20, 0.1],
        ['thrust_factor', '推力系数', '×mg', 0.6, 1.6, 0.02],
        ['wind_ms', '基础风', 'm/s', 0, 20, 0.5],
        ['gust_ms', '阵风峰值', 'm/s', 0, 30, 0.5],
      ],
    };

    function activate() {
      if (!bound) { bound = true; bind(); }
      renderParams();
      if (last) draw();
      try { Lab3.activate(); } catch (e) { /* 画像列表拿不到不影响刚体实验 */ }
    }

    function bind() {
      $('labScenario').addEventListener('change', renderParams);
      $('labRun').addEventListener('click', () => run());
      $('labMetric').addEventListener('change', draw);
      $('labSave').addEventListener('click', () => save());
      $('labFea').addEventListener('click', () => Lab2.fea());
      $('labRework').addEventListener('click', () => Lab2.rework());
    }

    function fmt(v) {
      if (!Number.isFinite(v)) return '—';
      return Number.isInteger(v) ? String(v) : String(+v.toFixed(2));
    }

    function renderParams() {
      const box = $('labParams');
      if (!box) return;
      const list = SPEC[$('labScenario').value] || SPEC.drop;
      box.innerHTML = list.map(([key, label, unit, min, max, step]) => `
        <div class="lab-param">
          <div class="lab-param__row"><span>${esc(label)}</span><b data-val="${key}">${fmt(state[key])} ${esc(unit)}</b></div>
          <input type="range" data-k="${key}" min="${min}" max="${max}" step="${step}" value="${state[key]}">
        </div>`).join('');
      box.querySelectorAll('input[type=range]').forEach((inp) => {
        inp.addEventListener('input', () => {
          const k = inp.dataset.k;
          const val = parseFloat(inp.value);
          state[k] = val;
          const unit = (list.find((x) => x[0] === k) || [])[2] || '';
          const out = box.querySelector(`[data-val="${k}"]`);
          if (out) out.textContent = `${fmt(val)} ${unit}`;
        });
      });
    }

    function payload() {
      const sc = $('labScenario').value;
      const p = { mass_kg: state.mass_kg };
      if (sc === 'drop' || sc === 'impact') p.drop_height_m = state.drop_height_m;
      if (sc === 'impact') p.impact_speed_ms = state.impact_speed_ms;
      if (sc === 'drop' || sc === 'hover' || sc === 'gust') p.wind_ms = state.wind_ms;
      if (sc === 'gust') p.gust_ms = state.gust_ms;
      if (sc === 'hover' || sc === 'gust') p.thrust_n = +(state.mass_kg * G * state.thrust_factor).toFixed(1);
      return p;
    }

    async function run() {
      if (running) return;
      if (!S.asset || !S.asset.name) { toast('先在资产库选一个资产', 'bad'); return; }
      const btn = $('labRun');
      const v = $('labVerdict');
      running = true;
      btn.disabled = true;
      btn.textContent = '求解中';
      if (v) { v.className = 'lab-verdict'; v.textContent = '求解中…'; }
      try {
        last = await api.post('/lab/run', {
          asset: S.asset.name,
          case: 'ui',
          scenario: $('labScenario').value,
          params: JSON.stringify(payload()),
          save_case: 'true',
        });
        renderResult();
        toast(last.pass ? '实验合格' : `不合格：${(last.violations || []).length} 条判据超出`, last.pass ? 'ok' : 'bad');
      } catch (e) {
        showError(e, '运行实验');
      } finally {
        running = false;
        btn.disabled = false;
        btn.textContent = '运行';
      }
    }

    function renderResult() {
      if (!last) return;
      const s = last.summary || {};
      const v = $('labVerdict');
      if (v) {
        v.className = 'lab-verdict ' + (last.pass ? 'is-pass' : 'is-fail');
        v.textContent = `${last.pass ? '合格' : '不合格'} · ${last.scenario} · ${last.solver} · 超限 ${(last.violations || []).length} 条`;
      }
      const sum = $('labSummary');
      if (sum) {
        sum.innerHTML = [
          ['峰值过载', `${fmt(s.peak_accel_g)} g`],
          ['峰值接触力', `${fmt(s.peak_contact_force_n)} N`],
          ['地面侵入', `${fmt(s.max_penetration_m)} m`],
          ['水平漂移', `${fmt(s.horizontal_drift_m)} m`],
          ['触地时刻', s.touchdown_s >= 0 ? `${fmt(s.touchdown_s)} s` : '未触地'],
          ['质量', `${fmt(s.mass_kg)} kg`],
        ].map(([k, val]) => `<li><span>${esc(k)}</span><b>${esc(val)}</b></li>`).join('');
      }
      const checks = $('labChecks');
      if (checks) {
        checks.innerHTML = (last.criteria || []).map((c) => `
          <li><div><b style="color:${c.pass ? '#3ad17a' : '#ff6b63'}">${c.pass ? '✓' : '✕'} ${esc(c.label || c.key)}</b><span>${esc(c.op)} ${fmt(c.limit)}${esc(c.unit || '')} · 实际 ${fmt(c.actual)}${esc(c.unit || '')}</span></div></li>`).join('');
      }
      const name = $('labCaseName');
      if (name) name.textContent = `case: ${last.case || 'ui'} · ${fmt(s.mass_kg)} kg`;
      draw();
    }

    function draw() {
      const cv = $('labChart');
      if (!cv || !last) return;
      const arr = (last.series && last.series[$('labMetric').value]) || [];
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const w = cv.clientWidth || 260;
      const h = cv.clientHeight || 110;
      cv.width = Math.round(w * dpr);
      cv.height = Math.round(h * dpr);
      const g = cv.getContext('2d');
      g.setTransform(dpr, 0, 0, dpr, 0, 0);
      g.clearRect(0, 0, w, h);
      g.strokeStyle = 'rgba(255,255,255,.07)';
      g.lineWidth = 1;
      for (let i = 0; i <= 3; i += 1) {
        const y = 8 + i * (h - 16) / 3;
        g.beginPath();
        g.moveTo(6, y);
        g.lineTo(w - 6, y);
        g.stroke();
      }
      if (!arr.length) return;
      let min = Infinity;
      let max = -Infinity;
      arr.forEach((v) => { if (v < min) min = v; if (v > max) max = v; });
      const span = max - min || 1;
      g.strokeStyle = '#ff3b30';
      g.lineWidth = 1.6;
      g.beginPath();
      arr.forEach((v, i) => {
        const x = 6 + i * (w - 12) / Math.max(1, arr.length - 1);
        const y = 8 + (1 - (v - min) / span) * (h - 16);
        if (i) g.lineTo(x, y); else g.moveTo(x, y);
      });
      g.stroke();
      g.fillStyle = 'rgba(255,255,255,.45)';
      g.font = '9px monospace';
      g.fillText(max.toFixed(2), 8, 13);
      g.fillText(min.toFixed(2), 8, h - 5);
    }

    async function save() {
      if (!S.asset || !S.asset.name) { toast('先在资产库选一个资产', 'bad'); return; }
      const criteria = (last && last.criteria || []).map((c) => ({ key: c.key, op: c.op, value: c.limit }));
      const body = {
        asset: S.asset.name,
        case: 'ui',
        case_json: JSON.stringify({
          scenario: $('labScenario').value,
          params: payload(),
          criteria,
        }),
      };
      try {
        const r = await api.post('/lab/case', body);
        toast(`工况已存：${r.file}`, 'ok');
      } catch (e) { showError(e, '保存工况'); }
    }

    return { activate, run };
  })();

  /* ---------------------- 连续体（FEA）+ 自动返工 ---------------------- */
  const Lab2 = (function () {
    let feaResult = null;

    function fmt(v) {
      if (!Number.isFinite(v)) return '—';
      return Number.isInteger(v) ? String(v) : String(+v.toFixed(3));
    }

    function setVerdict(el, pass, text) {
      if (!el) return;
      el.className = 'lab-verdict ' + (pass ? 'is-pass' : 'is-fail');
      el.textContent = text;
    }

    async function fea() {
      if (!S.asset || !S.asset.name) { toast('先在资产库选一个资产', 'bad'); return; }
      const btn = $('labFea');
      const v = $('labFeaVerdict');
      btn.disabled = true;
      btn.textContent = '求解中';
      if (v) { v.className = 'lab-verdict'; v.textContent = '有限元求解中…（网格 + 静力 + 模态 + 热）'; }
      try {
        feaResult = await api.post('/lab/fea', {
          asset: S.asset.name,
          material: 'aluminum6061',
          cells: '8',
          accel_g: '150',
          power_w: '30',
        });
        renderFea();
        toast(feaResult.pass ? 'FEA 合格' : `FEA 不合格：${(feaResult.violations || []).length} 条超限`, feaResult.pass ? 'ok' : 'bad');
      } catch (e) {
        showError(e, '有限元');
      } finally {
        btn.disabled = false;
        btn.textContent = '应力/模态';
      }
    }

    function renderFea() {
      const r = feaResult;
      if (!r) return;
      const s = r.summary || {};
      setVerdict($('labFeaVerdict'), r.pass,
        `${r.pass ? '合格' : '不合格'} · ${r.solver} · 网格 ${(r.grid && r.grid.cells) || '?'} 单元 · 超限 ${(r.violations || []).length} 条`);
      const sum = $('labFeaSummary');
      if (sum) {
        const f = (x, d = 2) => (Number.isFinite(x) ? String(+x.toFixed(d)) : '—');
        sum.innerHTML = [
          ['最大应力', `${f(s.max_stress_mpa, 3)} MPa`],
          ['安全系数', f(s.safety_factor, 1)],
          ['最大变形', `${f(s.max_defl_mm, 3)} mm`],
          ['一阶频率', `${f(s.first_freq_hz, 1)} Hz`],
          ['最高温度', `${f(s.max_temp_c, 1)} ℃`],
          ['网格偏差', `${f(s.mesh_delta_pct, 1)} %`],
        ].map(([k, val]) => `<li><span>${esc(k)}</span><b>${esc(val)}</b></li>`).join('');
      }
      drawCloud();
    }

    /* 中心截面 von Mises 云图（voxel 网格直接铺格子） */
    function drawCloud() {
      const cv = $('labCloud');
      if (!cv || !feaResult || !feaResult.cloud) return;
      const c = feaResult.cloud;
      const nx = c.nx, ny = c.ny, nz = c.nz;
      const vm = c.vm_mpa || [];
      if (!nx || !ny || !vm.length) return;
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const w = cv.clientWidth || 260;
      const h = cv.clientHeight || 120;
      cv.width = Math.round(w * dpr);
      cv.height = Math.round(h * dpr);
      const g = cv.getContext('2d');
      g.setTransform(dpr, 0, 0, dpr, 0, 0);
      g.clearRect(0, 0, w, h);
      const k = Math.floor(nz / 2);
      let max = 0;
      vm.forEach((v) => { if (v > max) max = v; });
      if (max <= 0) max = 1;
      const cw = Math.min((w - 78) / nx, (h - 16) / ny);
      const ox = 8, oy = 8;
      for (let iy = 0; iy < ny; iy += 1) {
        for (let ix = 0; ix < nx; ix += 1) {
          const v = vm[(k * ny + iy) * nx + ix] || 0;
          const t = Math.min(1, v / max);
          const r0 = Math.round(40 + 215 * t);
          const g0 = Math.round(120 - 90 * t);
          const b0 = Math.round(220 - 200 * t);
          g.fillStyle = `rgb(${r0},${g0},${b0})`;
          g.fillRect(ox + ix * cw, oy + (ny - 1 - iy) * cw, cw - 0.6, cw - 0.6);
        }
      }
      g.fillStyle = 'rgba(255,255,255,.6)';
      g.font = '9px monospace';
      g.fillText('z 中截面', ox, h - 3);
      g.fillText(`${max.toFixed(3)} MPa`, ox + nx * cw + 8, 14);
      g.fillText('0', ox + nx * cw + 8, h - 5);
    }

    async function rework() {
      if (!S.asset || !S.asset.name) { toast('先在资产库选一个资产', 'bad'); return; }
      const btn = $('labRework');
      const v = $('labFeaVerdict');
      btn.disabled = true;
      btn.textContent = '返工中';
      if (v) { v.className = 'lab-verdict'; v.textContent = '按定强工况逐档试材料与结构…'; }
      try {
        const r = await api.post('/lab/iterate', { asset: S.asset.name, max_attempts: '6', cells: '8' });
        setVerdict(v, r.pass,
          `${r.pass ? '收敛' : '未收敛'} · ${r.attempts} 次尝试 · 最终 ${r.final_material} / 壳 ${r.final_wall_cells} 层 / 缓冲 ${fmt(r.final_contact_time_s)} s · 质量 ${fmt(r.final_mass_kg)} kg（预算 ${fmt(r.mass_budget_kg)}）`);
        const log = $('labReworkLog');
        if (log) {
          log.innerHTML = (r.attempt_log || []).map((a) => `
            <li><div><b style="color:${a.pass ? '#3ad17a' : '#ff6b63'}">${a.pass ? '✓' : '✕'} 第 ${a.attempt} 档 · ${esc(a.material)}</b>
            <span>壳 ${a.wall_cells} 层 · 缓冲 ${fmt(a.contact_time_s)} s · ${fmt(a.mass_kg)} kg · 安全系数 ${fmt(a.safety_factor)} · 过载 ${fmt(a.accel_g)} g</span>
            ${(a.fails || []).length ? `<span style="color:#ff6b63">${esc((a.fails || []).join('；'))}</span>` : ''}</div></li>`).join('');
        }
        toast(r.pass ? '返工收敛' : '到了尝试上限还没收敛', r.pass ? 'ok' : 'bad');
      } catch (e) {
        showError(e, '自动返工');
      } finally {
        btn.disabled = false;
        btn.textContent = '自动返工';
      }
    }

    return { fea, rework };
  })();

  /* ------------------ 环境混合（风 / 雨 / 水 / 热 / 振动） ------------------ */
  const Lab3 = (function () {
    let profiles = [];
    let env = null;
    let result = null;
    let bound = false;
    const TUNABLE = [
      ['wind_ms', '风速上限', 'm/s', 0, 40, 0.5],
      ['rain_mm_h', '雨量', 'mm/h', 0, 60, 1],
      ['ambient_c', '环境温度', '℃', -20, 60, 1],
      ['submerge_m', '浸没深度', 'm', 0, 60, 1],
      ['vib_g', '振动量级', 'g', 0, 6, 0.1],
    ];

    function fmt(v, d = 2) {
      return Number.isFinite(v) ? String(+v.toFixed(d)) : '—';
    }

    function setVerdict(el, pass, text) {
      if (!el) return;
      el.className = 'lab-verdict ' + (pass ? 'is-pass' : 'is-fail');
      el.textContent = text;
    }

    function bind() {
      if ($('labProfile')) $('labProfile').addEventListener('change', async () => {
        await loadEnv(true);
      });
      if ($('labMix')) $('labMix').addEventListener('click', () => runMix());
      if ($('labEnvSave')) $('labEnvSave').addEventListener('click', () => saveEnv());
      if ($('labEvidence')) $('labEvidence').addEventListener('click', () => evidence());
      if ($('labMixMetric')) $('labMixMetric').addEventListener('change', drawMix);
    }

    async function activate() {
      if (!bound) { bound = true; bind(); }
      if (!profiles.length) await loadProfiles();
      await loadEnv(false);
    }

    async function loadProfiles() {
      try {
        const d = await api.post('/lab/env', { action: 'list' });
        profiles = d.profiles || [];
        const sel = $('labProfile');
        if (!sel) return;
        sel.innerHTML = profiles
          .map((p) => `<option value="${esc(p.id)}">${esc(p.name)}</option>`)
          .join('');
      } catch (e) {
        profiles = [];
      }
    }

    async function loadEnv(forceProfile) {
      if (!S.asset || !S.asset.name) return;
      const sel = $('labProfile');
      const body = { action: 'get', asset: S.asset.name };
      if (forceProfile && sel && sel.value) body.profile = sel.value;
      try {
        const d = await api.post('/lab/env', body);
        env = d.values || null;
        if (env && sel) sel.value = env.profile || sel.value;
        renderEnv();
      } catch (e) {
        env = null;
        renderEnv();
      }
    }

    function renderEnv() {
      const box = $('labMixEnv');
      if (box) {
        box.innerHTML = env
          ? [
            ['定位', env.name],
            ['跌落高度', `${fmt(env.drop_h)} m`],
            ['风速上限', `${fmt(env.wind_ms)} m/s × ${fmt(env.gust)} 阵风`],
            ['雨 / 浸深', `${fmt(env.rain_mm_h)} mm/h · ${fmt(env.submerge_m)} m`],
            ['温度判据', `${fmt(env.ambient_c)} → ≤ ${fmt(env.temp_limit_c)} ℃`],
            ['振动判据', `${fmt(env.vib_g)} g @ ${fmt(env.vib_hz)} Hz ≤ ${fmt(env.vib_limit_g)} g`],
            ['安全系数', `≥ ${fmt(env.safety)}`],
          ].map(([k, v]) => `<li><span>${esc(k)}</span><b>${esc(v)}</b></li>`).join('')
          : '<li><span>画像</span><b>未选资产</b></li>';
      }
      const pbox = $('labMixParams');
      if (pbox && env) {
        pbox.innerHTML = TUNABLE.map(([k, label, unit, min, max, step]) => `
          <div class="lab-param">
            <div class="lab-param__row"><span>${esc(label)}</span><b data-mval="${k}">${fmt(env[k])} ${esc(unit)}</b></div>
            <input type="range" data-mk="${k}" min="${min}" max="${max}" step="${step}" value="${env[k]}">
          </div>`).join('');
        pbox.querySelectorAll('input[type=range]').forEach((inp) => {
          inp.addEventListener('input', () => {
            const k = inp.dataset.mk;
            env[k] = parseFloat(inp.value);
            const unit = (TUNABLE.find((x) => x[0] === k) || [])[2] || '';
            const out = pbox.querySelector(`[data-mval="${k}"]`);
            if (out) out.textContent = `${fmt(env[k])} ${unit}`;
          });
        });
      }
    }

    async function runMix() {
      if (!S.asset || !S.asset.name) { toast('先在资产库选一个资产', 'bad'); return; }
      const btn = $('labMix');
      const v = $('labMixVerdict');
      btn.disabled = true;
      btn.textContent = '求解中';
      if (v) { v.className = 'lab-verdict'; v.textContent = '风 / 雨 / 水 / 热 / 振动叠加求解中…'; }
      try {
        result = await api.post('/lab/mix', {
          asset: S.asset.name,
          profile: ($('labProfile') || {}).value || '',
          wind_ms: env ? String(env.wind_ms) : '',
          rain_mm_h: env ? String(env.rain_mm_h) : '',
          ambient_c: env ? String(env.ambient_c) : '',
          submerge_m: env ? String(env.submerge_m) : '',
          vib_g: env ? String(env.vib_g) : '',
          cells: '6',
        });
        renderMix();
        toast(result.pass ? '混合条件合格' : `混合条件不合格：${(result.violations || []).length} 条`, result.pass ? 'ok' : 'bad');
      } catch (e) {
        showError(e, '混合条件');
      } finally {
        btn.disabled = false;
        btn.textContent = '混合运行';
      }
    }

    function renderMix() {
      const r = result;
      if (!r) return;
      const s = r.summary || {};
      setVerdict($('labMixVerdict'), r.pass,
        `${r.pass ? '合格' : '不合格'} · ${s.profile_name || s.profile} · ${r.solver} · 超限 ${(r.violations || []).length} 条`);
      const sum = $('labMixSummary');
      if (sum) {
        sum.innerHTML = [
          ['合成过载', `${fmt(s.accel_down_g)} g 向下 / ${fmt(s.accel_x_g)} g 侧向`],
          ['最大应力', `${fmt(s.max_stress_mpa, 3)} MPa`],
          ['安全系数', `${fmt(s.safety_factor, 2)}（材料 ${fmt(s.strength_mpa_t, 1)} MPa）`],
          ['最高温度', `${fmt(s.max_temp_c, 1)} ℃`],
          ['振动放大', `${fmt(s.vib_ampl_g, 2)} g（共振比 ${fmt(s.resonance_ratio, 2)}）`],
          ['屈曲裕度', fmt(s.buckling_margin, 2)],
          ['疲劳寿命', `${fmt(s.fatigue_life_h, 0)} h`],
          ['风 / 水 / 浮力', `${fmt(s.wind_force_n, 2)} N / ${fmt(s.current_force_n, 2)} N / ${fmt(s.buoyancy_n, 2)} N`],
        ].map(([k, val]) => `<li><span>${esc(k)}</span><b>${esc(val)}</b></li>`).join('');
      }
      const box = $('labMixChecks');
      if (box) {
        box.innerHTML = (r.criteria || []).map((c) => `
          <li><div><b style="color:${c.pass ? '#3ad17a' : '#ff6b63'}">${c.pass ? '✓' : '✕'} ${esc(c.label)}</b>
          <span>实际 ${fmt(c.actual, 3)}${esc(c.unit)} · 要求 ${esc(c.op)} ${fmt(c.limit, 3)}${esc(c.unit)}</span></div></li>`).join('');
      }
      drawMix();
    }

    function drawMix() {
      const cv = $('labMixChart');
      if (!cv || !result || !result.series) return;
      const metric = ($('labMixMetric') || {}).value || 'temp';
      const ser = result.series;
      const xs = metric === 'temp' ? (ser.temp || {}).t_s || [] : (ser.wind || {}).v_ms || [];
      const ys = metric === 'temp' ? (ser.temp || {}).temp_c || [] : (ser.wind || {}).stress_mpa || [];
      if (!xs.length || !ys.length) return;
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const w = cv.clientWidth || 260;
      const h = cv.clientHeight || 110;
      cv.width = Math.round(w * dpr);
      cv.height = Math.round(h * dpr);
      const g = cv.getContext('2d');
      g.setTransform(dpr, 0, 0, dpr, 0, 0);
      g.clearRect(0, 0, w, h);
      const padL = 8;
      const padR = 44;
      const padT = 12;
      const padB = 18;
      const x0 = Math.min.apply(null, xs);
      const x1 = Math.max.apply(null, xs);
      const y0 = Math.min.apply(null, ys);
      const y1 = Math.max.apply(null, ys);
      const px = (v) => padL + ((v - x0) / Math.max(x1 - x0, 1e-9)) * (w - padL - padR);
      const py = (v) => padT + (1 - (v - y0) / Math.max(y1 - y0, 1e-9)) * (h - padT - padB);
      g.strokeStyle = 'rgba(255,255,255,.12)';
      g.lineWidth = 1;
      g.beginPath();
      g.moveTo(padL, h - padB);
      g.lineTo(w - padR, h - padB);
      g.stroke();
      g.strokeStyle = metric === 'temp' ? '#56c8ff' : '#ffb45c';
      g.lineWidth = 1.6;
      g.beginPath();
      xs.forEach((v, i) => {
        const X = px(v);
        const Y = py(ys[i]);
        if (i === 0) g.moveTo(X, Y); else g.lineTo(X, Y);
      });
      g.stroke();
      g.fillStyle = 'rgba(255,255,255,.6)';
      g.font = '9px monospace';
      const unit = metric === 'temp' ? '℃' : 'MPa';
      g.fillText(`${metric === 'temp' ? 't' : 'v'} ${fmt(x0, 0)}–${fmt(x1, 0)}`, padL, h - 4);
      g.fillText(`${fmt(y1, 1)} ${unit}`, w - padR + 4, padT + 2);
      g.fillText(`${fmt(y0, 1)}`, w - padR + 4, h - padB);
    }

    async function saveEnv() {
      if (!S.asset || !S.asset.name || !env) { toast('先选资产并选一个画像', 'bad'); return; }
      try {
        const d = await api.post('/lab/env', {
          action: 'save',
          asset: S.asset.name,
          profile: ($('labProfile') || {}).value || env.profile,
          wind_ms: String(env.wind_ms),
          rain_mm_h: String(env.rain_mm_h),
          ambient_c: String(env.ambient_c),
          submerge_m: String(env.submerge_m),
          vib_g: String(env.vib_g),
        });
        if (d.values) env = d.values;
        renderEnv();
        toast('画像已存到这个资产', 'ok');
      } catch (e) {
        showError(e, '存画像');
      }
    }

    async function evidence() {
      if (!S.asset || !S.asset.name) { toast('先在资产库选一个资产', 'bad'); return; }
      const info = $('labEvidenceInfo');
      if (info) info.textContent = '证据链汇总中…';
      try {
        const r = await api.post('/lab/evidence', { asset: S.asset.name });
        const box = $('labEvidenceList');
        if (box) {
          box.innerHTML = (r.items || []).map((it) => {
            const state = !it.present ? '✕ 缺' : (it.pass ? '✓' : '✕');
            const color = !it.present ? '#8a8a93' : (it.pass ? '#3ad17a' : '#ff6b63');
            return `<li><div><b style="color:${color}">${state} ${esc(it.label)}</b>
              <span>${esc(it.file)}</span></div></li>`;
          }).join('');
        }
        if (info) info.textContent = `证据链 ${r.checked}/${r.total} 项就绪 · ${r.pass ? '全部合格' : '有未完成项'}`;
        toast(r.pass ? '证据链完整且合格' : (r.missing || []).length ? `还缺 ${r.missing.length} 项` : '有不合格项', r.pass ? 'ok' : 'bad');
      } catch (e) {
        if (info) info.textContent = '证据链汇总失败';
        showError(e, '证据链');
      }
    }

    return { activate, runMix, evidence };
  })();

  /* --------------------------- 3D（A→C→B 降级） --------------------------- */
  /* three.js r160 本地离线（ESM + addons）；import map 在 index.html。动态 import() 让其保持经典脚本加载。 */
  let THREE = null;
  let threePromise = null;
  function ensureThree() {
    if (window.__YH_THREE__) { THREE = window.__YH_THREE__; return Promise.resolve(THREE); }
    if (!threePromise) {
      threePromise = Promise.all([
        import('three'),
        import('three/addons/loaders/GLTFLoader.js'),
        import('three/addons/controls/OrbitControls.js'),
        import('three/addons/environments/RoomEnvironment.js'),
      ]).then(([core, gl, oc, env]) => {
        THREE = Object.assign({}, core, {
          GLTFLoader: gl.GLTFLoader,
          OrbitControls: oc.OrbitControls,
          RoomEnvironment: env.RoomEnvironment,
        });
        window.__YH_THREE__ = THREE;
        return THREE;
      }).catch((e) => { threePromise = null; throw e; });
    }
    return threePromise;
  }

  const Bench3D = (function () {
    let renderer = null;
    let scene3 = null;
    let camera = null;
    let controls = null;
    let group = null;
    let raf = 0;
    let mode = '';
    let magn = 1;
    let explode = false;
    let spinners = [];
    let basePos = [];
    let disposed = false;
    let usingThree = false;
    let look = { yaw: 0.7, pitch: 0.35, dist: 3.2 };

    /* —— PC-29：PBR 光照 / 工程可视化状态 —— */
    let envRT = null;
    let pmrem = null;
    const lights = { hemi: null, key: null, fill: null, rim: null };
    let ground = null;
    let grid = null;
    let b3theme = 'night';
    let clipPlane = null;
    let clipOn = false;
    let stressOn = false;
    let jointOn = false;
    let labelOn = false;
    let pickOn = false;
    let hotspotMeta = null;
    let hotspotByPart = new Map();
    let advJoint = null;
    let jointData = [];
    let overlayEls = [];
    let raycaster = null;
    let pointer = null;
    let hoverPick = null;
    let meshMeta = new Map();
    let pickables = [];
    let fpsStat = { frames: 0, t0: 0, val: 0 };
    const THEME_FALLBACK = {
      day: { bg2: '#cfd9e8', fog: '#dfe7f3', grid1: '#b6c2d6', grid0: '#d7dfec', key: '#fff7e8', fill: '#bcd6ff', rim: '#ffe2b8', exposure: 1.0, ground: '#edf2fa' },
      night: { bg2: '#070708', fog: '#0a0b0d', grid1: '#2a2d31', grid0: '#17191b', key: '#ffffff', fill: '#7fb2ff', rim: '#ff8f7a', exposure: 1.08, ground: '#0b0c0e' },
      dream: { bg2: '#0d0a1f', fog: '#140d24', grid1: '#6b4b8f', grid0: '#2f2350', key: '#ffe6ff', fill: '#7ae7ff', rim: '#ff7ad9', exposure: 1.16, ground: '#160f2a' },
    };

    function markBtn(id, on) {
      const el = $(id);
      if (el) el.classList.toggle('is-on', !!on);
    }

    function applyTheme(name) {
      b3theme = ['day', 'night', 'dream'].includes(name) ? name : 'night';
      try { localStorage.setItem('yuheng.b3theme', b3theme); } catch (e) { /* ignore */ }
      const stage = $('benchStage');
      if (stage) stage.dataset.b3theme = b3theme;
      $$('#b3Bar [data-b3theme]').forEach((b) => b.classList.toggle('is-on', b.dataset.b3theme === b3theme));
      if (!usingThree || !scene3 || !THREE) return;
      const fb = THEME_FALLBACK[b3theme];
      const tok = (k, d) => {
        try {
          const v = stage ? getComputedStyle(stage).getPropertyValue(k).trim() : '';
          return v || d;
        } catch (e) { return d; }
      };
      const c = (k, d) => new THREE.Color(tok(k, d));
      scene3.background = c('--b3-bg2', fb.bg2);
      scene3.fog = new THREE.Fog(c('--b3-fog', fb.fog).getHex(), 7, 22);
      renderer.toneMappingExposure = parseFloat(tok('--b3-exposure', String(fb.exposure))) || fb.exposure;
      if (lights.key) { lights.key.color.copy(c('--b3-key', fb.key)); lights.key.intensity = b3theme === 'day' ? 2.9 : 2.5; }
      if (lights.fill) { lights.fill.color.copy(c('--b3-fill', fb.fill)); lights.fill.intensity = b3theme === 'day' ? 0.9 : 0.75; }
      if (lights.rim) { lights.rim.color.copy(c('--b3-rim', fb.rim)); lights.rim.intensity = b3theme === 'dream' ? 1.5 : 0.95; }
      if (lights.hemi) {
        lights.hemi.color.copy(c('--b3-key', fb.key));
        lights.hemi.groundColor.copy(c('--b3-bg2', fb.bg2));
        lights.hemi.intensity = b3theme === 'day' ? 0.55 : 0.35;
      }
      if (ground && ground.material) { ground.material.opacity = b3theme === 'day' ? 0.2 : 0.32; }
      if (grid && grid.material) {
        try {
          grid.material.color = c('--b3-grid1', fb.grid1);
          if (grid.material.vertexColors === false) { grid.material.needsUpdate = true; }
        } catch (e) { /* ignore */ }
      }
    }

    let initState = 'idle'; // idle → loading → ready | fallback（避免异步加载 three 期间被 resize 抢先拿到 2D 上下文）
    async function init() {
      const canvas = $('benchCv3d');
      if (!canvas || renderer || usingThree) return;
      if (initState === 'loading') return;
      initState = 'loading';
      try { await ensureThree(); } catch (e) { THREE = null; }
      if (!THREE || !THREE.WebGLRenderer) {
        usingThree = false;
        initState = 'fallback';
        setSource('2D 降级 · three.js 未加载');
        drawFallback2D();
        return;
      }
      try {
        renderer = new THREE.WebGLRenderer({ canvas, antialias: true, alpha: false, powerPreference: 'high-performance' });
        renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
        renderer.toneMapping = THREE.ACESFilmicToneMapping;
        renderer.toneMappingExposure = 1.08;
        if ('outputColorSpace' in renderer && THREE.SRGBColorSpace) renderer.outputColorSpace = THREE.SRGBColorSpace;
        renderer.shadowMap.enabled = true;
        renderer.shadowMap.type = THREE.PCFSoftShadowMap;
        renderer.localClippingEnabled = true;
        scene3 = new THREE.Scene();
        camera = new THREE.PerspectiveCamera(42, 1, 0.01, 100);
        camera.position.set(1.9, 1.5, 2.3);
        controls = THREE.OrbitControls ? new THREE.OrbitControls(camera, renderer.domElement) : null;
        if (controls) {
          controls.enableDamping = true;
          controls.dampingFactor = 0.08;
          controls.minDistance = 0.6;
          controls.maxDistance = 24;
        }
        // PBR 环境光照：PMREM + RoomEnvironment（本地离线，无外部 HDRI 请求）
        try {
          pmrem = new THREE.PMREMGenerator(renderer);
          const room = new THREE.RoomEnvironment();
          envRT = pmrem.fromScene(room, 0.04);
          scene3.environment = envRT.texture;
        } catch (e) { /* 环境贴图失败不影响主光 */ }
        // 主光（投影）/ 补光 / 轮廓光
        lights.hemi = new THREE.HemisphereLight(0xffffff, 0x202028, 0.35);
        scene3.add(lights.hemi);
        lights.key = new THREE.DirectionalLight(0xffffff, 2.5);
        lights.key.position.set(3.5, 6.5, 4.2);
        lights.key.castShadow = true;
        lights.key.shadow.mapSize.set(1024, 1024);
        lights.key.shadow.radius = 4;
        lights.key.shadow.bias = -0.0006;
        if (lights.key.shadow.camera) {
          lights.key.shadow.camera.near = 0.1;
          lights.key.shadow.camera.far = 24;
          lights.key.shadow.camera.left = -4;
          lights.key.shadow.camera.right = 4;
          lights.key.shadow.camera.top = 4;
          lights.key.shadow.camera.bottom = -4;
          lights.key.shadow.camera.updateProjectionMatrix();
        }
        scene3.add(lights.key);
        lights.fill = new THREE.DirectionalLight(0x7fb2ff, 0.75);
        lights.fill.position.set(-4.5, 2.2, -3);
        scene3.add(lights.fill);
        lights.rim = new THREE.DirectionalLight(0xff8f7a, 0.95);
        lights.rim.position.set(-2, 4.5, -5);
        scene3.add(lights.rim);
        // 软阴影接地面
        ground = new THREE.Mesh(new THREE.PlaneGeometry(14, 14), new THREE.ShadowMaterial({ opacity: 0.3 }));
        ground.rotation.x = -Math.PI / 2;
        ground.position.y = -0.9;
        ground.receiveShadow = true;
        scene3.add(ground);
        grid = new THREE.GridHelper(6, 24, 0x2a2d31, 0x17191b);
        grid.position.y = -0.899;
        scene3.add(grid);
        clipPlane = new THREE.Plane(new THREE.Vector3(-1, 0, 0), 0.05);
        raycaster = new THREE.Raycaster();
        pointer = new THREE.Vector2();
        usingThree = true;
        initState = 'ready';
        try { b3theme = localStorage.getItem('yuheng.b3theme') || 'night'; } catch (e) { b3theme = 'night'; }
        applyTheme(b3theme);
        bind3DControls(canvas);
        resize();
        window.addEventListener('resize', resize);
        tick();
      } catch (e) {
        usingThree = false;
        initState = 'fallback';
        setSource('2D 降级 · WebGL 初始化失败');
        drawFallback2D();
      }
    }

    function resize() {
      const canvas = $('benchCv3d');
      if (!canvas) return;
      const w = canvas.clientWidth || 420;
      const h = canvas.clientHeight || 300;
      if (renderer) {
        renderer.setSize(w, h, false);
        camera.aspect = w / Math.max(1, h);
        camera.updateProjectionMatrix();
      } else if (initState === 'fallback') {
        // 只有确认 three.js/WebGL 不可用后才落 2D 降级；加载中绝不碰 canvas 上下文
        canvas.width = w;
        canvas.height = h;
        drawFallback2D();
      }
    }

    function tick() {
      if (disposed) return;
      raf = requestAnimationFrame(tick);
      const now = performance.now();
      const t = now / 1000;
      spinners.forEach((s) => { s.obj.rotation[s.axis || 'y'] = t * (s.rpm || 0) * Math.PI / 30; });
      if (controls) controls.update();
      if (renderer && scene3 && camera) renderer.render(scene3, camera);
      fpsStat.frames++;
      if (!fpsStat.t0) fpsStat.t0 = now;
      if (now - fpsStat.t0 >= 500) {
        fpsStat.val = Math.round((fpsStat.frames * 1000) / (now - fpsStat.t0));
        fpsStat.frames = 0;
        fpsStat.t0 = now;
        const el = $('b3Fps');
        if (el) el.textContent = fpsStat.val + ' fps';
      }
      if (overlayEls.length) updateOverlays();
    }

    function clearGroup() {
      overlayEls.forEach((it) => it.el.remove());
      overlayEls = [];
      jointData = [];
      hoverPick = null;
      meshMeta = new Map();
      pickables = [];
      hotspotMeta = null;
      hotspotByPart = new Map();
      advJoint = null;
      const badge = $('b3Badge');
      if (badge) badge.hidden = true;
      if (!group || !scene3) return;
      scene3.remove(group);
      group.traverse((o) => {
        if (o.geometry) o.geometry.dispose();
        if (o.material) {
          if (Array.isArray(o.material)) o.material.forEach((m) => m.dispose());
          else o.material.dispose();
        }
      });
      group = null;
      spinners = [];
      basePos = [];
    }

    function setSource(text) {
      const el = $('benchSrc');
      if (el) el.textContent = text;
    }

    function setLoading(on, text) {
      const el = $('benchLoading');
      if (!el) return;
      el.hidden = !on;
      if (text) el.textContent = text;
    }

    function fit(obj, radius) {
      const box = new THREE.Box3().setFromObject(obj);
      const size = new THREE.Vector3();
      const center = new THREE.Vector3();
      box.getSize(size);
      box.getCenter(center);
      obj.position.sub(center);
      const maxDim = Math.max(size.x, size.y, size.z) || 1;
      const scale = (radius || 2.2) / maxDim;
      obj.scale.setScalar(scale);
      if (camera) {
        camera.position.set(1.9, 1.5, 2.3);
        camera.lookAt(0, 0, 0);
        if (controls) { controls.target.set(0, 0, 0); controls.update(); }
      }
    }

    /* A：整机 GLB（先做 NaN 预检，避免把坏几何交给 Three 刷一屏报错） */
    async function loadUnit() {
      if (!usingThree) { drawFallback2D(); return; }
      clearGroup();
      const main = S.asset && S.asset.glb_main;
      if (!main) {
        setSource('无整机网格 · 分解网格');
        loadStepMeshes();
        return;
      }
      setLoading(true, '加载整机 GLB（' + bytes(main.bytes) + '）…');
      setSource('整机 · GLB 加载中');
      let buf;
      try {
        const res = await fetch('/' + main.path, { cache: 'no-store' });
        if (!res.ok) throw new Error('HTTP ' + res.status);
        buf = await res.arrayBuffer();
      } catch (e) {
        setLoading(false);
        setSource('GLB 读取失败 · 分解网格');
        loadStepMeshes();
        return;
      }
      const chk = scanGlb(buf);
      if (!chk.ok) {
        setLoading(false);
        setSource('GLB 含 NaN · 分解网格');
        const hint = $('benchHint');
        if (hint) hint.textContent = `${main.path} 有 ${chk.bad} / ${chk.total} 个网格的顶点是 NaN，已自动改用分解网格。`;
        loadStepMeshes();
        return;
      }
      const loader = new THREE.GLTFLoader();
      loader.parse(buf, '', (gltf) => {
        setLoading(false);
        mode = 'A';
        group = new THREE.Group();
        scene3.add(group);
        const root = gltf.scene || gltf.scenes[0];
        group.add(root);
        fit(group, 2.4);
        root.traverse((o) => {
          if (!o.isMesh) return;
          basePos.push({ obj: o.parent || o, pos: (o.parent || o).position.clone() });
          if (/桨|prop|rotor|blade/i.test(o.name)) {
            spinners.push({ obj: o, axis: 'y', rpm: (S.physics && S.physics.rotor && S.physics.rotor.rpm_hover) ? S.physics.rotor.rpm_hover / 60 : 1 });
          }
        });
        registerMeshes(root);
        setSource('整机 · GLB · PBR');
        setLoading(false);
        applyExplode();
        refreshAfterLoad();
      }, (err) => {
        setLoading(false);
        setSource('GLB 解析失败 · 分解网格');
        loadStepMeshes();
      });
    }

    /* GLB 顶点 NaN 预检：返回 {ok,total,bad} */
    function scanGlb(buf) {
      try {
        const dv = new DataView(buf);
        if (dv.getUint32(0, true) !== 0x46546c67) return { ok: false, total: 0, bad: 0 };
        let off = 12;
        let json = null;
        let binOff = 0;
        let binLen = 0;
        while (off + 8 <= buf.byteLength) {
          const len = dv.getUint32(off, true);
          const type = dv.getUint32(off + 4, true);
          if (type === 0x4e4f534a) {
            json = JSON.parse(new TextDecoder('utf-8').decode(new Uint8Array(buf, off + 8, len)));
          } else if (type === 0x004e4942) {
            binOff = off + 8;
            binLen = len;
          }
          off += 8 + len;
        }
        if (!json || !binLen) return { ok: false, total: 0, bad: 0 };
        const meshes = json.meshes || [];
        let bad = 0;
        meshes.forEach((m) => {
          let hit = false;
          (m.primitives || []).forEach((p) => {
            const ai = p.attributes && p.attributes.POSITION;
            if (ai == null) return;
            const a = json.accessors[ai];
            if (!a || a.componentType !== 5126) return;
            const bv = json.bufferViews[a.bufferView];
            if (!bv) return;
            const stride = bv.byteStride || 12;
            const base = binOff + (bv.byteOffset || 0) + (a.byteOffset || 0);
            for (let i = 0; i < a.count; i++) {
              for (let k = 0; k < 3; k++) {
                const v = dv.getFloat32(base + i * stride + k * 4, true);
                if (Number.isNaN(v) || !Number.isFinite(v)) { hit = true; return; }
              }
            }
          });
          if (hit) bad++;
        });
        return { ok: bad === 0, total: meshes.length, bad };
      } catch (e) {
        return { ok: false, total: 0, bad: 0 };
      }
    }

    /* C：分解网格（资产包里的 meshes.js 逐件三角网格 + step_validate.json 的装配偏移） */
    function loadScriptOnce(src, flag) {
      return new Promise((resolve, reject) => {
        if (window[flag]) { resolve(); return; }
        const s = document.createElement('script');
        s.src = src;
        s.onload = () => resolve();
        s.onerror = () => reject(new Error('load ' + src));
        document.head.appendChild(s);
      });
    }

    function matchOffset(dims, parts) {
      const key = dims.slice().sort((a, b) => a - b);
      let best = null;
      let bestErr = Infinity;
      parts.forEach((p) => {
        const d = (p.dims_mm || []).slice().sort((a, b) => a - b);
        if (d.length < 3) return;
        let err = 0;
        for (let i = 0; i < 3; i++) err += Math.abs((key[i] || 0) - d[i]) / Math.max(1, d[i]);
        if (err < bestErr) { bestErr = err; best = p; }
      });
      return best && bestErr < 0.08 ? best : null;
    }

    async function loadStepMeshes() {
      if (!usingThree) { drawFallback2D(); return; }
      clearGroup();
      const a = S.asset || {};
      if (!a.meshes_js) { loadScenePrimitives(); return; }
      setLoading(true, '加载分解网格…');
      const gname = a.meshes_global || 'YUHENG_MESHES';
      try { await loadScriptOnce('/' + a.meshes_js, gname); } catch (e) { loadScenePrimitives(); return; }
      const data = window[gname];
      const meshes = (data && data.meshes) || {};
      const names = Object.keys(meshes);
      if (!names.length) { loadScenePrimitives(); return; }
      let parts = [];
      try {
        if (!a.step_validate) throw new Error('no step_validate');
        const res = await fetch('/' + a.step_validate, { cache: 'no-store' });
        const j = await res.json();
        parts = (j.assembly && j.assembly.parts) || [];
      } catch (e) { parts = []; }
      const palette = [0xff6b5e, 0x6fb7ff, 0x9b8cff, 0x64d6a4, 0xffc857, 0x8fa3b3, 0xff9db0, 0x74e0d0];
      group = new THREE.Group();
      group.rotation.x = -Math.PI / 2; // STEP 是 Z-up，Three 是 Y-up
      scene3.add(group);
      let matched = 0;
      let skipped = 0;
      const pending = [];
      names.forEach((n, i) => {
        const m = meshes[n];
        if (!m || !m.p || !m.p.length) return;
        const g = new THREE.BufferGeometry();
        const pos = new Float32Array(m.p.length);
        for (let k = 0; k < m.p.length; k++) pos[k] = m.p[k] / 1000;
        g.setAttribute('position', new THREE.BufferAttribute(pos, 3));
        if (m.i && m.i.length) g.setIndex(new THREE.BufferAttribute(new Uint32Array(m.i), 1));
        g.computeVertexNormals();
        const mat = new THREE.MeshStandardMaterial({
          color: palette[i % palette.length], metalness: 0.22, roughness: 0.6, side: THREE.DoubleSide,
        });
        const mesh = new THREE.Mesh(g, mat);
        mesh.name = n;
        const bb = m.bb || null;
        let dims;
        if (Array.isArray(bb) && bb.length >= 2 && Array.isArray(bb[0])) {
          dims = [bb[1][0] - bb[0][0], bb[1][1] - bb[0][1], bb[1][2] - bb[0][2]];
        } else {
          dims = boxDims(m.p);
        }
        const hit = matchOffset(dims, parts);
        if (hit) {
          const o = hit.offset_mm || [0, 0, 0];
          mesh.position.set(o[0] / 1000, o[1] / 1000, o[2] / 1000);
          matched++;
        } else {
          skipped++;
        }
        pending.push({ mesh, hit: !!hit });
      });
      // 装配偏移只覆盖工程件；未匹配的外观打印壳不参与装配显示，避免堆在原点遮住整机
      pending.forEach((p) => {
        if (p.hit || matched === 0) group.add(p.mesh);
      });
      if (!group.children.length) { loadScenePrimitives(); return; }
      fit(group, 2.4);
      group.children.forEach((o) => basePos.push({ obj: o, pos: o.position.clone() }));
      registerMeshes(group);
      mode = 'C';
      setSource('整机 · 分解网格');
      const hint = $('benchHint');
      if (hint) {
        hint.textContent = `来源：${a.meshes_js} 逐件三角网格` +
          (a.step_validate ? ` · 装配偏移取自 ${a.step_validate}（${matched} 件装配` +
            (skipped ? `，${skipped} 件外观打印壳不参与显示` : '') + '）' : `（无 step_validate，${matched} 件按原位摆放）`);
      }
      setLoading(false);
      applyExplode();
      refreshAfterLoad();
    }

    function boxDims(pos) {
      const min = [Infinity, Infinity, Infinity];
      const max = [-Infinity, -Infinity, -Infinity];
      for (let i = 0; i < pos.length; i += 3) {
        for (let k = 0; k < 3; k++) {
          if (pos[i + k] < min[k]) min[k] = pos[i + k];
          if (pos[i + k] > max[k]) max[k] = pos[i + k];
        }
      }
      return [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    }

    /* B：bench.scene 几何基元 */
    function loadScenePrimitives() {
      if (!usingThree) { drawFallback2D(); return; }
      clearGroup();
      const list = arguments.length ? arguments[0] : ((S.scene && S.scene.scenes) || []);
      group = new THREE.Group();
      scene3.add(group);
      let any = false;
      list.forEach((sc) => {
        (sc.nodes || []).forEach((n) => {
          const obj = primitiveObject(n);
          if (!obj) return;
          const p = (n.transform && n.transform.pos) || [0, 0, 0];
          obj.position.set(p[0] / 100, p[1] / 100, p[2] / 100);
          obj.name = n.id || '';
          group.add(obj);
          any = true;
          if (sc.motion && sc.motion.node === n.id) {
            spinners.push({ obj, axis: sc.motion.axis || 'y', rpm: sc.motion.rpm || 0 });
          }
        });
      });
      if (!any) {
        setSource('无几何可画');
        setLoading(false);
        return;
      }
      fit(group, 1.6);
      registerMeshes(group);
      mode = 'B';
      setSource('案例 · 几何基元');
      setLoading(false);
      refreshAfterLoad();
    }

    function primitiveObject(n) {
      const col = (n.material && n.material.base_color) || '#8fa3b3';
      const mat = new THREE.MeshStandardMaterial({
        color: new THREE.Color(col),
        metalness: (n.material && n.material.metallic) || 0.2,
        roughness: (n.material && n.material.roughness) || 0.55,
        side: THREE.DoubleSide,
      });
      const type = String(n.primitive || '').toLowerCase();
      if (type === 'blade_set' || type === 'rotor_set') {
        const g = new THREE.Group();
        const r = (n.radius_mm || 100) / 1000;
        const blades = n.blades || 2;
        const chord = Math.max(0.008, r * 0.11);
        const pitch = (n.pitch_mm || 0) / 1000;
        const twist = pitch ? Math.atan2(pitch, 2 * Math.PI * r) : 0;
        for (let i = 0; i < blades; i++) {
          const blade = new THREE.Mesh(new THREE.BoxGeometry(r, 0.005, chord), mat);
          blade.position.set(r / 2, 0, 0);
          blade.rotation.x = twist;
          const holder = new THREE.Group();
          holder.add(blade);
          holder.rotation.y = (Math.PI * 2 * i) / blades;
          g.add(holder);
        }
        return g;
      }
      const r = (n.radius_mm || 40) / 1000;
      const h = (n.height_mm || 20) / 1000;
      let geo;
      if (type === 'cylinder' || type === 'disk' || type === 'hub' || type === 'shaft') {
        geo = new THREE.CylinderGeometry(r, r, h, 32);
      } else if (type === 'sphere') {
        geo = new THREE.SphereGeometry(r, 24, 16);
      } else if (type === 'box') {
        const s = n.size_mm || [80, 20, 80];
        geo = new THREE.BoxGeometry(s[0] / 1000, s[1] / 1000, s[2] / 1000);
      } else if (type === 'blade' || type === 'plate' || type === 'prop') {
        const L = (n.length_mm || (n.radius_mm || 100) * 2) / 1000;
        geo = new THREE.BoxGeometry(L, Math.max(0.004, h), (n.chord_mm || 20) / 1000);
      } else if (type === 'torus' || type === 'ring') {
        geo = new THREE.TorusGeometry(r, Math.max(0.004, h / 2), 12, 40);
      } else {
        geo = new THREE.BoxGeometry(r * 2, Math.max(0.01, h), r * 2);
      }
      return new THREE.Mesh(geo, mat);
    }

    function applyExplode() {
      const f = explode ? 1.85 : 1;
      basePos.forEach((b) => {
        if (!b.obj || !b.pos) return;
        b.obj.position.set(b.pos.x * f, b.pos.y * f, b.pos.z * f);
      });
      if (labelOn || jointOn) rebuildOverlays();
    }

    function toggleExplode() {
      explode = !explode;
      applyExplode();
      const btn = $('benchExplode');
      if (btn) btn.classList.toggle('is-on', explode);
      toast(explode ? '已分解' : '已合拢', 'ok');
    }

    function reset() {
      explode = false;
      applyExplode();
      if (controls) { controls.reset(); controls.target.set(0, 0, 0); controls.update(); }
      if (camera) { camera.position.set(1.9, 1.5, 2.3); camera.lookAt(0, 0, 0); }
      if (!usingThree) drawFallback2D();
    }

    /* 无 three 时的 2D 投影：仍然只用 daemon 返回的真实几何参数 */
    function drawFallback2D() {
      const cv = $('benchCv3d');
      if (!cv) return;
      const ctx = cv.getContext('2d');
      if (!ctx) return;
      const w = cv.clientWidth || 420;
      const h = cv.clientHeight || 300;
      cv.width = w;
      cv.height = h;
      ctx.clearRect(0, 0, w, h);
      const scenes = (S.scene && S.scene.scenes) || [];
      const nodes = scenes[0] && scenes[0].nodes ? scenes[0].nodes : [];
      ctx.save();
      ctx.translate(w / 2, h / 2);
      if (!nodes.length) {
        ctx.fillStyle = '#645F5D';
        ctx.font = '12px ui-monospace, monospace';
        ctx.fillText('无几何数据（daemon 未连接或未返回场景）', -150, 0);
        ctx.restore();
        return;
      }
      ctx.strokeStyle = 'rgba(255,59,48,.55)';
      nodes.forEach((n) => {
        const p = (n.transform && n.transform.pos) || [0, 0, 0];
        const x = p[0] * magn;
        const y = -p[1] * magn;
        const r = (n.radius_mm || 20) * magn;
        ctx.beginPath();
        ctx.ellipse(x, y, r, Math.max(2, (n.height_mm || 8) * magn), 0, 0, Math.PI * 2);
        ctx.stroke();
        ctx.fillStyle = '#9A9492';
        ctx.font = '10px ui-monospace, monospace';
        ctx.fillText(n.id || '', x + r + 4, y);
      });
      ctx.restore();
      ctx.fillStyle = '#645F5D';
      ctx.font = '11px ui-monospace, monospace';
      ctx.fillText('three.js 未加载 · 2D 投影（真实几何参数）', 12, h - 12);
    }

    /* ====================== PC-29：工程可视化 ====================== */

    function ensurePbrMaterial(o) {
      if (!o.material) {
        o.material = new THREE.MeshStandardMaterial({ color: 0x9aa4ad, metalness: 0.25, roughness: 0.55 });
      }
      const mats = Array.isArray(o.material) ? o.material : [o.material];
      mats.forEach((m) => {
        if (!m) return;
        if (!m.isMeshStandardMaterial) {
          // Phong / Lambert / Basic → MeshStandardMaterial（保留颜色与贴图）
          const std = new THREE.MeshStandardMaterial({
            color: m.color ? m.color.clone() : new THREE.Color(0x9aa4ad),
            map: m.map || null,
            normalMap: m.normalMap || null,
            metalness: 0.2,
            roughness: 0.58,
            side: THREE.DoubleSide,
          });
          if (m.name) std.name = m.name;
          o.material = std;
          try { m.dispose(); } catch (e) { /* ignore */ }
        } else {
          m.side = THREE.DoubleSide;
          m.envMapIntensity = 0.9;
          if (m.metalness == null) m.metalness = 0.25;
          if (m.roughness == null) m.roughness = 0.55;
        }
      });
      const mats2 = Array.isArray(o.material) ? o.material : [o.material];
      mats2.forEach((m) => {
        if (!m || !('clippingPlanes' in m)) return;
        m.clippingPlanes = clipOn && clipPlane ? [clipPlane] : null;
        m.clipShadows = true;
        m.needsUpdate = true;
      });
    }

    /** 每加载/切换一次模型调用：统一 PBR 材质、阴影、可选拾取与元数据。 */
    function registerMeshes(root) {
      if (!usingThree || !root) return;
      root.traverse((o) => {
        if (!o.isMesh) return;
        ensurePbrMaterial(o);
        o.castShadow = true;
        o.receiveShadow = true;
        if (!meshMeta.has(o)) {
          const pid = (o.userData && o.userData.partId) || o.name || (o.parent && o.parent.name) || '';
          const m0 = Array.isArray(o.material) ? o.material[0] : o.material;
          meshMeta.set(o, {
            partId: pid,
            baseColor: m0 && m0.color ? m0.color.clone() : new THREE.Color(0xffffff),
            baseEmissive: m0 && m0.emissive ? m0.emissive.clone() : new THREE.Color(0x000000),
            baseEmissiveIntensity: m0 ? (m0.emissiveIntensity || 1) : 1,
          });
          pickables.push(o);
        }
      });
    }

    function bind3DControls(canvas) {
      if (window.__yhB3Bound) return;
      window.__yhB3Bound = true;
      $$('#b3Bar [data-b3theme]').forEach((b) => b.addEventListener('click', () => applyTheme(b.dataset.b3theme)));
      const on = (id, fn) => { const el = $(id); if (el) el.addEventListener('click', fn); };
      on('b3Pick', () => {
        pickOn = !pickOn;
        markBtn('b3Pick', pickOn);
        if (!pickOn) highlight(null);
        toast(pickOn ? '点击模型中的零件查看名称 / 应力 / 包围盒' : '已关闭零件高亮', 'ok');
      });
      on('b3Clip', toggleClip);
      on('b3Stress', toggleStress);
      on('b3Joint', toggleJoints);
      on('b3Label', toggleLabels);
      canvas.addEventListener('click', onCanvasClick);
    }

    /* —— 应力云图（数据只来自资产包 analysis/hotspots.json，不新造结论） —— */
    const HS_COLORS = { green: 0x3ed598, yellow: 0xffd166, amber: 0xffa827, red: 0xff5a4f };
    const KEY_ALIAS = [
      [/body|机身/i, /机身/],
      [/battery|电池/i, /电池/],
      [/arm|机臂/i, /机臂/],
      [/leg|脚|腿/i, /脚|腿|起落/],
      [/gimbal|云台/i, /云台/],
      [/pcb|board|板/i, /板|电路/],
      [/prop|桨/i, /桨/],
      [/motor|电机/i, /电机/],
    ];

    async function ensureHotspots() {
      if (hotspotMeta) return true;
      const rel = S.asset && S.asset.hotspots;
      if (!rel) return false;
      try {
        const res = await fetch('/' + rel, { cache: 'no-store' });
        const j = await res.json();
        const list = (j && j.hotspots) || [];
        if (!list.length) return false;
        hotspotMeta = j;
        hotspotByPart = new Map();
        list.forEach((h) => hotspotByPart.set(String(h.part_id || '').toUpperCase(), h));
        return true;
      } catch (e) { return false; }
    }

    function hsColor(name) {
      return HS_COLORS[name] != null ? HS_COLORS[name] : 0x8fa3b3;
    }

    function findHotspot(name) {
      if (!name || !hotspotByPart.size) return null;
      const n = String(name).toUpperCase();
      if (hotspotByPart.has(n)) return hotspotByPart.get(n);
      const keys = Array.from(hotspotByPart.keys()).sort((a, b) => b.length - a.length);
      for (const k of keys) {
        if (k && (n === k || n.startsWith(k + '_') || n.startsWith(k + '.') || n.includes(k))) return hotspotByPart.get(k);
      }
      for (const [re, labelRe] of KEY_ALIAS) {
        if (re.test(name)) {
          for (const h of hotspotByPart.values()) {
            if (labelRe.test(String(h.label || ''))) return h;
          }
        }
      }
      return null;
    }

    function applyStressColors() {
      if (!usingThree) return;
      let matched = 0;
      pickables.forEach((o) => {
        const meta = meshMeta.get(o);
        if (!meta) return;
        const hs = stressOn ? findHotspot(o.userData.partId || o.name || (o.parent && o.parent.name)) : null;
        if (stressOn && hs) matched++;
        const mats = Array.isArray(o.material) ? o.material : [o.material];
        mats.forEach((m) => {
          if (!m || !m.color) return;
          if (stressOn) m.color.set(hs ? hsColor(hs.color) : 0x4b5560);
          else m.color.copy(meta.baseColor);
          if (m.emissive) { m.emissive.copy(meta.baseEmissive); m.emissiveIntensity = meta.baseEmissiveIntensity; }
          m.needsUpdate = true;
        });
      });
      if (stressOn && hotspotMeta) hotspotMeta._matched = matched;
    }

    async function toggleStress() {
      if (!stressOn) {
        const ok = await ensureHotspots();
        if (!ok) { toast('没有应力云图数据：当前资产缺 analysis/hotspots.json', 'bad'); return; }
      }
      stressOn = !stressOn;
      markBtn('b3Stress', stressOn);
      applyStressColors();
      updateLegend();
      if (stressOn && hotspotMeta && hotspotMeta._matched === 0) {
        toast('已按报告着色，但当前网格命名与部位 id 未匹配（全部显示中性色）', 'bad');
      } else {
        toast(stressOn ? '应力云图：按 hotspots.json 的 danger 分级着色（非逐顶点应力）' : '已关闭应力云图', 'ok');
      }
    }

    /* —— 剖切 / 爆炸 / 关节标记 —— */
    function toggleClip() {
      clipOn = !clipOn;
      markBtn('b3Clip', clipOn);
      if (scene3) {
        scene3.traverse((o) => {
          if (!o.isMesh || !o.material) return;
          const mats = Array.isArray(o.material) ? o.material : [o.material];
          mats.forEach((m) => {
            if (!m || !('clippingPlanes' in m)) return;
            m.clippingPlanes = clipOn && clipPlane ? [clipPlane] : null;
            m.needsUpdate = true;
          });
        });
      }
      if (clipPlane) clipPlane.constant = clipOn ? 0.02 : 999;
      toast(clipOn ? '剖切开启（沿 X 轴切开看内部；再点一次合上）' : '剖切关闭', 'ok');
    }

    async function ensureJoint() {
      if (advJoint) return true;
      const rel = S.asset && S.asset.advanced;
      if (!rel) return false;
      try {
        const res = await fetch('/' + rel, { cache: 'no-store' });
        const j = await res.json();
        const row = ((j && j.rows) || []).find((r) => r.key === 'joint_margin');
        if (!row) return false;
        advJoint = row;
        return true;
      } catch (e) { return false; }
    }

    function rebuildJointMarkers() {
      jointData = [];
      if (!jointOn || !group || !usingThree) return;
      group.updateMatrixWorld(true);
      const anchors = [];
      group.traverse((o) => {
        if (!o.isMesh) return;
        const nm = String(o.name || (o.parent && o.parent.name) || '');
        if (/arm|motor|机臂|电机/i.test(nm)) {
          const c = new THREE.Vector3();
          new THREE.Box3().setFromObject(o).getCenter(c);
          anchors.push(c);
        }
      });
      let n = 8;
      const m = /(\d+)\s*[×xX*]\s*M/i.exec((advJoint && advJoint.note) || '');
      if (m) n = Math.min(24, parseInt(m[1], 10) || 8);
      const box = new THREE.Box3().setFromObject(group);
      const size = new THREE.Vector3(); box.getSize(size);
      const center = new THREE.Vector3(); box.getCenter(center);
      for (let i = 0; i < n; i++) {
        if (anchors[i]) { jointData.push(anchors[i].clone()); continue; }
        const ang = (Math.PI * 2 * i) / n;
        jointData.push(new THREE.Vector3(
          center.x + Math.cos(ang) * size.x * 0.34,
          center.y + size.y * 0.12,
          center.z + Math.sin(ang) * size.z * 0.34
        ));
      }
    }

    async function toggleJoints() {
      if (!jointOn) {
        const ok = await ensureJoint();
        if (!ok) { toast('没有连接强度报告：当前资产缺 lab/advanced.json 的 joint_margin', 'bad'); return; }
      }
      jointOn = !jointOn;
      markBtn('b3Joint', jointOn);
      rebuildJointMarkers();
      rebuildOverlays();
      updateLegend();
      toast(jointOn ? '关节标记：预紧/反力数值取自 lab/advanced.json（位置按机臂/电机件中心示意）' : '已关闭关节标记', 'ok');
    }

    /* —— 零件高亮 + 拾取 —— */
    function highlight(mesh) {
      if (hoverPick && meshMeta.has(hoverPick)) {
        const meta = meshMeta.get(hoverPick);
        const mats = Array.isArray(hoverPick.material) ? hoverPick.material : [hoverPick.material];
        mats.forEach((m) => {
          if (!m) return;
          if (m.color) {
            const hs = stressOn ? findHotspot(hoverPick.userData.partId || hoverPick.name) : null;
            if (stressOn && hs) m.color.set(hsColor(hs.color)); else m.color.copy(meta.baseColor);
          }
          if (m.emissive) { m.emissive.copy(meta.baseEmissive); m.emissiveIntensity = meta.baseEmissiveIntensity; }
        });
      }
      hoverPick = mesh || null;
      const badge = $('b3Badge');
      if (mesh && meshMeta.has(mesh) && badge) {
        const pid = mesh.userData.partId || mesh.name || meshMeta.get(mesh).partId || '零件';
        const hs = findHotspot(pid);
        let lbl = pid;
        let extra = '';
        if (hs) {
          lbl = (hs.label || pid) + '（' + (hs.part_id || pid) + '）';
          extra = ` · σmax ${Number(hs.max_stress_mpa || 0).toFixed(3)} MPa · 裕度 ${Number(hs.safety_factor) >= 999 ? '≥999' : Number(hs.safety_factor).toFixed(1)}` +
            (hs.action ? ' · ' + hs.action : '');
        }
        try {
          const box3 = new THREE.Box3().setFromObject(mesh);
          const sz = new THREE.Vector3(); box3.getSize(sz);
          extra += ` · 包围盒 ${sz.x.toFixed(2)}×${sz.y.toFixed(2)}×${sz.z.toFixed(2)}`;
        } catch (e) { /* ignore */ }
        const mats = Array.isArray(mesh.material) ? mesh.material : [mesh.material];
        mats.forEach((m) => {
          if (!m) return;
          if (!stressOn && m.color) m.color.set(0xffb454);
          if (m.emissive) { m.emissive.set(0x5a3a00); m.emissiveIntensity = 0.85; }
        });
        badge.hidden = false;
        badge.textContent = `选中 ${lbl}${extra}`;
      } else if (badge) {
        badge.hidden = true;
      }
      if (labelOn) updateOverlays();
    }

    function onCanvasClick(e) {
      if (!usingThree || !raycaster || !camera || !pickables.length) return;
      const canvas = $('benchCv3d');
      const r = canvas.getBoundingClientRect();
      pointer.x = ((e.clientX - r.left) / r.width) * 2 - 1;
      pointer.y = -((e.clientY - r.top) / r.height) * 2 + 1;
      raycaster.setFromCamera(pointer, camera);
      const hits = raycaster.intersectObjects(pickables, false);
      if (hits.length) {
        const obj = hits[0].object;
        highlight(obj === hoverPick ? null : obj);
      } else {
        highlight(null);
      }
    }

    /* —— 标注（屏幕空间避让） —— */
    function toggleLabels() {
      labelOn = !labelOn;
      markBtn('b3Label', labelOn);
      rebuildOverlays();
      toast(labelOn ? '标注开启：零件名 + 屏幕空间避让' : '已关闭标注', 'ok');
    }

    function rebuildOverlays() {
      overlayEls.forEach((it) => it.el.remove());
      overlayEls = [];
      if (!usingThree || !group) return;
      const stage = $('benchStage');
      if (!stage) return;
      group.updateMatrixWorld(true);
      if (labelOn) {
        const seen = new Set();
        let count = 0;
        pickables.forEach((o) => {
          if (count >= 18) return;
          const pid = (o.userData && o.userData.partId) || o.name || '';
          if (!pid || seen.has(pid)) return;
          seen.add(pid);
          const hs = findHotspot(pid);
          const label = hs && hs.label ? `${hs.part_id} ${hs.label}` : pid;
          const c = new THREE.Vector3();
          new THREE.Box3().setFromObject(o).getCenter(c);
          const el = document.createElement('div');
          el.className = 'b3-label';
          el.textContent = label;
          stage.appendChild(el);
          overlayEls.push({ el, pos: c, kind: 'label' });
          count++;
        });
      }
      if (jointOn) {
        jointData.forEach((p, i) => {
          const el = document.createElement('div');
          el.className = 'b3-label';
          el.innerHTML = `⚙ 预紧/反力 #${i + 1}<em>${esc(advJoint ? `${advJoint.value}${advJoint.unit || ''}` : '')}</em>`;
          stage.appendChild(el);
          overlayEls.push({ el, pos: p.clone(), kind: 'joint' });
        });
      }
      updateOverlays();
    }

    function updateOverlays() {
      if (!overlayEls.length || !camera || !usingThree) return;
      const stage = $('benchStage');
      if (!stage) return;
      const w = stage.clientWidth || 420;
      const h = stage.clientHeight || 300;
      const v = new THREE.Vector3();
      const items = [];
      overlayEls.forEach((it) => {
        v.copy(it.pos).project(camera);
        const visible = v.z > -1 && v.z < 1;
        if (!visible) { it.el.classList.remove('is-on'); return; }
        items.push({ it, x: (v.x * 0.5 + 0.5) * w, y: (-v.y * 0.5 + 0.5) * h });
      });
      items.sort((a, b) => a.y - b.y);
      const placed = [];
      items.forEach((p) => {
        let y = p.y;
        let moved = 0;
        while (moved < 6 && placed.some((q) => Math.abs(q.x - p.x) < 76 && Math.abs(q.y - y) < 17)) { y += 17; moved++; }
        placed.push({ x: p.x, y });
        p.it.el.style.left = Math.max(36, Math.min(w - 36, p.x)) + 'px';
        p.it.el.style.top = Math.max(14, y) + 'px';
        p.it.el.classList.add('is-on');
      });
    }

    function updateLegend() {
      const box = $('b3Legend');
      if (!box) return;
      const parts = [];
      if (stressOn && hotspotMeta) {
        const list = hotspotMeta.hotspots || [];
        const counts = { green: 0, yellow: 0, amber: 0, red: 0 };
        list.forEach((h) => { if (counts[h.color] != null) counts[h.color]++; });
        parts.push('<b style="color:var(--text)">应力云图 · danger 分级</b>');
        parts.push(`<span><i style="background:#3ed598"></i>绿 安全 (${counts.green})</span>`);
        parts.push(`<span><i style="background:#ffd166"></i>黄 关注 (${counts.yellow})</span>`);
        parts.push(`<span><i style="background:#ffa827"></i>橙 偏薄 (${counts.amber})</span>`);
        parts.push(`<span><i style="background:#ff5a4f"></i>红 危险 (${counts.red})</span>`);
        const maxS = Math.max(0, ...list.map((h) => Number(h.max_stress_mpa) || 0));
        parts.push(`<span>σmax ${maxS.toFixed(3)} MPa · 映射 ${hotspotMeta._matched != null ? hotspotMeta._matched : '—'} 网格</span>`);
        parts.push('<span>源：analysis/hotspots.json（按件着色示意）</span>');
      }
      if (jointOn && advJoint) {
        parts.push('<b style="color:var(--text)">关节预紧/反力</b>');
        parts.push(`<span>${esc(advJoint.name || '连接强度')} · ${esc(String(advJoint.value))}${esc(advJoint.unit || '')}</span>`);
        parts.push(`<span>${esc(String(advJoint.note || '').slice(0, 52))}</span>`);
        parts.push('<span>源：lab/advanced.json · 位置示意</span>');
      }
      if (!parts.length) { box.hidden = true; box.innerHTML = ''; return; }
      box.hidden = false;
      box.innerHTML = parts.join('');
    }

    function refreshAfterLoad() {
      if (!usingThree) return;
      applyStressColors();
      rebuildJointMarkers();
      rebuildOverlays();
      updateLegend();
    }

    return {
      init, resize, loadUnit, loadScene: loadScenePrimitives, reset, toggleExplode,
      setTheme: applyTheme,
      toggleClip, toggleStress, toggleJoints, toggleLabels,
      get mode() { return mode; },
      get usingThree() { return usingThree; },
    };
  })();

  /* ------------------------------ 源码 ------------------------------ */
  const Code = (function () {
    let activated = false;
    let curPath = '';
    let dirty = false;
    let treeCache = {};

    async function activate() {
      if (!activated) { activated = true; bind(); }
      if (!treeCache['.']) await loadDir('.', $('fileTree'), 0);
      renderNext();
      renderSess();
      loadSandbox();
    }

    async function loadDir(path, box, depth) {
      try {
        const d = await api.tool('fs.list', { path });
        treeCache[path] = d.entries || [];
        renderDir(path, box, depth);
      } catch (e) {
        if (box) box.innerHTML = `<div class="ft-empty">${esc(e.message)}</div>`;
      }
    }

    function renderDir(path, box, depth) {
      const entries = (treeCache[path] || []).slice().sort((a, b) => (b.dir ? 1 : 0) - (a.dir ? 1 : 0) || a.name.localeCompare(b.name));
      const wrap = document.createElement('div');
      wrap.className = 'ft-group';
      entries.forEach((en) => {
        const full = path === '.' ? en.name : path.replace(/\/$/, '') + '/' + en.name;
        const row = document.createElement('div');
        row.className = 'ft-node' + (en.dir ? ' is-dir' : '');
        row.style.paddingLeft = (8 + depth * 12) + 'px';
        row.innerHTML = `${ICON(en.dir ? 'i-layers' : 'i-file', 'ico ico--xs')}<span>${esc(en.name)}</span>`;
        row.dataset.path = full;
        wrap.appendChild(row);
        if (en.dir) {
          const sub = document.createElement('div');
          sub.className = 'ft-sub';
          sub.hidden = true;
          wrap.appendChild(sub);
          row.addEventListener('click', async () => {
            sub.hidden = !sub.hidden;
            row.classList.toggle('is-open', !sub.hidden);
            if (!sub.hidden && !sub.dataset.loaded) {
              sub.dataset.loaded = '1';
              await loadDir(full, sub, depth + 1);
            }
          });
        } else {
          row.addEventListener('click', () => openFile(full, row));
        }
      });
      box.innerHTML = '';
      box.appendChild(wrap);
    }

    async function openFile(path, row) {
      if (dirty) {
        const ok = await confirmGate({
          title: '放弃未保存的修改',
          desc: `当前文件 ${curPath} 有未保存修改，切换会丢失。`,
          okText: '放弃并切换',
        });
        if (!ok) return;
      }
      try {
        const d = await api.tool('fs.read', { path });
        curPath = path;
        dirty = false;
        $('curFileName').textContent = path;
        $('curFileLang').textContent = langOf(path) + (d.truncated ? ' · 已截断' : '');
        $('edInput').value = d.content || '';
        $('edInput').disabled = false;
        $('edSave').disabled = false;
        $('edHint').textContent = `${bytes(d.size)} · ${(d.content || '').split('\n').length} 行${d.truncated ? ' · 只读了前 64KB' : ''}`;
        $$('#fileTree .ft-node').forEach((n) => n.classList.toggle('is-active', n.dataset.path === path));
        updateGutter();
        toast('已打开 ' + path, 'ok');
      } catch (e) { showError(e, '读文件'); }
    }

    function langOf(p) {
      const e = String(p).split('.').pop().toLowerCase();
      return ({
        js: 'javascript', ts: 'typescript', py: 'python', rs: 'rust', json: 'json',
        html: 'html', css: 'css', md: 'markdown', toml: 'toml', yaml: 'yaml', yml: 'yaml',
        csv: 'csv', step: 'step', stl: 'stl', glb: 'glb',
      })[e] || 'text';
    }

    function updateGutter() {
      const ta = $('edInput');
      const g = $('edGutter');
      if (!ta || !g) return;
      const n = ta.value.split('\n').length;
      g.textContent = Array.from({ length: n }, (_, i) => i + 1).join('\n');
      g.scrollTop = ta.scrollTop;
    }

    async function save() {
      if (!curPath) { toast('先选一个文件', 'bad'); return; }
      const content = $('edInput').value;
      const ok = await confirmGate({
        title: '写入文件',
        desc: `将把编辑内容写回 ${curPath}（daemon 会先备份到 runs/agent/backup）。`,
        detail: `${content.length} 字符 · ${content.split('\n').length} 行`,
        okText: '确认写入',
        tool: 'fs.write',
        args: { path: curPath, content },
      });
      if (!ok) return;
      try {
        const r = await api.post('/fs/write', { path: curPath, content });
        dirty = false;
        $('edSave').disabled = true;
        $('edHint').textContent = `已写入 ${bytes(r.bytes)} · ${r.lines} 行${r.changed === false ? ' · 内容未变' : ''}${r.backup ? ' · 备份 ' + r.backup : ''}`;
        toast('已保存 ' + curPath, 'ok');
      } catch (e) { showError(e, '写文件'); }
    }

    function renderNext() {
      const box = $('nextList');
      if (!box) return;
      const entries = (S.gates && S.gates.entries) || [];
      const failed = entries.filter((g) => !g.pass);
      if (!entries.length) { box.innerHTML = `<li class="rail__empty">当前工作区暂无门禁数据；请刷新或切换/新建工作区</li>`; return; }
      if (!failed.length) {
        box.innerHTML = `<li class="rail__empty">全部门禁通过（${entries.length} 道）</li>`;
        return;
      }
      box.innerHTML = failed.map((g) => `
        <li><span class="state state--fail">${esc(g.id)}</span>
          <b>${esc(g.name || '')}</b>
          <em class="mono-label">${(g.violations || []).length} 项违规</em></li>`).join('');
    }

    function renderSess() {
      const box = $('sessList');
      if (!box) return;
      if (!S.sessions.length) { box.innerHTML = `<li class="rail__empty">${esc(sessionEmptyText(S.sessionState))}</li>`; return; }
      box.innerHTML = S.sessions.map((s) => `
        <li data-sess="${esc(s.name)}"><span class="state state--${s.messages ? 'ok' : 'run'}">${s.messages || 0}</span>
          <b>${esc(s.name)}</b><em class="mono-label">${ago(s.updated_at)}</em></li>`).join('');
      box.querySelectorAll('[data-sess]').forEach((li) => li.addEventListener('click', () => Chat.selectSession(li.dataset.sess)));
    }

    function bind() {
      const ta = $('edInput');
      ta.addEventListener('input', () => {
        dirty = true;
        $('edSave').disabled = false;
        $('edHint').textContent = '未保存';
        updateGutter();
      });
      ta.addEventListener('scroll', () => { $('edGutter').scrollTop = ta.scrollTop; });
      ta.addEventListener('keydown', (e) => {
        if (e.key === 'Tab') {
          e.preventDefault();
          const s = ta.selectionStart, en = ta.selectionEnd;
          ta.value = ta.value.slice(0, s) + '  ' + ta.value.slice(en);
          ta.selectionStart = ta.selectionEnd = s + 2;
          dirty = true;
          updateGutter();
        }
      });
      $('edSave').addEventListener('click', save);
      $('edReload').addEventListener('click', () => { if (curPath) openFile(curPath); });
    }

    return { activate };
  })();

  /* ------------------------------ 编排 ------------------------------ */
  const Flow = (function () {
    let activated = false;
    let es = null;
    let selected = null;

    const NODE_W = 104;
    const NODE_H = 62;

    async function activate() {
      if (!activated) { activated = true; bind(); }
      await reload();
    }

    async function reload() {
      const ok = await loadHealth();
      if (!ok) {
        S.gates = null;
        S.chain = null;
        S.tasks = [];
        render();
        return;
      }
      try {
        S.gates = await api.tool('gates.open', {});
      } catch (e) { S.gates = null; }
      try {
        S.chain = await api.route('/chain/state');
      } catch (e) { S.chain = null; }
      try {
        const h = await api.tool('task.history', {});
        S.tasks = (h && h.items) || [];
      } catch (e) { S.tasks = []; }
      render();
      if (S.chain && S.chain.running) startStream();
    }

    function render() {
      const entries = (S.gates && S.gates.entries) || [];
      const board = $('board');
      const edges = $('boardEdges');
      if (!board || !edges) return;
      if (!entries.length) {
        $('boardNodes').innerHTML = `<div class="board-empty">${empty('当前工作区暂无门禁数据', '当前工作区没有可用的 gates 索引（deliverables/<name>/gates）。请点「刷新」重试，或切换/新建工作区；不再自动回退到已删除的演示样件。')}</div>`;
        edges.innerHTML = '';
        return;
      }
      const canvasBox = $('flowCanvas');
      const avail = Math.max(360, (canvasBox ? canvasBox.clientWidth : 900) - 48);
      const cols = Math.max(3, Math.min(7, Math.floor(avail / 132)));
      const pos = entries.map((g, i) => ({
        id: g.id,
        x: 24 + (i % cols) * 132,
        y: 40 + Math.floor(i / cols) * 132,
      }));
      const byId = {};
      pos.forEach((p) => { byId[p.id] = p; });
      const boardW = 24 * 2 + cols * 132;
      const boardH = 40 + Math.ceil(entries.length / cols) * 132;
      board.style.width = boardW + 'px';
      board.style.height = boardH + 'px';
      edges.setAttribute('viewBox', `0 0 ${boardW} ${boardH}`);
      let paths = '';
      for (let i = 0; i < entries.length - 1; i++) {
        const a = byId[entries[i].id];
        const b = byId[entries[i + 1].id];
        if (!a || !b) continue;
        const x1 = a.x + NODE_W;
        const y1 = a.y + NODE_H / 2;
        const x2 = b.x;
        const y2 = b.y + NODE_H / 2;
        const live = S.chain && S.chain.running && entries[i].pass;
        const d = Math.abs(y2 - y1) < 2
          ? `M${x1} ${y1} L${x2} ${y2}`
          : `M${x1} ${y1} C${x1 + 40} ${y1}, ${x2 - 40} ${y2}, ${x2} ${y2}`;
        paths += `<path class="edge${live ? ' edge--live' : ''}" d="${d}"/>`;
      }
      edges.innerHTML = paths;
      $('boardNodes').innerHTML = entries.map((g, i) => {
        const st = g.pass ? 'done' : (g.status === 'skipped' ? 'skip' : 'fail');
        return `<button class="fnode${st === 'done' ? ' is-done' : ''}${st === 'fail' ? ' is-fail' : ''}${selected === g.id ? ' is-selected' : ''}"
          type="button" data-gate="${esc(g.id)}" style="left:${pos[i].x}px;top:${pos[i].y}px;width:${NODE_W}px">
          <span class="fnode__top">${ICON(g.severity === 'hard' ? 'i-zap' : 'i-sliders', 'ico ico--xs')}<span class="fnode__name">${esc(g.id)}</span></span>
          <span class="fnode__sub">${esc(shortName(g.name))}</span>
        </button>`;
      }).join('');
      $$('#boardNodes .fnode').forEach((b) => b.addEventListener('click', () => selectGate(b.dataset.gate)));

      const pass = entries.filter((g) => g.pass).length;
      const clock = $('flowClock');
      if (clock) clock.textContent = `${pass}/${entries.length} 通过${S.chain && S.chain.progress_pct != null ? ' · ' + Math.round(S.chain.progress_pct) + '%' : ''}`;
      const pillEl = $('flowPill');
      if (pillEl) {
        const running = S.chain && S.chain.running;
        pillEl.textContent = running ? '运行中' : (S.chain ? (S.chain.running ? '运行中' : '已就绪') : '无运行记录');
        pillEl.className = 'pill' + (running ? ' pill--live' : '');
      }
      const live = $('navLive');
      if (live) live.hidden = !(S.chain && S.chain.running);
      if (!selected && entries.length) selectGate(entries[0].id);
    }

    function shortName(n) {
      const s = String(n || '');
      return s.length > 14 ? s.slice(0, 14) + '…' : s;
    }

    function selectGate(id) {
      selected = id;
      const g = ((S.gates && S.gates.entries) || []).find((x) => x.id === id);
      $$('#boardNodes .fnode').forEach((b) => b.classList.toggle('is-selected', b.dataset.gate === id));
      if (!g) return;
      $('nodeName').textContent = `${g.id} ${g.name || ''}`;
      $('nodeType').textContent = `${g.severity || ''} · ${g.pass ? 'pass' : g.status || 'fail'}`;
      $('nodeDesc').textContent = g.source ? '来源：' + g.source : '';
      const stats = $('nodeStats');
      if (stats) {
        stats.innerHTML = `
          <div><span class="mono-label">违规</span><b class="mono-num">${(g.violations || []).length}</b></div>
          <div><span class="mono-label">等级</span><b class="mono-num">${esc(g.severity || '—')}</b></div>`;
      }
      const list = $('nodeChecks');
      if (list) {
        list.innerHTML = (g.violations || []).length
          ? g.violations.map((v) => `<li><b>${esc(v.code || '')}</b><em>${esc(v.detail || '')}</em>
              <span class="mono-label">期望：${esc(v.expected || '—')}</span></li>`).join('')
          : `<li class="rail__empty">该门禁没有违规项</li>`;
      }
    }

    function log(line, kind) {
      const box = $('flowLog');
      if (!box) return;
      const li = document.createElement('li');
      li.className = kind ? 'log--' + kind : '';
      li.innerHTML = `<time>${clock(Date.now() / 1000)}</time><span>${esc(line)}</span>`;
      box.appendChild(li);
      box.scrollTop = box.scrollHeight;
    }

    function startStream() {
      closeStream();
      const es2 = new EventSource(api.url('/events?tool=chain.stream'));
      es = es2;
      es2.onmessage = (m) => {
        if (!m.data) return;
        log(m.data);
        const prog = $('flowProgress');
        if (prog) prog.textContent = m.data;
      };
      es2.addEventListener('done', () => {
        log('链路流结束', 'ok');
        closeStream();
        reload().then(() => toast('链路已结束，门禁已刷新', 'ok')).catch(() => {});
      });
      es2.onerror = () => { closeStream(); log('进度流断开', 'bad'); };
    }

    function closeStream() {
      if (es) { es.close(); es = null; }
    }

    async function run() {
      if (S.chain && S.chain.running) { toast('已有链路在跑', 'bad'); return; }
      const ok = await confirmGate({
        title: '运行交付链',
        desc: '将真实执行 chain.run（会写 runs/、output/，可能耗时较久）。进度会流式显示，可随时取消。',
        detail: 'POST /chain/run?confirm=1',
        okText: '开始运行',
      });
      if (!ok) return;
      try {
        $('flowLog').innerHTML = '';
        const r = await api.post('/chain/run', {});
        log('已启动：' + (r.state_dir || ''));
        startStream();
      } catch (e) { showError(e, '启动链路'); }
    }

    async function cancel() {
      const ok = await confirmGate({
        title: '取消链路',
        desc: '会杀掉链路进程树，已写出的中间产物保留。',
        okText: '取消链路',
      });
      if (!ok) return;
      try {
        await api.post('/chain/cancel', {});
        toast('已发出取消', 'ok');
        closeStream();
        reload();
      } catch (e) { showError(e, '取消链路'); }
    }

    function bind() {
      $('runFlow').addEventListener('click', run);
      $('cancelFlow').addEventListener('click', cancel);
      $('flowFit').addEventListener('click', () => {
        $$('#boardNodes .fnode').forEach((n, i) => {
          n.style.animation = 'none';
          void n.offsetWidth;
          n.style.animation = `nodeIn .38s var(--e-arrive) both ${i * 45}ms`;
        });
        toast('已重排', 'ok');
      });
      $('flowReload').addEventListener('click', () => reload().then(() => toast('已刷新门禁', 'ok')).catch((e) => showError(e)));
    }

    return { activate, reload, bind };
  })();

  /* ------------------------------ 运行观测 ------------------------------ */
  const Runs = (function () {
    let activated = false;

    async function activate() {
      if (!activated) { activated = true; bind(); }
      await reload();
    }

    async function reload() {
      const ok = await loadHealth();
      if (!ok) {
        S.gates = null;
        S.tasks = [];
        S.audit = [];
        S.usage = null;
        render();
        return;
      }
      try { S.gates = await api.tool('gates.open', {}); } catch (e) { S.gates = null; }
      try { S.tasks = ((await api.tool('task.history', {})) || {}).items || []; } catch (e) { S.tasks = []; }
      const fa = ($('auditAction') && $('auditAction').value.trim()) || '';
      const fq = ($('auditQ') && $('auditQ').value.trim()) || '';
      const aq = new URLSearchParams({ limit: '50' });
      if (fa) aq.set('action', fa);
      if (fq) aq.set('q', fq);
      try { S.audit = ((await api.route('/audit?' + aq.toString())) || {}).entries || []; } catch (e) { S.audit = []; }
      const cnt = $('runsCount');
      if (cnt) cnt.textContent = S.tasks.length ? `${S.tasks.length} 条` : '—';
      try { S.usage = ((await api.route('/agent/usage')) || {}); } catch (e) { S.usage = null; }
      try { S.project = await api.route('/project'); } catch (e) { /* keep */ }
      render();
    }

    function render() {
      const entries = (S.gates && S.gates.entries) || [];
      const pass = entries.filter((g) => g.pass).length;
      const failed = entries.filter((g) => !g.pass);
      const deliv = S.project || {};
      const kpis = $('kpis');
      if (kpis) {
        kpis.innerHTML = [
          { label: '门禁通过', value: entries.length ? `${pass}/${entries.length}` : '—', sub: entries.length ? `违规 ${entries.reduce((a, g) => a + (g.violations || []).length, 0)} 项` : '无数据', icon: 'i-check' },
          { label: '硬门禁失败', value: entries.length ? String(failed.filter((g) => g.severity === 'hard').length) : '—', sub: failed.length ? failed.map((g) => g.id).join(' ') : '全部通过', icon: 'i-zap' },
          { label: '工具 / 插件', value: S.health ? `${S.health.tool_count}` : '—', sub: S.health ? `${(S.health.plugins || []).length} 个插件` : 'daemon 离线', icon: 'i-terminal' },
          { label: '交付包', value: deliv.deliverable_count != null ? `${deliv.deliverable_pass || 0}/${deliv.deliverable_count}` : '—', sub: deliv.name || '未登记项目', icon: 'i-layers' },
        ].map((k, i) => `
          <div class="kpi glow" style="--i:${i}">
            <div class="kpi__label">${ICON(k.icon, 'ico ico--xs')}<span class="mono-label">${esc(k.label)}</span></div>
            <div class="kpi__value"><span class="kpi__num">${esc(k.value)}</span></div>
            <div class="kpi__foot"><span>${esc(k.sub)}</span></div>
          </div>`).join('');
      }
      renderChart();
      renderTable();
      renderAudit();
    }

    function renderChart() {
      const line = $('chartLine');
      const area = $('chartArea');
      const bars = $('chartBars');
      const axis = $('chartAxis');
      if (!line) return;
      const W = 720, H = 180, pad = 12;
      const items = S.tasks.slice().reverse();
      if (!items.length) {
        line.setAttribute('d', '');
        area.setAttribute('d', '');
        bars.innerHTML = '';
        if (axis) axis.innerHTML = '';
        const emptyBox = $('chartEmpty');
        if (emptyBox) emptyBox.hidden = false;
        return;
      }
      const emptyBox = $('chartEmpty');
      if (emptyBox) emptyBox.hidden = true;
      const max = Math.max.apply(null, items.map((x) => Number(x.duration_s) || 0).concat([1]));
      const nx = (i) => (items.length === 1 ? W / 2 : (i / (items.length - 1)) * W);
      const ny = (v) => H - pad - (v / max) * (H - 44);
      const grid = $('chartGrid');
      if (grid) {
        let g = '';
        for (let i = 1; i <= 3; i++) {
          const y = (H / 4) * i;
          g += `<line x1="0" y1="${y}" x2="${W}" y2="${y}" stroke="rgba(240,235,232,.06)" stroke-dasharray="3 5"/>`;
        }
        grid.innerHTML = g;
      }
      let d = '';
      items.forEach((it, i) => {
        d += (i ? 'L' : 'M') + nx(i).toFixed(1) + ' ' + ny(Number(it.duration_s) || 0).toFixed(1) + ' ';
      });
      line.setAttribute('d', d.trim());
      area.setAttribute('d', d.trim() + ` L ${W} ${H} L 0 ${H} Z`);
      bars.innerHTML = items.map((it, i) => {
        const g = it.gates || {};
        const h = 4 + Math.min(26, (g.pass || 0) * 2);
        return `<rect class="bar" x="${(nx(i) - 3.5).toFixed(1)}" y="${H - h}" width="7" height="${h}" rx="2"
          fill="#FFA827" opacity=".55"><title>${esc(it.mode || '')} ${esc(it.run || '')} 门禁 ${g.pass || 0}/${(g.pass || 0) + (g.fail || 0) + (g.skipped || 0)}</title></rect>`;
      }).join('');
      if (axis) {
        axis.innerHTML = items.map((it) => `<span>${esc(String(it.mode || '—'))} ${num(it.duration_s, 1)}s</span>`).join('');
      }
    }

    function renderTable() {
      const body = $('runsBody');
      if (!body) return;
      if (!S.tasks.length) {
        body.innerHTML = `<tr><td colspan="7" class="table-empty">还没有链路运行记录（在「编排」里运行一次交付链）</td></tr>`;
        return;
      }
      body.innerHTML = S.tasks.map((t, i) => {
        const g = t.gates || {};
        const state = t.running ? 'run' : (t.exit_code === 0 ? 'ok' : 'fail');
        return `<tr style="--i:${i}">
          <td><span class="t-name">${esc(t.run || '—')}</span><span class="t-sub">${esc(t.state_path || '')}</span></td>
          <td>${esc(t.mode || '—')}</td>
          <td><span class="state state--${state}">${state === 'ok' ? '成功' : state === 'run' ? '运行中' : '失败'}</span></td>
          <td class="mono-num">${num(t.duration_s, 2)}s</td>
          <td class="mono-num">${g.pass != null ? `${g.pass}p / ${g.fail || 0}f / ${g.skipped || 0}s` : '—'}</td>
          <td class="mono-num">${esc(t.note || '')}</td>
          <td>${ICON('i-more', 'ico ico--xs')}</td>
        </tr>`;
      }).join('');
    }

    function renderAudit() {
      const box = $('auditList');
      if (!box) return;
      if (!S.audit.length) { box.innerHTML = `<li class="rail__empty">暂无审计记录</li>`; return; }
      box.innerHTML = S.audit.map((a) => `
        <li data-audit-line="${esc(String(a._line == null ? '' : a._line))}" title="点击查看详情 / Diff / 恢复" style="cursor:pointer">
          <time class="mono-label">${clock(a.ts)}</time>
          <b>${esc(a.action || '')}</b>
          <span>${esc(summaryOf(a))}</span>
          <em class="state state--${a.ok === false ? 'fail' : 'ok'}">${a.ok === false ? 'fail' : 'ok'}</em>
        </li>`).join('');
    }

    async function openDetail(line) {
      const box = $('auditDetail');
      if (!box) return;
      box.hidden = false;
      box.innerHTML = `<div class="rail__empty">读取中…</div>`;
      try {
        const d = await api.route('/audit/detail?line=' + encodeURIComponent(line));
        const e = d.entry || {};
        const lines = String(d.diff || '').split('\n').filter((l) => l !== '').map((l) => {
          const cls = l.startsWith('+ ') ? 'diff-add' : l.startsWith('- ') ? 'diff-del' : 'diff-eq';
          return `<div class="${cls}">${esc(l)}</div>`;
        }).join('');
        box.innerHTML = `
          <div class="panel__head">
            <span class="mono-label">审计详情 · 行 #${esc(String(line))}</span>
            <button class="ghost-btn btn--sm" type="button" id="auditDetailClose">关闭</button>
          </div>
          <div class="audit-detail__meta">
            <span class="pill">${esc(e.action || '')}</span>
            ${e.tool ? `<span class="mono-label">tool ${esc(e.tool)}</span>` : ''}
            ${e.path ? `<span class="mono-label">path ${esc(e.path)}</span>` : ''}
            ${e.rule_id ? `<span class="mono-label">rule_id ${esc(e.rule_id)}</span>` : ''}
            ${e.approval_source ? `<span class="mono-label">approval_source ${esc(e.approval_source)}</span>` : ''}
            ${e.backup_id ? `<span class="mono-label">backup_id ${esc(e.backup_id)}</span>` : ''}
          </div>
          <pre class="audit-detail__json">${esc(JSON.stringify(e, null, 2))}</pre>
          ${d.backup ? `<div class="audit-diff">
            <div class="mono-label">Diff（写前 → 写后）</div>
            <div class="diff-view">${lines || '<div class="diff-eq">（无文本差异）</div>'}</div>
            <div class="audit-detail__act">
              <button class="btn btn--danger btn--sm" type="button" id="auditRestore" data-backup="${esc(d.backup.id || '')}">一键恢复到写前内容</button>
              <span class="mono-label">恢复动作同样入审计</span>
            </div>
          </div>` : ''}`;
        const close = $('auditDetailClose');
        if (close) close.addEventListener('click', () => { box.hidden = true; });
        const restore = $('auditRestore');
        if (restore) restore.addEventListener('click', async () => {
          const id = restore.dataset.backup;
          const ok = await confirmGate({
            title: '恢复到写前内容',
            desc: `将用备份 ${id} 覆盖 ${e.path || ''}；恢复前当前内容也会被备份，恢复动作入审计。`,
            okText: '确认恢复',
            tool: 'backup.restore',
            args: { id },
          });
          if (!ok) return;
          try {
            const r = await api.post('/backup/restore', { id });
            toast(`已恢复 ${r.path || ''}（${r.bytes || 0} 字节）`, 'ok');
            await reload();
            await openDetail(line);
          } catch (err) { showError(err, '恢复备份'); }
        });
      } catch (err) {
        box.innerHTML = `<div class="empty"><b>详情读取失败</b><p>${esc(err.message || err)}</p></div>`;
      }
    }

    function summaryOf(a) {
      const bits = [];
      if (a.tool) bits.push(a.tool);
      if (a.path) bits.push(a.path);
      if (a.session) bits.push('session=' + a.session);
      if (a.program) bits.push(a.program);
      if (a.status) bits.push(a.status);
      if (a.steps != null) bits.push(a.steps + ' steps');
      return bits.join(' · ') || '—';
    }

    function bind() {
      $('runsRefresh').addEventListener('click', () => reload().then(() => toast('已刷新', 'ok')).catch((e) => showError(e)));
      const af = $('runsAuditFilter');
      if (af) af.addEventListener('click', () => reload().then(() => toast('已筛选审计', 'ok')).catch((e) => showError(e)));
      const ax = $('runsAuditExport');
      if (ax) ax.addEventListener('click', () => {
        const qs = new URLSearchParams({ format: 'csv' });
        const fa = ($('auditAction') && $('auditAction').value.trim()) || '';
        const fq = ($('auditQ') && $('auditQ').value.trim()) || '';
        if (fa) qs.set('action', fa);
        if (fq) qs.set('q', fq);
        window.open(api.url('/audit/export?' + qs.toString()), '_blank');
      });
      const al = $('auditList');
      if (al) al.addEventListener('click', (e) => {
        const li = e.target.closest('[data-audit-line]');
        if (li && li.dataset.auditLine !== '') openDetail(li.dataset.auditLine);
      });
    }

    return { activate, reload };
  })();

  /* ------------------------------ 对话右栏 / 附件 ------------------------------ */
  const uploaded = [];

  function updateChatSide() {
    const kv = (id, v) => { const el = $(id); if (el) el.textContent = v; };
    kv('kvSession', S.chat.session);
    kv('kvTools', S.health ? String(S.health.tool_count) : '—');
    kv('kvPlugins', S.health && (S.health.plugins || []).length
      ? S.health.plugins.map((p) => p.name).join(' / ') : '—');
    const entries = (S.gates && S.gates.entries) || [];
    kv('kvGates', entries.length
      ? `${entries.filter((g) => g.pass).length}/${entries.length} 通过` : '—');

    const out = $('outList');
    const oc = $('outCount');
    const deliv = (S.project && S.project.deliverables) || [];
    if (oc) oc.textContent = deliv.length ? `${deliv.length} 个` : '—';
    if (out) {
      out.innerHTML = deliv.length ? deliv.map((d) => `
        <li class="glow"><div><b>${esc(d.name)}</b><span>${d.pass ? '门禁通过' : '门禁未过'}</span></div></li>`).join('')
        : `<li class="rail__empty">项目里没有登记交付包</li>`;
    }

    const rl = $('ragLabel');
    if (rl) rl.textContent = S.rag ? `${num(S.rag.chunks)} 块` : '—';

    const cf = $('ctxFiles');
    if (cf) {
      cf.innerHTML = uploaded.length
        ? uploaded.map((f) => `<li>${ICON('i-file', 'ico ico--xs')}<b>${esc(f.name)}</b><span class="mono-num">${bytes(f.size)}</span></li>`).join('')
        : `<li class="rail__empty">还没有上传附件</li>`;
    }
  }

  function toBase64(buf) {
    const view = new Uint8Array(buf);
    let out = '';
    const chunk = 0x8000;
    for (let i = 0; i < view.length; i += chunk) {
      out += String.fromCharCode.apply(null, view.subarray(i, i + chunk));
    }
    return btoa(out);
  }

  async function uploadFile(file) {
    if (!file) return;
    if (file.size > 24 * 1024 * 1024) { toast('文件超过 24MB', 'bad'); return; }
    try {
      const r = await api.post('/agent/upload', { filename: file.name, data: toBase64(await file.arrayBuffer()) });
      const fname = r.filename || file.name;
      uploaded.push({
        name: fname,
        size: r.bytes || file.size,
        path: 'sandbox/uploads/' + fname,
        mime: file.type || '',
      });
      updateChatSide();
      toast(`已上传 ${r.filename || file.name} → sandbox/uploads`, 'ok');
    } catch (e) { showError(e, '上传'); }
  }

  /* ------------------------------ 上下文用量 / 历史预算滑杆 ------------------------------ */
  function activeRouteKey() {
    const info = activeModelInfo(S.config);
    if (info.route && info.route.id != null) return String(info.route.id);
    if (S.config && S.config.selected_route_id != null) return String(S.config.selected_route_id);
    return 'default';
  }
  function ctxLimitKey() { return 'yuheng.ctxLimit.' + activeRouteKey(); }
  function readCtxLimit() {
    const v = Number(localStorage.getItem(ctxLimitKey()) || 0);
    return Number.isFinite(v) && v > 0 ? Math.round(v) : 0;
  }
  function writeCtxLimit(v) {
    const n = Math.round(Number(v) || 0);
    if (n > 0) localStorage.setItem(ctxLimitKey(), String(n));
    else localStorage.removeItem(ctxLimitKey());
    S.chat.ctxLimit = n > 0 ? n : 0;
  }

  let ctxLoadSeq = 0;
  async function loadContextInfo() {
    const seq = ++ctxLoadSeq;
    S.chat.ctxLimit = readCtxLimit();
    // 只读浏览/未配置模型：不查预算接口，也不把“未配置”伪装成配置无效
    if (S.config && !S.config.configured) {
      S.chat.ctxInfo = null;
      S.chat.ctxError = '';
      renderContextMeter();
      return;
    }
    const params = { session: S.chat.session };
    if (S.chat.ctxLimit > 0) params.history_input_tokens = String(S.chat.ctxLimit);
    try {
      const d = await api.tool('agent.context', params);
      if (seq !== ctxLoadSeq) return;
      S.chat.ctxInfo = d;
      S.chat.ctxError = '';
    } catch (e) {
      if (seq !== ctxLoadSeq) return;
      S.chat.ctxInfo = null;
      S.chat.ctxError = (e && e.message) || String(e);
    }
    renderContextMeter();
  }

  function renderContextMeter() {
    const info = S.chat.ctxInfo;
    const err = S.chat.ctxError;
    const meter = info ? contextMeter(info) : null;
    const chip = $('ctxChip');
    const chipText = $('ctxChipText');
    const chipBar = $('ctxChipBar');
    const cap = $('composerCap');
    const setTone = (el, tone) => {
      if (!el) return;
      el.classList.remove('is-warn', 'is-danger');
      if (tone === 'warn') el.classList.add('is-warn');
      if (tone === 'danger') el.classList.add('is-danger');
    };
    if (err) {
      if (chipText) chipText.textContent = '上下文 配置无效';
      if (chipBar) chipBar.style.width = '0%';
      if (chip) { chip.title = '上下文预算不可用：' + err; setTone(chip, 'danger'); }
      if (cap) { cap.textContent = '上下文 配置无效'; cap.title = err; }
    } else if (meter) {
      if (chipText) chipText.textContent = '上下文 ' + meter.text;
      if (chipBar) chipBar.style.width = meter.width.toFixed(1) + '%';
      if (chip) {
        chip.title = `上下文用量估算：${num(meter.used)} / ${num(meter.window)} tokens（${meter.pctText}）；点击查看并调整上限`;
        setTone(chip, meter.tone);
      }
      if (cap) {
        cap.textContent = `上下文 ${meter.pctText} · ${meter.usedText}/${meter.windowText}`;
        cap.title = `当前会话上下文用量估算：${num(meter.used)} / ${num(meter.window)} tokens（分母为模型窗口）`;
      }
    } else {
      if (chipText) chipText.textContent = '上下文 —';
      if (chipBar) chipBar.style.width = '0%';
      if (chip) { chip.title = '上下文用量：读取中…'; setTone(chip, ''); }
      if (cap) { cap.textContent = '— tokens'; cap.title = ''; }
    }
    renderContextPanel(info, err);
  }

  function renderContextPanel(info, err) {
    const plan = info && info.plan;
    const ctx = (info && info.context) || {};
    const meter = info ? contextMeter(info) : null;
    const setText = (id, v) => { const el = $(id); if (el) el.textContent = v; };
    const range = $('ctxRange');
    const minus = $('ctxMinus');
    const plus = $('ctxPlus');
    const autoBtn = $('ctxAutoBtn');
    const compBtn = $('ctxCompressBtn');
    const controls = [range, minus, plus, autoBtn, compBtn].filter(Boolean);
    const meterBar = $('ctxMeterBar');
    if (err) {
      setText('ctxMeterText', '上下文配置无效');
      setText('ctxMeterPct', '—');
      setText('ctxMeterNote', err);
      if (meterBar) meterBar.style.width = '0%';
      setText('ctxBudgetSource', '—');
      controls.forEach((el) => { el.disabled = true; });
      return;
    }
    if (!info || !plan) {
      const noModel = !!(S.config && !S.config.configured);
      setText('ctxMeterText', noModel ? '未配置模型' : '读取中…');
      setText('ctxMeterPct', '—');
      setText('ctxMeterNote', noModel
        ? '完成模型设置后显示上下文用量与历史上限。'
        : '读取当前模型窗口与会话用量估算…');
      if (meterBar) meterBar.style.width = '0%';
      controls.forEach((el) => { el.disabled = true; });
      return;
    }
    const avail = Math.max(1, Math.floor(Number(plan.available_input) || 0));
    const min = Math.min(512, avail);
    const step = ctxStepFor(avail);
    const effective = Math.max(min, Math.min(avail, Math.floor(Number(plan.history_limit) || 0)));
    const manual = plan.history_limit_source === 'manual';
    setText('ctxMeterText', `已用 ${num(meter ? meter.used : 0)} / ${num(plan.context_window)} tokens`);
    setText('ctxMeterPct', meter ? meter.pctText : '—');
    if (meterBar) {
      meterBar.style.width = (meter ? meter.width : 0).toFixed(1) + '%';
      const parent = meterBar.parentElement;
      if (parent) {
        parent.classList.remove('is-warn', 'is-danger');
        if (meter && meter.tone === 'warn') parent.classList.add('is-warn');
        if (meter && meter.tone === 'danger') parent.classList.add('is-danger');
      }
    }
    const bits = [];
    bits.push(plan.window_known
      ? `模型窗口 ${num(plan.context_window)}`
      : `估算窗口 ${num(plan.context_window)}（未填真实窗口）`);
    if (ctx.last_prompt_tokens) {
      bits.push(`上次请求 ${num(ctx.last_prompt_tokens)} tokens（${ctx.last_prompt_source === 'api' ? 'API' : '估算'}）`);
    }
    bits.push('含消息与工具 schema 估算');
    if (Number(ctx.compressions) > 0) bits.push(`已压缩 ${ctx.compressions} 次`);
    setText('ctxMeterNote', bits.join(' · '));
    setText('ctxBudgetSource', info.model || '—');
    if (range) {
      range.min = String(min);
      range.max = String(avail);
      range.step = String(step);
      range.value = String(effective);
      range.disabled = avail <= min;
    }
    if (minus) minus.disabled = avail <= min || effective <= min;
    if (plus) plus.disabled = avail <= min || effective >= avail;
    if (autoBtn) autoBtn.disabled = false;
    if (compBtn) compBtn.disabled = false;
    setText('ctxLimitText', `历史上限 ${num(plan.history_limit)} tokens · ${manual ? '手动' : '自动'}`);
    setText('ctxLimitRangeLabel', `最大 ${num(avail)}（模型窗口 ${num(plan.context_window)}${plan.window_known ? '' : ' 估算'}）`);
    setText('ctxLimitNote', `拖动滑杆或点 −/＋ 调整本会话历史预算：最大为模型可用上限（窗口 − 输出预留 − 系统/工具 − 安全余量 ${num(plan.safety_margin)}）；「自动」按可用输入 85% 估算。`);
    if (autoBtn) autoBtn.classList.toggle('is-on', !manual);
  }

  let ctxReloadTimer = 0;
  function scheduleCtxReload(delay) {
    clearTimeout(ctxReloadTimer);
    ctxReloadTimer = setTimeout(() => { loadContextInfo().catch(() => {}); }, delay == null ? 180 : delay);
  }

  function bindContextControls() {
    const range = $('ctxRange');
    if (range) {
      range.addEventListener('input', () => {
        const v = Math.max(0, Math.round(Number(range.value) || 0));
        writeCtxLimit(v);
        const el = $('ctxLimitText');
        if (el) el.textContent = `历史上限 ${num(v)} tokens · 手动`;
        scheduleCtxReload(240);
      });
    }
    const nudge = (dir) => {
      const plan = S.chat.ctxInfo && S.chat.ctxInfo.plan;
      if (!plan) return;
      const avail = Math.max(1, Math.floor(Number(plan.available_input) || 0));
      const step = ctxStepFor(avail);
      const cur = (range && Number(range.value)) || Number(plan.history_limit) || 0;
      const next = clampCtxLimit(cur + dir * step, avail);
      writeCtxLimit(next);
      if (range && next > 0) range.value = String(next);
      const el = $('ctxLimitText');
      if (el && next > 0) el.textContent = `历史上限 ${num(next)} tokens · 手动`;
      scheduleCtxReload(80);
    };
    const minus = $('ctxMinus');
    if (minus) minus.addEventListener('click', () => nudge(-1));
    const plus = $('ctxPlus');
    if (plus) plus.addEventListener('click', () => nudge(1));
    const autoBtn = $('ctxAutoBtn');
    if (autoBtn) autoBtn.addEventListener('click', () => {
      writeCtxLimit(0);
      loadContextInfo().catch(() => {});
      toast('已恢复自动上下文预算', 'ok');
    });
    const compBtn = $('ctxCompressBtn');
    if (compBtn) compBtn.addEventListener('click', async () => {
      const ok = await confirmGate({
        title: '立即压缩会话历史',
        desc: `会把会话「${S.chat.session}」较早的消息折叠成摘要（原文归档到 compressed_archive，可恢复）。`,
        okText: '压缩',
      });
      if (!ok) return;
      try {
        const body = { session: S.chat.session };
        if (S.chat.ctxLimit > 0) body.history_input_tokens = S.chat.ctxLimit;
        const d = await api.post('/agent/context/compress', body);
        const n = Math.max(0, (d.before_messages || 0) - (d.after_messages || 0));
        toast(d.compressed ? `已压缩 ${n} 条旧消息，原文已归档` : ((d && d.note) || '无需压缩'), 'ok');
        await loadContextInfo();
        loadSessions().catch(() => {});
      } catch (e) { showError(e, '压缩'); }
    });
    const chip = $('ctxChip');
    if (chip) chip.addEventListener('click', () => {
      switchView('chat');
      const tab = document.querySelector('.view[data-view-panel="chat"] .tab[data-tab="ctx"]');
      if (tab) tab.click();
      loadContextInfo().catch(() => {});
    });
  }

  function bindChatSide() {
    $('btnUpload').addEventListener('click', () => $('fileInput').click());
    $('fileInput').addEventListener('change', (e) => {
      const f = e.target.files && e.target.files[0];
      e.target.value = '';
      uploadFile(f);
    });
    $('btnKB').addEventListener('click', () => {
      const t = document.querySelector('.tab[data-tab="ctx"]');
      if (t) t.click();
      loadRag().then(() => updateChatSide());
    });
    $('btnTools').addEventListener('click', () => Palette.open());
    $('btnSandbox').addEventListener('click', () => {
      toast('沙箱工具由 daemon 执行：在对话里说「在沙箱里跑 python 打印 1+1」即可', 'ok');
    });
    // 本地/云端并列按钮已合并为单一「选择模型」入口（WP3），旧按钮不再绑定。
    $('btnRebuildRag').addEventListener('click', async () => {
      const ok = await confirmGate({
        title: '重建检索索引',
        desc: '会扫描 docs / spec / gates / sim 等目录并重写 runs/rag/chunks.json。',
        detail: 'POST /rag/build?confirm=1',
        okText: '开始重建',
      });
      if (!ok) return;
      try {
        const r = await api.post('/rag/build', {});
        toast(`索引已重建：${r.chunks} 块 / ${r.files} 文件`, 'ok');
        loadRag().then(updateChatSide);
      } catch (e) { showError(e, '重建索引'); }
    });
  }

  /* ------------------------------ 项目 / 路由 / MCP / 沙箱 / BOM ------------------------------ */
  /* ------------------------------ 工作区切换 ------------------------------ */
  async function switchWorkspace(slug) {
    const p = (S.projects || []).find((x) => x.slug === slug);
    const ok = await confirmGate({
      title: '切换工作区',
      desc: '之后对话、资产与工具调用都作用在这个工作区目录下。',
      detail: p ? `${p.name || p.slug}\n${p.root || ''}` : slug,
      okText: '切换',
    });
    if (!ok) return;
    try {
      await api.post('/project/switch', { slug });
      // 换工作区就换上下文：资产选择与会话列表都要跟着换
      S.asset = null;
      S.model = null;
      localStorage.removeItem('yuheng.asset');
      localStorage.setItem(SESSION_KEY, 'main');
      S.chat.session = 'main';
      closeWorkspaceModal();
      Chat.newChat();
      toast('已切换工作区', 'ok');
      await refreshAll();
      if (S.view === 'assets') await Assets.reload();
      if (S.view === 'bench') await Bench.reload();
    } catch (err) { showError(err, '切换工作区'); }
  }

  function renderWorkspaceList() {
    const box = $('wsList');
    if (!box) return;
    if (!S.projects.length) {
      const storageDown = (S.projectList && (S.projectList.degraded || S.projectList.storage_error))
        || (S.health && S.health.db_available === false);
      box.innerHTML = `<li class="rail__empty">${storageDown ? '存储不可用：工作区列表未知；请先检查数据库，不要把它当成空列表。' : '还没有工作区：点左下「新建工作区」'}</li>`;
      return;
    }
    const live = S.projects.filter((p) => !p.archived);
    const arch = S.projects.filter((p) => p.archived);
    const liveHtml = live.map((p) => `
      <li class="ws-row-wrap">
        <button class="ws-row${p.active ? ' is-on' : ''}" type="button" data-ws="${esc(p.slug)}">
          <span class="ws-row__ico"><svg class="ico ico--xs"><use href="#i-layers"></use></svg></span>
          <span class="ws-row__meta">
            <b>${p.pinned ? '<i class="recent-pin" title="已置顶">顶</i>' : ''}${esc(p.name || p.slug)}</b>
            <em>${esc(p.root || '')}</em>
          </span>
          <span class="ws-row__tag">${p.deliverable_count ? `${p.deliverable_pass || 0}/${p.deliverable_count} 交付` : (p.active ? '当前' : '切换')}</span>
        </button>
        <span class="row-acts">
          <button class="row-act${p.pinned ? ' is-on' : ''}" type="button" data-proj-pin="${esc(p.slug)}" data-on="${p.pinned ? '0' : '1'}" title="${p.pinned ? '取消置顶' : '置顶工作区'}">${p.pinned ? '取消顶' : '顶'}</button>
          <button class="row-act" type="button" data-proj-arch="${esc(p.slug)}" title="${p.active ? '当前工作区不能归档：请先切换' : '归档工作区'}">归</button>
          <button class="row-act" type="button" data-proj-del="${esc(p.slug)}" title="${p.active ? '当前工作区不能删除：请先切换' : '从玉衡移除登记（不删除磁盘文件）'}">删</button>
        </span>
      </li>`).join('');
    const archHtml = arch.length ? `<li class="ws-arch-title mono-label">已归档（${arch.length}）</li>` + arch.map((p) => `
      <li class="ws-row-wrap">
        <span class="ws-row ws-row--arch">
          <span class="ws-row__ico"><svg class="ico ico--xs"><use href="#i-layers"></use></svg></span>
          <span class="ws-row__meta">
            <b>${esc(p.name || p.slug)}</b>
            <em>${esc(p.root || '')}</em>
          </span>
          <span class="ws-row__tag">已归档</span>
        </span>
        <span class="row-acts">
          <button class="row-act" type="button" data-proj-restore="${esc(p.slug)}" title="恢复工作区">恢复</button>
          <button class="row-act" type="button" data-proj-del="${esc(p.slug)}" title="从玉衡移除登记（不删除磁盘文件）">删</button>
        </span>
      </li>`).join('') : '';
    box.innerHTML = liveHtml + archHtml;
  }

  function openWorkspaceModal() {
    renderWorkspaceList();
    $('mWorkspace').hidden = false;
  }
  function closeWorkspaceModal() {
    const m = $('mWorkspace');
    if (m) m.hidden = true;
  }

  function openProjectModal() {
    $('npName').value = '';
    $('npSlug').value = '';
    $('npPath').value = '';
    $('mProject').hidden = false;
    $('npName').focus();
  }
  function closeProjectModal() { $('mProject').hidden = true; }

  async function createProject() {
    const name = $('npName').value.trim();
    if (!name) { toast('工作区名不能为空', 'bad'); return; }
    const slug = $('npSlug').value.trim();
    const path = $('npPath').value.trim();
    const ok = await confirmGate({
      title: '新建工作区',
      desc: '会建 deliverables / runs / output / docs / models / .yuheng/sessions，并切换为当前工作区。',
      detail: `${name}${slug ? '\nslug=' + slug : ''}${path ? '\npath=' + path : ''}`,
      okText: '创建并切换',
    });
    if (!ok) return;
    try {
      const r = await api.post('/project/create', { name, slug, path });
      toast(`工作区已创建：${r.name || r.slug || name}`, 'ok');
      closeProjectModal();
      closeWorkspaceModal();
      S.asset = null;
      localStorage.removeItem('yuheng.asset');
      await refreshAll();
    } catch (e) { showError(e, '新建工作区'); }
  }

  async function loadRoutes() {
    const box = $('msRoutes');
    if (!box) return;
    try {
      const d = await api.route('/models/routes');
      const list = (d && d.routes) || [];
      if (d && (d.degraded || d.storage_error || d.routes_known === false)) {
        box.innerHTML = `<li class="rail__empty">存储不可用：模型路由未知，不能显示为“暂无路由”。${esc(d.storage_error || '')}</li>`;
        return;
      }
      if (!list.length) {
        box.innerHTML = `<li class="rail__empty">还没有路由：填好上面的 base_url / 模型名后点「添加当前地址」</li>`;
        return;
      }
      box.innerHTML = list.map((r) => `
        <li class="route-row" data-id="${r.id}">
          <b>#${r.priority}</b>
          <span>${esc(r.label || '')} ${esc(r.model || '')}<br>${esc(r.base_url || '')}</span>
          <em class="rstat ${r.last_status === 'ok' ? 'ok' : (r.last_status ? 'bad' : 'off')}">${esc(r.last_status || (r.enabled ? '未测' : '停用'))}</em>
          <button class="route-btn" data-act="up" title="上移">↑</button>
          <button class="route-btn" data-act="down" title="下移">↓</button>
          <button class="route-btn" data-act="toggle" title="启停">${r.enabled ? '停' : '启'}</button>
          <button class="route-btn" data-act="test" title="测试">测</button>
          <button class="route-btn" data-act="del" title="删除">删</button>
        </li>`).join('');
      box.querySelectorAll('[data-act]').forEach((b) => {
        b.addEventListener('click', () => {
          const row = b.closest('.route-row');
          const id = Number(row.dataset.id);
          routeAction(b.dataset.act, list.find((x) => x.id === id));
        });
      });
    } catch (e) {
      const storage = e && e.code === 'db';
      box.innerHTML = `<li class="rail__empty">${storage ? '存储不可用：模型路由未知，不能显示为“暂无路由”。' : '读取模型路由失败：'}${esc(e.message || '')}</li>`;
    }
  }

  async function routeAction(act, row) {
    if (!row) return;
    const payload = { id: row.id };
    let title = '';
    let desc = '';
    if (act === 'up' || act === 'down') {
      payload.action = 'move';
      payload.dir = act;
      title = '调整路由顺序';
      desc = '顺序即降级顺序：越靠前越先试。';
    } else if (act === 'toggle') {
      payload.action = 'update';
      payload.enabled = row.enabled ? 0 : 1;
      title = row.enabled ? '停用路由' : '启用路由';
      desc = `目标：${row.label || ''} ${row.model || ''}`;
    } else if (act === 'test') {
      payload.action = 'test';
      title = '测试路由';
      desc = '会真实请求一次模型接口，可能产生费用（云端）。';
    } else if (act === 'del') {
      payload.action = 'delete';
      title = '删除路由';
      desc = '只删本机配置，不影响供应商账号。';
    }
    const ok = await confirmGate({ title, desc, detail: row.base_url || '', okText: '执行' });
    if (!ok) return;
    try {
      const r = await api.post('/model/routes', payload);
      toast(act === 'test' ? '路由测试已执行（结果见状态）' : '路由已更新', 'ok');
      await loadRoutes();
      await loadConfig();
      if (r && r.results) console.info('[routes]', r.results);
    } catch (e) { showError(e, '路由操作'); }
  }

  async function addRoute() {
    const base = $('msBase').value.trim();
    const model = $('msModel').value.trim();
    const key = $('msKey').value.trim();
    if (!base || !model) { toast('先填 base_url 和模型名', 'bad'); return; }
    const ok = await confirmGate({
      title: '添加模型路由',
      desc: '写进本机数据库，作为降级链的一环。',
      detail: `${base}\n${model}`,
      okText: '添加',
    });
    if (!ok) return;
    try {
      await api.post('/model/routes', {
        action: 'add', label: model, base_url: base, model, api_key: key, priority: 10, enabled: 1,
      });
      toast('已添加路由', 'ok');
      await loadRoutes();
    } catch (e) { showError(e, '添加路由'); }
  }

  async function loadMcp() {
    const el = $('msMcp');
    if (!el) return;
    try {
      const d = await api.route('/mcp/servers');
      const servers = d.servers || [];
      el.textContent = `${d.configured || servers.length} 台 · ${servers.filter((s) => s.ok).length} 可用`;
    } catch (e) { el.textContent = '读取失败'; }
  }

  async function refreshMcp() {
    const ok = await confirmGate({
      title: '刷新 MCP',
      desc: '会重新起每个 MCP server 做一次握手，可能要几秒。',
      okText: '刷新',
    });
    if (!ok) return;
    try {
      const r = await api.post('/mcp/refresh', {});
      toast(`MCP 已刷新：${r.servers || 0} 台 / ${r.tools || 0} 工具`, 'ok');
      await loadMcp();
    } catch (e) { showError(e, '刷新 MCP'); }
  }

  async function exportBom() {
    const ok = await confirmGate({
      title: '导出 BOM',
      desc: '会写 BOM.csv / BOM.md 到交付包目录（覆盖同名文件）。',
      okText: '导出',
    });
    if (!ok) return;
    try {
      const r = await api.post('/deliverable/bom', {});
      toast(`BOM 已写：${r.dir || ''}（${r.rows || 0} 行）`, 'ok');
    } catch (e) { showError(e, '导出 BOM'); }
  }

  async function loadSandbox() {
    const box = $('sbList');
    if (!box) return;
    box.innerHTML = `<li class="rail__empty">读取中…</li>`;
    try {
      const d = await api.tool('sandbox.list', { path: '.' });
      const items = d.entries || [];
      box.innerHTML = items.length
        ? items.map((i) => `<li data-sb="${esc(i.name)}">${ICON(i.dir ? 'i-layers' : 'i-file', 'ico ico--xs')}<b>${esc(i.name)}</b><span class="mono-num">${i.dir ? '' : bytes(i.size)}</span></li>`).join('')
        : `<li class="rail__empty">沙箱是空的（对话里让 agent 写文件会落到这里）</li>`;
      box.querySelectorAll('[data-sb]').forEach((li) => li.addEventListener('click', async () => {
        try {
          const f = await api.tool('sandbox.read', { path: li.dataset.sb });
          $('sbCode').value = f.content || '';
        } catch (e) { showError(e, '读沙箱文件'); }
      }));
    } catch (e) {
      box.innerHTML = `<li class="rail__empty">${esc(e.message)}</li>`;
    }
  }

  async function runSandbox() {
    const program = $('sbProgram').value;
    const code = $('sbCode').value;
    if (!code.trim()) { toast('先写点代码', 'bad'); return; }
    const ok = await confirmGate({
      title: '在沙箱里执行',
      desc: 'cwd 锁在 sandbox/、默认断网、超时 30 秒，输出会截断。',
      detail: `${program} -e ${code.slice(0, 240)}`,
      okText: '运行',
    });
    if (!ok) return;
    const out = $('sbOut');
    out.textContent = '运行中…';
    try {
      const args = program === 'node' ? ['-e', code] : ['-c', code];
      const r = await api.post('/sandbox/run', { program, args: JSON.stringify(args), timeout: 30 });
      out.textContent = `exit=${r.exit_code}${r.timed_out ? ' · 超时' : ''}${r.net_enforced ? ' · 断网' : ''}\n` +
        (r.stdout || '') + (r.stderr ? '\n[stderr]\n' + r.stderr : '');
    } catch (e) {
      out.textContent = '失败：' + e.message;
    }
  }

  /* ------------------------------ 顶栏 / 设置 ------------------------------ */
  async function loadConfig() {
    try {
      S.config = await api.route('/agent/config');
    } catch (e) {
      S.config = { storage_error: e && e.code === 'db' ? (e.message || '模型设置存储不可用') : '' };
    }
    renderRecoveryBanner();
    renderReadonlyBanner();
    const chip = $('modelChip');
    if (chip) {
      const ready = !!(S.config && S.config.configured);
      const info = activeModelInfo(S.config);
      const label = ready
        ? (info.model || '未命名模型')
        : '只读浏览模式';
      const fb = (S.routeFallback && S.routeFallback.count) ? S.routeFallback
        : (ready && S.config.active_fallback ? info.fallback : null);
      chip.querySelector('span').textContent = label;
      chip.classList.toggle('is-readonly', !ready);
      chip.title = ready
        ? [S.config.base_url || '', fallbackNoticeText(fb)].filter(Boolean).join(' · ')
        : '未配置模型：浏览 / 验证台 / 门禁可用；对话与总结不可用';
    }
    Chat.renderHead();
    loadContextInfo().catch(() => {});
  }

  async function loadUsage() {
    try { S.usage = await api.route('/agent/usage'); } catch (e) { S.usage = null; }
    Chat.renderHead();
  }

  async function loadRag() {
    try { S.rag = await api.route('/rag/stats'); } catch (e) { S.rag = null; }
    const box = $('ragStat');
    if (box) {
      box.innerHTML = S.rag
        ? `<li><span>索引块</span><b class="mono-num">${num(S.rag.chunks)}</b></li>
           <li><span>文件</span><b class="mono-num">${num(S.rag.files)}</b></li>
           <li><span>状态</span><b>${S.rag.stale ? '过期' : '最新'}</b></li>`
        : `<li><span>索引</span><b>无数据</b></li>`;
    }
    updateChatSide();
  }

  function openSettings() {
    $('msHost').value = api.host();
    $('msBase').value = (S.config && S.config.base_url) || '';
    $('msModel').value = (S.config && S.config.model) || '';
    $('msKey').value = '';
    const p = S.project;
    $('msProject').textContent = p ? `${p.name || p.slug} · ${p.root}` : '未登记';
    $('mSettings').hidden = false;
    runEnvCheck();
    loadRoutes();
    loadMcp();
  }

  function closeSettings() { $('mSettings').hidden = true; }

  async function saveSettings() {
    const host = $('msHost').value.trim();
    api.setHost(host);
    const base = $('msBase').value.trim();
    const model = $('msModel').value.trim();
    const key = $('msKey').value.trim();
    if (base || model || key) {
      const ok = await confirmGate({
        title: '写入模型配置',
        desc: '会写 config/agent.json（api_key 只存本机）。',
        detail: `base_url=${base || '（不变）'}\nmodel=${model || '（不变）'}`,
        okText: '写入配置',
      });
      if (!ok) { closeSettings(); return; }
      try {
        await api.post('/agent/config', { action: 'set', base_url: base, model: model, api_key: key });
        toast('模型配置已写入', 'ok');
      } catch (e) { showError(e, '写配置'); }
    }
    closeSettings();
    await loadHealth();
    await loadConfig();
  }

  /* ------------------------------ 环境自检 / 本机模型 ------------------------------ */
  async function runEnvCheck() {
    const box = $('envList');
    if (!box) return;
    box.innerHTML = `<li class="rail__empty">检测中…</li>`;
    const rows = [];
    const add = (name, state, detail, hint) => rows.push({ name, state, detail, hint });

    let health = null;
    try { health = await api.route('/health'); } catch (e) { /* 离线 */ }
    if (!health) {
      add('内核', 'bad', '连不上 daemon', '双击 start.cmd / 玉衡.exe 启动；端口被占用会提示换端口');
    } else {
      add('内核', 'ok', `${health.name || 'yuheng'} ${health.version || ''} · ${health.tool_count} 工具`);
      const plugins = health.plugins || [];
      const drone = plugins.filter((p) => p.name === 'drone').length;
      add('插件', drone ? 'ok' : 'warn',
        plugins.map((p) => `${p.name} ${p.version}(${p.tools})`).join(' / ') || '没有领域插件',
        drone ? '' : '门禁 / 验证台 / 链路需要对应领域插件与 yuheng.exe 同目录');
      add('SQLite', health.db ? 'ok' : 'warn', health.db ? '可用（会话与用量持久化）' : '不可用（会话/用量会退化）',
        health.db ? '' : '用 start.cmd 启动，或把 YUHENG_DB 指到可写目录');
    }

    let setup = null;
    try { setup = await api.route('/setup'); } catch (e) { /* ignore */ }
    if (setup && setup.db) {
      add('数据库文件', setup.db.available ? 'ok' : 'warn', setup.db.path || '—',
        setup.db.available ? '' : '目录不可写，换项目内路径');
    }

    let local = null;
    try { local = await api.route('/agent/local'); } catch (e) { /* ignore */ }
    if (local) {
      const running = !!(local.running && local.running.ok);
      const found = !!(local.llama && local.llama.found);
      add('模型', running ? 'ok' : 'warn',
        running ? `运行中 · ${local.model || ''} @ ${local.base_url || ''}`
          : (found ? `找到 llama-server，未启动；扫到 ${local.count || 0} 个 gguf`
            : '没找到 llama-server，也没配云端模型'),
        running ? '' : '在上方选本机模型启动，或填云端 base_url + API Key');
    }

    let doctor = null;
    try { doctor = await api.tool('env.doctor', {}); } catch (e) { /* ignore */ }
    if (doctor) {
      const py = doctor.python || {};
      add('Python', py.ok ? 'ok' : 'warn', py.ok ? `${py.version}（${py.cmd}）` : '未找到',
        py.ok ? '' : '只影响「运行交付链 / 重建模型」，看交付包不需要');
    }

    let project = null;
    try { project = await api.route('/project'); } catch (e) { /* ignore */ }
    if (project) {
      const n = project.deliverable_count || 0;
      add('交付包', n ? 'ok' : 'warn',
        `${project.name || project.slug || '—'} · ${project.deliverable_pass || 0}/${n} 通过`,
        n ? '' : '把 deliverables/ 一起分发，或在项目里生成');
    }

    box.innerHTML = rows.map((r) => `
      <li><i class="env-dot ${r.state}"></i><b>${esc(r.name)}</b>
        <span>${esc(r.detail)}${r.hint ? ' · ' + esc(r.hint) : ''}</span></li>`).join('');
  }

  async function scanLocalModels() {
    const sel = $('msLocalModel');
    if (!sel) return;
    sel.innerHTML = `<option value="">扫描中…</option>`;
    try {
      const d = await api.route('/agent/local');
      const models = d.models || [];
      if (!d.llama || !d.llama.found) {
        sel.innerHTML = `<option value="">没找到 llama-server.exe（可放进 PATH 或设置 YUHENG_LLAMA）</option>`;
        return;
      }
      if (!models.length) {
        sel.innerHTML = `<option value="">没扫到 .gguf 模型</option>`;
        return;
      }
      sel.innerHTML = models.map((m) => `<option value="${esc(m.path)}">${esc(m.name)} · ${m.gb} GB</option>`).join('');
      toast(`扫到 ${models.length} 个本机模型`, 'ok');
    } catch (e) {
      sel.innerHTML = `<option value="">扫描失败：${esc(e.message)}</option>`;
    }
  }

  async function startLocalModel() {
    const sel = $('msLocalModel');
    const model = sel && sel.value;
    if (!model) { toast('先扫描并选一个模型', 'bad'); return; }
    const ok = await confirmGate({
      title: '启动本机模型',
      desc: '会在后台起 llama-server（CPU 模式），加载完成后把 base_url 写进配置。大模型可能要几十秒。',
      detail: model,
      okText: '启动',
    });
    if (!ok) return;
    const btn = $('msStartLocal');
    btn.disabled = true;
    btn.textContent = '启动中…（最多 3 分钟）';
    try {
      const r = await api.post('/agent/local/start', { model });
      toast(`模型已就绪：${r.model || ''} @ ${r.base_url || ''}`, 'ok');
      await loadConfig();
      await Promise.all([loadUsage(), runEnvCheck()]);
    } catch (e) {
      showError(e, '启动本机模型');
    } finally {
      btn.disabled = false;
      btn.textContent = '启动选中模型（端口 8090）';
    }
  }

  /* ------------------------------ 技能 ------------------------------ */
  const Skill = (function () {
    let activated = false;
    let groups = [];
    let broken = [];
    let disabled = [];
    let needMerge = [];
    let lockInfo = null;
    let aliases = {};
    let cur = null;        // 当前技能定义（skill.get 结果）
    let inputs = {};       // 表单值
    let running = false;
    let reviewOnly = false;
    let reviewList = [];
    let countsByGroup = {};

    function argsBrief(a) {
      if (!a) return '';
      return Object.keys(a).map((k) => `${k}=${a[k]}`).join(' · ');
    }
    function brief(s, n) {
      s = String(s == null ? '' : s);
      return s.length > n ? s.slice(0, n) + '…' : s;
    }
    function skillTab(name) {
      const tab = document.querySelector(`.view[data-view-panel="skill"] .tab[data-tab="${name}"]`);
      if (tab) tab.click();
    }

    async function activate() {
      if (!activated) { activated = true; bind(); }
      await reload();
    }

    function bind() {
      const btn = $('skillReload');
      if (btn) btn.addEventListener('click', () => reload().catch((e) => showError(e, '刷新技能')));
      const box = $('skillGroups');
      if (box) {
        box.addEventListener('click', (e) => {
          const mg = e.target.closest('[data-merge]');
          if (mg) { mergeNow(mg.dataset.merge).catch((err) => showError(err, '合并技能')); return; }
          const card = e.target.closest('[data-skill]');
          if (card) select(card.dataset.skill).catch((err) => showError(err, '读取技能'));
        });
      }
      const form = $('skillForm');
      if (form) {
        form.addEventListener('click', (e) => {
          if (e.target.closest('#skillRunBtn')) run().catch((err) => showError(err, '运行技能'));
          if (e.target.closest('#skillDryBtn')) dryRun().catch((err) => showError(err, '试运行技能'));
        });
        form.addEventListener('input', (e) => {
          const f = e.target.closest('[data-input]');
          if (f) inputs[f.dataset.input] = f.value;
        });
      }
      // 技能管理（PC-21）：导入 / 导出 / 审查 / 分组筛选
      const ib = $('skillImportBtn');
      if (ib) ib.addEventListener('click', openImport);
      $$('[data-close-skimport]').forEach((b) => b.addEventListener('click', () => { const m = $('mSkillImport'); if (m) m.hidden = true; }));
      const fbtn = $('skImportFileBtn');
      const fin = $('skImportFile');
      if (fbtn && fin) {
        fbtn.addEventListener('click', () => fin.click());
        fin.addEventListener('change', () => {
          const f = fin.files && fin.files[0];
          if (!f) return;
          const rd = new FileReader();
          rd.onload = () => { const t = $('skImportText'); if (t) { t.value = String(rd.result || ''); const out = $('skImportOut'); if (out) out.hidden = true; } };
          rd.readAsText(f, 'utf-8');
        });
      }
      const go = $('skImportGo');
      if (go) go.addEventListener('click', () => doImport().catch((err) => showError(err, '导入技能')));
      const rt = $('skillReviewToggle');
      if (rt) rt.addEventListener('click', () => { reviewOnly = !reviewOnly; renderList(); });
      const det = $('skillDetail');
      if (det) {
        det.addEventListener('click', (e) => {
          const ex = e.target.closest('[data-sk-export]');
          if (ex) { doExport(ex.dataset.skExport).catch((err) => showError(err, '导出技能')); return; }
          const rv = e.target.closest('[data-sk-review]');
          if (rv) { doReview(rv.dataset.skReview, rv.dataset.skId).catch((err) => showError(err, '审查技能')); }
        });
      }
    }

    async function reload() {
      const ok = await loadHealth();
      const pill = $('skillSrc');
      if (!ok) {
        groups = []; broken = [];
        if (pill) pill.textContent = '离线';
        renderList();
        return;
      }
      try {
        const r = await api.route('/skills');
        groups = (r && r.groups) || [];
        broken = (r && r.broken) || [];
        disabled = (r && r.disabled) || [];
        needMerge = (r && r.need_merge) || [];
        lockInfo = (r && r.lock) || null;
        aliases = (r && r.aliases) || {};
        reviewList = (r && r.review_queue) || [];
        countsByGroup = (r && r.counts) || {};
        if (pill) {
          const c = countsByGroup;
          pill.textContent = `${(r && r.total) || 0} 条技能` +
            (c.builtin != null ? ` · 内置 ${c.builtin}/外部 ${c.external || 0}/草稿 ${c.draft || 0}` : '');
        }
      } catch (e) {
        groups = []; broken = []; disabled = []; needMerge = []; lockInfo = null; aliases = {};
        if (pill) pill.textContent = '读取失败';
        showError(e, '读取技能清单');
      }
      renderList();
      if (cur) {
        try { await select(cur.id, { keep: true }); } catch (e) { /* 技能可能已被删除 */ }
      }
    }

    function renderList() {
      const box = $('skillGroups');
      const cnt = $('skillCount');
      if (!box) return;
      const tile = $('skillReviewToggle');
      if (tile) {
        tile.classList.toggle('is-on', reviewOnly);
        tile.textContent = `审查队列${reviewList.length ? ' · ' + reviewList.length : ''}`;
      }
      if (reviewOnly) {
        if (cnt) cnt.textContent = `待审查 ${reviewList.length} 条`;
        if (!reviewList.length) {
          box.innerHTML = empty('审查队列为空', '导入的技能会进入这里（草稿权重 61–100，待审查）；通过后由技能治理流程提权。');
          return;
        }
        box.innerHTML = `<div class="skill-group">
          <div class="skill-group__head"><span>待审查草稿 · pending_review</span><span>${reviewList.length}</span><i></i></div>
          <div class="skill-grid">${reviewList.map(cardHtml).join('')}</div>
        </div>`;
        return;
      }
      const total = groups.reduce((a, g) => a + ((g.skills || []).length), 0);
      if (cnt) cnt.textContent = total ? `${total} 条 · ${groups.length} 个领域` : '—';
      if (!total && !needMerge.length) {
        box.innerHTML = broken.length
          ? `<div class="empty"><b>技能文件有错</b><p>${esc(broken.join('；'))}</p></div>`
          : empty('还没有技能', '在工程根目录 skills/ 下放 *.json（schema: yuheng/skill@1），点刷新即可看到。');
        return;
      }
      let html = '';
      if (lockInfo && lockInfo.present && lockInfo.consistent === false) {
        html += `<div class="skill-note is-warn">skills.lock.json 与内置技能文件不一致：${esc((lockInfo.stale || []).join('；') || '需重算 lock')}（执行 skill.lock 可重算）</div>`;
      }
      if (needMerge.length) {
        html += `<div class="skill-group">
          <div class="skill-group__head"><span>合并候选 · need_merge</span><span>${needMerge.length}</span><i></i></div>
          ${needMerge.map((n) => `<div class="skill-merge-row">
            <div class="skill-note is-warn" style="margin:0;flex:1">${esc(n.a)} + ${esc(n.b)} · ${esc(n.reason || '同方向仅域不同')}（工具序列 ${esc(String(n.seq_sim))} / 占位符 ${esc(String(n.ph_sim))}）</div>
            <button class="btn btn--primary" type="button" data-merge="${esc(n.a + ',' + n.b)}">合并到 ${esc(n.a)}</button>
          </div>`).join('')}
        </div>`;
      }
      groups.forEach((g) => {
        const items = g.skills || [];
        if (!items.length) return;
        html += `<div class="skill-group">
          <div class="skill-group__head"><span>${esc(g.domain || 'generic')}</span><span>${items.length}</span><i></i></div>
          <div class="skill-grid">${items.map(cardHtml).join('')}</div>
        </div>`;
      });
      if (disabled.length) {
        html += `<div class="skill-group">
          <div class="skill-group__head"><span>策略禁用</span><span>${disabled.length}</span><i></i></div>
          <div class="skill-note is-warn">${esc(disabled.join('；'))}</div>
        </div>`;
      }
      if (broken.length) {
        html += `<div class="skill-group">
          <div class="skill-group__head"><span>broken · 非法（禁运行）</span><span>${broken.length}</span><i></i></div>
          <div class="skill-note is-warn">${esc(broken.join('；'))}</div>
        </div>`;
      }
      box.innerHTML = html;
    }

    function badgeOf(s) {
      if (s.legal === false) return '<span class="skill-badge is-bad">非法</span>';
      const lv = s.level || 'draft';
      const label = lv === 'builtin' ? '内置' : lv === 'official' ? '官方' : lv === 'community' ? '社区' : '草稿';
      const w = s.weight != null ? s.weight : 100;
      return `<span class="skill-badge${lv === 'builtin' ? ' is-builtin' : ''}">${label} · ${esc(String(w))}</span>`;
    }

    function cardHtml(s) {
      const on = cur && cur.id === s.id;
      const bad = s.ok === false || s.legal === false;
      const isPolicy = s.kind === 'policy';
      const amount = isPolicy
        ? `${(s.rules || []).length} 条规则`
        : `${s.steps_total != null ? s.steps_total : (s.steps || []).length} 步`;
      const doms = (s.domains || []).length > 1 ? ` · 域 ${s.domains.join(' / ')}` : '';
      const gmap = { builtin: '内置', external: '外部', draft: '草稿' };
      const gtag = gmap[s.group] || '';
      const rs = s.review_status === 'pending_review' ? '待审' : (s.review_status === 'rejected' ? '已驳回' : '');
      return `<button class="skill-card${on ? ' is-on' : ''}${bad ? ' is-bad' : ''}" type="button" data-skill="${esc(s.id)}">
        <span class="skill-card__top"><b>${esc(s.name || s.id)}</b><em>${esc(amount)}</em></span>
        <span class="skill-card__badges">${badgeOf(s)}${gtag ? `<span class="skill-badge">${esc(gtag)}</span>` : ''}${rs ? `<span class="skill-badge">${esc(rs)}</span>` : ''}<span class="skill-badge">${esc(s.kind || 'workflow')}</span>${doms ? `<span class="skill-badge">${esc(doms.slice(3))}</span>` : ''}</span>
        <p>${esc(s.summary || s.when || s.id)}</p>
      </button>`;
    }

    async function mergeNow(ids) {
      const ok = await confirmGate({
        title: '合并技能 · ' + ids,
        desc: '将把同 direction 且只差域/默认值的技能合并成一条：domains 取并集 + profiles + 别名；旧文件归档到 skills/_archive/，并重算 skills.lock.json。',
        detail: ids,
        okText: '确认合并',
      });
      if (!ok) return;
      const r = await api.post('/skill/merge', { ids });
      toast(`已合并为 ${r.merged_id} v${r.version}（${(r.domains || []).join(' / ')}）`, 'ok');
      await reload();
    }

    async function select(id, opts) {
      try {
        cur = await api.route('/skill?id=' + encodeURIComponent(id));
      } catch (e) {
        cur = null;
        renderDetail();
        renderForm();
        throw e;
      }
      inputs = {};
      (cur.inputs || []).forEach((i) => { inputs[i.name] = i.default || ''; });
      if (!(opts && opts.keep)) {
        const res = $('skillResult');
        if (res) res.innerHTML = '';
        skillTab('run');
      }
      renderList();
      renderDetail();
      renderForm();
    }

    function renderDetail() {
      const panel = $('skillDetailPanel');
      const box = $('skillDetail');
      const title = $('skillDetailTitle');
      const meta = $('skillDetailMeta');
      if (!panel || !box) return;
      if (!cur) {
        panel.hidden = true;
        box.innerHTML = '';
        return;
      }
      panel.hidden = false;
      if (title) title.textContent = cur.name || cur.id;
      if (meta) meta.textContent = `${cur.id} · v${cur.version || '0.1.0'}`;

      const tags = [`<span class="skill-tag">${esc(cur.domain || 'generic')}</span>`];
      tags.push(badgeOf(cur));
      tags.push(`<span class="skill-tag">${esc(cur.kind || 'workflow')}</span>`);
      if ((cur.domains || []).length > 1 || ((cur.domains || []).length === 1 && cur.domains[0] !== cur.domain)) {
        tags.push(`<span class="skill-tag">域 ${esc((cur.domains || []).join(' / '))}</span>`);
      }
      if (cur.direction) tags.push(`<span class="skill-tag">方向 ${esc(cur.direction)}</span>`);
      if (cur.source) tags.push(`<span class="skill-tag">来源 ${esc(cur.source)}</span>`);
      if (cur.author) tags.push(`<span class="skill-tag">作者 ${esc(cur.author)}</span>`);
      if ((cur.aliases || []).length) tags.push(`<span class="skill-tag is-ok">别名 ${esc((cur.aliases || []).join(' / '))}</span>`);
      if (cur.alias_of) tags.push(`<span class="skill-tag is-ok">别名 → ${esc(cur.alias_of)}</span>`);
      (cur.gates || []).forEach((g) => tags.push(`<span class="skill-tag">${esc(g)}</span>`));
      (cur.expects || []).forEach((p) => tags.push(`<span class="skill-tag">产物 ${esc(p)}</span>`));
      if (cur.kind !== 'policy') {
        tags.push(cur.writes
          ? '<span class="skill-tag is-warn">写操作 · 需批准</span>'
          : '<span class="skill-tag is-ok">只读</span>');
      }

      const problems = cur.problems || [];
      let html = '';
      if (cur.summary) html += `<p class="skill-summary">${esc(cur.summary)}</p>`;
      if (cur.when) html += `<p class="skill-summary" style="padding-top:0;color:var(--text-3)">触发：${esc(cur.when)}</p>`;
      html += `<div class="skill-tags">${tags.join('')}</div>`;
      // PC-21：导出 + 审查动作（仅草稿可审查）
      let acts = `<button class="ghost-btn ghost-btn--sm" type="button" data-sk-export="${esc(cur.id)}">导出 JSON</button>`;
      if (cur.group === 'draft') {
        acts += `<button class="ghost-btn ghost-btn--sm" type="button" data-sk-review="approve" data-sk-id="${esc(cur.id)}">通过审查</button>` +
          `<button class="ghost-btn ghost-btn--sm" type="button" data-sk-review="reject" data-sk-id="${esc(cur.id)}">驳回</button>`;
      }
      html += `<div class="skill-actions" style="margin-top:8px">${acts}</div>`;
      if (problems.length) html += `<div class="skill-note is-bad">${esc(problems.join('；'))}</div>`;
      if ((cur.errors || []).length) html += `<div class="skill-note is-bad">${esc((cur.errors || []).join('；'))}</div>`;
      if ((cur.warnings || []).length) html += `<div class="skill-note is-warn">${esc((cur.warnings || []).join('；'))}</div>`;

      if (cur.kind === 'policy') {
        html += `<div class="skill-note">policy 技能：行为约定，不绑定工具步骤；给用户的输出按这些规则执行。</div>`;
        html += `<div class="skill-steps">${(cur.rules || []).map((r, i) => `
          <div class="skill-step">
            <span class="skill-step__idx">${String(i + 1).padStart(2, '0')}</span>
            <span class="skill-step__body"><b style="white-space:normal;line-height:1.7;font-family:inherit;font-size:12px;font-weight:400">${esc(r)}</b></span>
          </div>`).join('')}</div>`;
        if ((cur.violations || []).length) {
          html += `<div class="skill-note is-warn"><b>违规示例（出现即判不合格）：</b>${(cur.violations || []).map((v) => `<div>· ${esc(v)}</div>`).join('')}</div>`;
        }
      } else {
        const steps = cur.steps || [];
        html += `<div class="skill-steps">${steps.map((st, i) => `
          <div class="skill-step${st.available === false ? ' is-off' : ''}" data-step="${esc(st.id)}">
            <span class="skill-step__idx">${String(i + 1).padStart(2, '0')}</span>
            <span class="skill-step__st"></span>
            <span class="skill-step__body">
              <b>${esc(st.tool)}${st.available === false ? ' · 工具缺失' : ''}</b>
              <span>${esc(st.desc || argsBrief(st.args) || '—')}</span>
            </span>
            <span class="skill-step__ms">${esc(st.on_error === 'continue' ? '失败可跳过' : '失败即停')}</span>
          </div>`).join('')}</div>`;
      }
      box.innerHTML = html;
    }

    function renderForm() {
      const box = $('skillForm');
      if (!box) return;
      if (!cur) {
        box.innerHTML = empty('未选技能', '先在左侧点一条技能，这里按它的输入契约生成表单。');
        return;
      }
      const ins = cur.inputs || [];
      const fields = ins.length
        ? ins.map((i) => `
          <div class="skill-input">
            <label><span>${esc(i.name)}${i.required ? ' · 必填' : ''}</span><b>${esc(i.type || 'string')}</b></label>
            <input type="text" data-input="${esc(i.name)}" value="${esc(inputs[i.name] || '')}"
              placeholder="${esc(i.default ? '默认 ' + i.default : (i.desc || ''))}" autocomplete="off" spellcheck="false">
            ${i.desc ? `<p>${esc(i.desc)}</p>` : ''}
          </div>`).join('')
        : `<div class="skill-note">这条技能没有输入，直接运行即可。</div>`;
      const note = cur.writes
        ? `<div class="skill-note is-warn">包含写 / 执行类步骤，点运行后会先弹确认。</div>`
        : `<div class="skill-note">只读技能：只调用查询类工具，不改动工程文件。</div>`;
      const bad = (cur.problems || []).length > 0;
      box.innerHTML = `<div class="skill-form">${note}${fields}
        <div class="skill-actions">
          <button class="btn btn--primary" type="button" id="skillRunBtn"${bad || running ? ' disabled' : ''}>
            <svg class="ico ico--sm"><use href="#i-play"></use></svg><span>${running ? '运行中…' : '运行技能'}</span>
          </button>
          <button class="ghost-btn" type="button" id="skillDryBtn"${bad || cur.kind === 'policy' ? ' disabled' : ''} title="只读步骤真调用，写/执行步骤跳过；不落盘不改文件">逐步试运行</button>
        </div>
      </div>`;
    }

    function paintDetailSteps(states) {
      $$('#skillDetail .skill-step').forEach((row) => {
        const dot = row.querySelector('.skill-step__st');
        if (!dot) return;
        const st = states[row.dataset.step];
        dot.className = 'skill-step__st' + (st ? ' is-' + st : '');
      });
    }

    async function run() {
      if (!cur || running) return;
      const body = { id: cur.id };
      (cur.inputs || []).forEach((i) => { body[i.name] = String(inputs[i.name] || '').trim(); });
      if (cur.writes) {
        const ok = await confirmGate({
          title: '运行技能 · ' + (cur.name || cur.id),
          desc: '这条技能包含写 / 执行类步骤，会在工程目录内产生文件或改动，请确认参数无误。',
          detail: (cur.steps || []).map((s, i) => `${i + 1}. ${s.tool} ${argsBrief(s.args)}`.trim()).join('\n'),
          okText: '批准并运行',
        });
        if (!ok) return;
      }
      const states = {};
      (cur.steps || []).forEach((s) => { states[s.id] = 'run'; });
      running = true;
      renderForm();
      paintDetailSteps(states);
      const t0 = Date.now();
      try {
        const r = await api.post('/skill/run', body);
        const spent = (Date.now() - t0) / 1000;
        const done = {};
        (r.steps || []).forEach((s) => { done[s.id] = s.ok ? 'ok' : 'bad'; });
        paintDetailSteps(done);
        renderRun(r, spent);
        toast(r.ok === false ? `技能失败：${r.failed_step || ''} ${r.error || ''}` : `技能完成 · ${r.seconds || spent}s`,
          r.ok === false ? 'bad' : 'ok');
      } catch (e) {
        $$('#skillDetail .skill-step').forEach((row) => {
          const dot = row.querySelector('.skill-step__st');
          if (dot) dot.className = 'skill-step__st';
        });
        const res = $('skillResult');
        if (res) res.innerHTML = `<div class="skill-note is-bad">${esc(e.message)}</div>`;
        showError(e, '运行技能');
      } finally {
        running = false;
        renderForm();
        skillTab('result');
      }
    }

    function renderRun(r, wall) {
      const box = $('skillResult');
      if (!box) return;
      const steps = r.steps || [];
      const arts = r.artifacts || [];
      const head = r.ok === false
        ? `<div class="skill-note is-bad">失败于 ${esc(r.failed_step || '?')}：${esc(r.error || '')}</div>`
        : `<div class="skill-note">${steps.length} 步全部完成 · ${esc(String(r.seconds != null ? r.seconds : wall))}s</div>`;
      const rows = steps.map((s, i) => `
        <div class="skill-step">
          <span class="skill-step__idx">${String(i + 1).padStart(2, '0')}</span>
          <span class="skill-step__st ${s.ok ? 'is-ok' : 'is-bad'}"></span>
          <span class="skill-step__body"><b>${esc(s.tool)}</b><span>${esc(s.ok ? brief(s.data, 110) : ((s.code || '') + ' · ' + (s.error || '')))}</span></span>
          <span class="skill-step__ms">${s.ms != null ? esc(String(s.ms)) + ' ms' : ''}</span>
        </div>`).join('');
      const artRows = arts.length
        ? `<div class="skill-steps" style="margin-top:10px">${arts.map((a) => `
          <div class="skill-step${a.exists ? '' : ' is-off'}">
            <span class="skill-step__st ${a.exists ? 'is-ok' : ''}"></span>
            <span class="skill-step__body"><b>${esc(a.path)}</b><span>${a.exists ? bytes(a.bytes) : '未生成'}</span></span>
          </div>`).join('')}</div>`
        : '';
      box.innerHTML = `<div class="skill-artifacts">${head}
        <div class="skill-steps">${rows}</div>${artRows}
        ${r.hint ? `<p class="skill-summary" style="padding-top:10px">${esc(r.hint)}</p>` : ''}
      </div>`;
    }

    /* ---------- PC-21：导入 / 导出 / 审查 / 逐步试运行 ---------- */
    function openImport() {
      const m = $('mSkillImport');
      if (!m) return;
      const out = $('skImportOut');
      if (out) { out.hidden = true; out.textContent = ''; }
      m.hidden = false;
      const ta = $('skImportText');
      if (ta) ta.focus();
    }

    async function doImport() {
      const ta = $('skImportText');
      const out = $('skImportOut');
      const text = (ta && ta.value || '').trim();
      if (!text) { toast('先粘贴技能 JSON，或从文件读取', 'bad'); return; }
      const rename = ($('skImportRename') && $('skImportRename').value || '').trim();
      const go = $('skImportGo');
      if (go) go.disabled = true;
      try {
        const r = await api.post('/skill/import', { json: text, rename });
        if (r && r.ok === false) {
          if (out) {
            out.hidden = false;
            out.className = 'plug-msg is-bad';
            out.textContent = '导入被拒（' + (r.code || 'invalid') + '）：\n' + (r.problems || []).map((p, i) => (i + 1) + '. ' + p).join('\n');
          }
          toast('校验未通过：见弹窗内的问题清单', 'bad');
          return;
        }
        if (out) { out.hidden = false; out.className = 'plug-msg is-ok'; out.textContent = `已导入到草稿区：${r.id}（weight ${r.weight}，待审查）`; }
        toast('已导入到草稿：' + r.id, 'ok');
        const m = $('mSkillImport');
        if (m) m.hidden = true;
        if (ta) ta.value = '';
        const rn = $('skImportRename'); if (rn) rn.value = '';
        await reload();
        try { await select(r.id); } catch (e) { /* ignore */ }
      } catch (e) {
        if (out) { out.hidden = false; out.className = 'plug-msg is-bad'; out.textContent = '导入失败：' + (e.message || e); }
        toast(e.message || '导入失败', 'bad');
      }
      if (go) go.disabled = false;
    }

    async function doExport(id) {
      const r = await api.route('/skill/export?id=' + encodeURIComponent(id));
      const blob = new Blob([r.json || '{}'], { type: 'application/json' });
      const a = document.createElement('a');
      a.href = URL.createObjectURL(blob);
      a.download = r.filename || (id + '.json');
      document.body.appendChild(a);
      a.click();
      setTimeout(() => { URL.revokeObjectURL(a.href); a.remove(); }, 400);
      toast('已导出 ' + (r.filename || id + '.json'), 'ok');
    }

    async function doReview(action, id) {
      const label = action === 'approve' ? '通过审查' : action === 'reject' ? '驳回草稿' : action;
      const ok = await confirmGate({ title: label + ' · ' + id, desc: '只修改草稿的 review_status（不搬移内置目录；内置技能随版本走 lock 校验）。', okText: '确认' });
      if (!ok) return;
      const r = await api.post('/skill/review', { action, id });
      toast(r.note || '已处理', 'ok');
      await reload();
    }

    async function dryRun() {
      if (!cur || running) return;
      const states = {};
      (cur.steps || []).forEach((s) => { states[s.id] = 'run'; });
      paintDetailSteps(states);
      const res = $('skillResult');
      if (res) res.innerHTML = `<div class="skill-note">逐步试运行中（只读步骤真调用，写/执行步骤跳过）…</div>`;
      skillTab('result');
      try {
        const q = new URLSearchParams({ id: cur.id });
        (cur.inputs || []).forEach((i) => { const v = String(inputs[i.name] || '').trim(); if (v) q.set(i.name, v); });
        const r = await api.route('/skill/dryrun?' + q.toString());
        if (r && r.ok === false && !Array.isArray(r.steps)) {
          if (res) res.innerHTML = `<div class="skill-note is-bad">${esc((r.problems || ['校验未通过']).join('；'))}</div>`;
          toast('试运行被拒：技能定义未通过校验', 'bad');
          return;
        }
        const done = {};
        (r.steps || []).forEach((s) => { done[s.id] = s.ok ? 'ok' : 'bad'; });
        paintDetailSteps(done);
        renderDry(r);
        toast(r.ok ? `试运行完成：执行 ${r.executed} 步，跳过 ${r.skipped} 步（写/执行）` : `试运行失败于 ${r.failed_step || ''}`, r.ok ? 'ok' : 'bad');
      } catch (e) {
        if (res) res.innerHTML = `<div class="skill-note is-bad">${esc(e.message)}</div>`;
        toast(e.message || '试运行失败', 'bad');
      }
    }

    function renderDry(r) {
      const box = $('skillResult');
      if (!box) return;
      const rows = (r.steps || []).map((s, i) => {
        const tag = s.skipped ? '<span class="state state--run">跳过</span>' : s.ok ? '<span class="state state--ok">ok</span>' : '<span class="state state--fail">fail</span>';
        const body = s.skipped
          ? esc(s.note || '写/执行步骤，试运行不执行')
          : (s.ok ? esc(String(s.data || '').slice(0, 260)) : `[${esc(s.code || 'error')}] ${esc(s.error || '')}`);
        return `<div class="skill-note" style="margin:6px 0"><b>${i + 1}. ${esc(s.id || '')} · ${esc(s.tool || '')}</b> ${tag} <span class="mono-label">${s.ms != null ? num(s.ms, 1) + ' ms' : ''}</span><div style="margin-top:4px;word-break:break-all;font-family:var(--font-mono);font-size:10.5px;line-height:1.6">${body}</div></div>`;
      }).join('');
      box.innerHTML = `<div class="skill-form">
        <div class="skill-note${r.ok ? '' : ' is-bad'}">试运行（dry-run）· 执行 ${r.executed || 0} 步 / 跳过 ${r.skipped || 0} 步 / 共 ${r.steps_total || 0} 步 · ${num(r.seconds, 2)}s${r.failed_step ? ' · 失败步 ' + esc(r.failed_step) : ''}</div>
        ${rows || '<div class="skill-note">没有步骤</div>'}
      </div>`;
    }

    return { activate, reload, select };
  })();

  /* ------------------------------ 通道中心 / 采购授权（S8） ------------------------------ */
  const ConnectorCenter = (function () {
    let data = null;
    let tab = 'channels';
    let wiz = null;
    let detail = null;
    let pricingAudit = null;
    let bound = false;
    let busy = false;
    let bomsLoaded = false;

    function byId(id) { return ((data && data.connectors) || []).find((c) => c.id === id) || null; }
    function fmtTime(v) { if (!v) return '—'; const s = String(v); return s.length >= 16 ? s.slice(0, 16).replace('T', ' ') : s; }
    function fmtTs(ts) {
      if (!ts) return '—';
      const d = new Date(Number(ts) * 1000);
      if (Number.isNaN(d.getTime())) return '—';
      const p = (x) => String(x).padStart(2, '0');
      return `${d.getMonth() + 1}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
    }
    function splitList(v) { return String(v || '').split(/[\n,，;；\s]+/).map((x) => x.trim()).filter(Boolean); }

    function stateBadge(c) {
      if (c.supported === false) return `<span class="cc-badge cc-badge--unsupported">不支持直接授权</span>`;
      const st = c.state || 'unconfigured';
      return `<span class="cc-badge cc-badge--${esc(st)}">${esc(c.state_label || st)}</span>`;
    }

    function cardHtml(c) {
      const tags = (c.capability_tags || []).map((t) => `<span class="cc-tag">${esc(t)}</span>`).join('');
      const last = c.last_activity_at ? `最后活动 ${fmtTime(c.last_activity_at)}` : '尚未使用';
      const scope0 = (c.scopes || [])[0] || '';
      const ops = [];
      if (!c.supported) {
        ops.push(`<button type="button" class="cc-btn" data-cc-act="alts" data-cc-id="${esc(c.id)}">用替代方案</button>`);
      } else {
        const st = c.state || 'unconfigured';
        const label = st === 'connected' ? '重新连接' : ((st === 'revoked' || st === 'unconfigured') ? '连接' : '继续配置');
        ops.push(`<button type="button" class="cc-btn cc-btn--primary" data-cc-act="wizard" data-cc-id="${esc(c.id)}">${label}</button>`);
        if (st !== 'unconfigured' && st !== 'revoked') {
          ops.push(`<button type="button" class="cc-btn" data-cc-act="test" data-cc-id="${esc(c.id)}">测试</button>`);
        }
        if (st !== 'unconfigured') {
          ops.push(`<button type="button" class="cc-btn" data-cc-act="detail" data-cc-id="${esc(c.id)}">管理</button>`);
        }
        if (st !== 'unconfigured') {
          ops.push(`<button type="button" class="cc-btn cc-btn--danger" data-cc-act="revoke" data-cc-id="${esc(c.id)}">断开</button>`);
        }
      }
      const meta = c.supported === false ? `
        <div class="cc-msg cc-msg--warn">${esc(c.unsupported_reason || '暂不支持直接授权')}</div>
        <div class="cc-note">替代方案：</div>
        <ul class="cc-alt">${(c.alternatives || []).map((x) => `<li>${esc(x)}</li>`).join('')}</ul>
      ` : `
        <div class="cc-card__meta">
          <span>权限：${esc(scope0)}</span>
          <span>${esc(last)}${c.has_secret ? ' · 密钥已配置（只写不读）' : (c.state === 'unconfigured' ? '' : ' · 无需密钥')}</span>
        </div>`;
      return `<div class="cc-card${c.supported === false ? ' is-unsupported' : ''}" data-cc-card="${esc(c.id)}">
        <div class="cc-card__top"><b>${esc(c.name)}</b>${stateBadge(c)}</div>
        <p class="cc-card__sum">${esc(c.summary || '')}</p>
        <div class="cc-tags">${tags}${c.mode && c.supported ? `<span class="cc-tag">${esc(c.mode_label || c.mode)}</span>` : ''}</div>
        ${meta}
        <div class="cc-card__ops">${ops.join('')}</div>
      </div>`;
    }

    function renderChannels() {
      const grid = $('ccChannelGrid');
      if (!grid) return;
      if (!data) { grid.innerHTML = `<div class="cc-note">读取通道平台…</div>`; return; }
      const list = (data.connectors || []).filter((c) => c.group === 'channel');
      const ext = (data.connectors || []).filter((c) => c.group === 'extension');
      grid.innerHTML = list.map(cardHtml).join('') +
        (ext.length ? `<div class="cc-note" style="grid-column:1/-1">扩展适配位：${ext.map((c) => `${esc(c.name)}（${esc(c.state_label)}）`).join(' · ')} — 供后续用户身份授权复用</div>` : '');
      renderWizard();
      renderDetail();
    }

    function renderPricing() {
      const grid = $('ccPricingGrid');
      if (!grid) return;
      if (!data) { grid.innerHTML = `<div class="cc-note">读取采购平台…</div>`; return; }
      const list = (data.connectors || []).filter((c) => c.group === 'pricing');
      grid.innerHTML = list.map(cardHtml).join('');
      renderWizard();
      renderDetail();
      renderPricingAudit();
    }

    function renderPricingAudit() {
      const box = $('ccPricingAudit');
      if (!box) return;
      const entries = (pricingAudit && pricingAudit.entries) || [];
      if (!entries.length) { box.hidden = true; box.innerHTML = ''; return; }
      box.hidden = false;
      const rows = entries.slice(0, 20).map((e) => {
        const ok = e.ok === true ? '成功' : (e.ok === false ? '失败' : '—');
        const cached = e.cache_hit === true ? '命中' : (e.cache_hit === false ? '联网' : '—');
        return `<tr>
          <td>${esc(fmtTs(e.ts))}</td>
          <td>${esc(e.action || '')}</td>
          <td>${esc(e.provider || e.bom || '')}</td>
          <td>${esc(e.q || '')}</td>
          <td>${esc(cached)}</td>
          <td>${esc(ok)}${e.error ? ' · ' + esc(e.error) : ''}${e.count != null ? ' · ' + num(e.count, 0) + ' 条' : ''}</td>
        </tr>`;
      }).join('');
      box.innerHTML = `<div class="cc-sec">采购审计（查询词 / 时间 / 是否命中缓存）</div>
        <div class="cc-table-wrap"><table class="cc-table">
          <thead><tr><th>时间</th><th>动作</th><th>平台 / BOM</th><th>查询词</th><th>缓存</th><th>结果</th></tr></thead>
          <tbody>${rows}</tbody>
        </table></div>`;
    }

    function renderMatrix() {
      const box = $('ccMatrix');
      if (!box) return;
      if (!data) { box.innerHTML = `<div class="cc-note">读取能力矩阵…</div>`; return; }
      const rows = (data.matrix || []).map((m) => `<tr>
        <td><b>${esc(m.name || m.id)}</b></td>
        <td>${esc(m.can || '')}</td>
        <td>${esc(m.capabilities || '')}</td>
        <td>${esc(m.cannot || '')}</td>
        <td>${esc(m.strategy || '')}</td>
      </tr>`).join('');
      const side = data.sidecar || {};
      box.innerHTML = `<div class="cc-sec">平台能力矩阵（通道）</div>
        <div class="cc-table-wrap"><table class="cc-table">
          <thead><tr><th>平台</th><th>可做</th><th>能力</th><th>做不到 / 边界</th><th>首版策略</th></tr></thead>
          <tbody>${rows}</tbody>
        </table></div>
        <div class="cc-msg ${side.running ? 'cc-msg--ok' : (side.available ? 'cc-msg--warn' : 'cc-msg--warn')}">
          飞书长连接 sidecar：${side.running ? '在线' : (side.available ? '已安装未运行' : '未安装')} · ${esc(side.note || '')}
        </div>
        <div class="cc-note">完整说明见 docs/平台能力矩阵.md。采购平台边界：只读价格/MOQ/交期，不写爬虫、不做自动下单/支付。</div>
        <details class="cc-help" style="margin-top:10px">
          <summary style="cursor:pointer;color:var(--accent);font-size:12px">不知道怎么申请/配置？把这段提示词发给你自己的 AI Agent，让它一步步带你弄</summary>
          <textarea readonly onclick="this.focus();this.select()" rows="7" style="width:100%;margin-top:8px;font-size:12px;line-height:1.6;background:var(--surface-2,#14161b);color:var(--text-2,#b9bfc9);border:1px solid var(--border,#262a33);border-radius:8px;padding:8px 10px;resize:vertical">我是玉衡（YUHENG）的本地用户，想配置飞书或采购平台连接器。请你作为我的 AI 助手，一步步带我完成：
1) 告诉我该去哪个平台的哪个页面申请（飞书：群自定义机器人 Webhook，或企业自建应用 App ID/Secret；采购：立创 / 1688 / 京东开放平台，或直接准备一份 CSV 报价单）；
2) 每一步我该点什么、要申请哪些最小权限（只要收发消息/卡片回调，或只读价格/MOQ/交期；不要通讯录、文档、订单、支付权限）；
3) 拿到凭证后，让我打开玉衡「通道中心 → 对应平台 → 开始配置」，把凭证填进去并点「测试」；
4) 提醒我：凭证只存本机（Windows DPAPI，只写不读），不要粘贴到聊天记录、截图或代码仓库。
不要替我自动登录、扫码或爬取个人账号数据；平台不支持直接授权时（如抖音个人号没有机器人 API），请直接告诉我替代方案。</textarea>
          <div class="cc-note" style="margin-top:6px">点一下文本框即可全选复制。平台不支持的授权（如抖音个人号机器人）不会放假开关，会直接说明替代方案。</div>
        </details>`;
    }

    function renderTabs() {
      $$('#ccTabs [data-cc-tab]').forEach((b) => b.classList.toggle('is-on', b.dataset.ccTab === tab));
      $$('#connectorCenter > .cc__view').forEach((v) => { v.hidden = v.dataset.ccView !== tab; });
      if (tab === 'channels') renderChannels();
      if (tab === 'pricing') renderPricing();
      if (tab === 'matrix') renderMatrix();
      if (tab === 'bom') renderBom();
    }

    async function refreshData() {
      data = await api.route('/connectors');
      const hint = $('ccStoreHint');
      if (hint && data && data.secrets_store) {
        hint.textContent = `密钥 ${data.secrets_store.backend} · 只写不读 · ${data.secrets_store.file}`;
      }
    }

    async function load(force) {
      try { await refreshData(); } catch (e) { showError(e, '读取连接器'); if (!data) return; }
      renderTabs();
      if (tab === 'pricing') await loadPricingAudit();
      if (tab === 'bom') await loadBoms(force);
    }

    async function loadPricingAudit() {
      try { pricingAudit = await api.route('/pricing/audit?limit=20'); } catch (e) { pricingAudit = null; }
      renderPricingAudit();
    }

    function switchTab(name) {
      tab = name;
      renderTabs();
      if (name === 'pricing') loadPricingAudit();
      if (name === 'bom' && !bomsLoaded) loadBoms();
    }

    /* ------------------------------ 授权向导 ------------------------------ */

    const STEP_NAMES = ['① 选方式', '② 平台指引', '③ 填凭证/回调', '④ 测试发送', '⑤ 白名单/完成'];

    function wizEl() { return wiz && wiz.group === 'pricing' ? $('ccPricingWizard') : $('ccChannelWizard'); }
    function detailEl() { return detail && detail.group === 'pricing' ? $('ccPricingDetail') : $('ccChannelDetail'); }

    function openWizard(id) {
      const c = byId(id);
      if (!c) return;
      if (!c.supported) { toast(c.unsupported_reason || '该平台不支持直接授权', 'warn'); return; }
      const nonSecret = {};
      const cfg = c.config || {};
      (c.fields || []).forEach((f) => {
        if (!f.secret && cfg[f.name] != null && cfg[f.name] !== '') nonSecret[f.name] = String(cfg[f.name]);
      });
      wiz = {
        group: c.group === 'pricing' ? 'pricing' : 'channel',
        id,
        step: 1,
        mode: c.mode || c.default_mode || '',
        form: nonSecret,
        connectRes: null,
        testRes: null,
        testOk: false,
        error: '',
        testError: '',
        authorizeUrl: '',
        testQ: 'test',
        whitelist: {
          chats: ((c.whitelist && c.whitelist.chats) || []).join('\n'),
          users: ((c.whitelist && c.whitelist.users) || []).join('\n'),
          tenants: ((c.whitelist && c.whitelist.tenants) || []).join('\n'),
        },
      };
      detail = null;
      renderDetail();
      if (wiz.group === 'pricing') switchTab('pricing');
      renderWizard();
      const el = wizEl();
      if (el && !el.hidden) el.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
      else renderChannels();
    }

    function closeWizard() { wiz = null; renderWizard(); renderDetail(); }

    function wizStepsHtml() {
      return `<div class="cc-steps">${STEP_NAMES.map((n, i) => {
        const k = i + 1;
        const cls = k === wiz.step ? 'is-on' : (k < wiz.step ? 'is-done' : '');
        return `<span class="cc-step ${cls}">${esc(n)}</span>`;
      }).join('')}</div>`;
    }

    function fieldsHtml(c) {
      const fs = (c.fields || []).filter((f) => !f.mode || f.mode === wiz.mode);
      if (!fs.length) return `<div class="cc-note">该方式无需填写凭证，直接点「下一步」。</div>`;
      const has = (n) => (c.secret_fields || []).indexOf(n) >= 0;
      return `<div class="cc-fields">${fs.map((f) => {
        const val = f.secret ? '' : (wiz.form[f.name] != null ? wiz.form[f.name] : (f.default || ''));
        const ph = f.secret && has(f.name) ? '已配置（留空表示不改）' : (f.placeholder || '');
        const req = f.required ? ' <b>*</b>' : '';
        let input;
        if (f.kind === 'select' && f.name === 'security') {
          const cur = val || 'ssl';
          input = `<select data-cc-field="${esc(f.name)}" data-cc-secret="${f.secret ? '1' : '0'}">
            <option value="ssl" ${cur === 'ssl' ? 'selected' : ''}>ssl（465 隐式 TLS）</option>
            <option value="starttls" ${cur === 'starttls' ? 'selected' : ''}>starttls（587）</option>
            <option value="plain" ${cur === 'plain' ? 'selected' : ''}>plain（25 / 本地 mock）</option>
          </select>`;
        } else {
          input = `<input type="${f.secret ? 'password' : (f.kind === 'number' ? 'number' : 'text')}" data-cc-field="${esc(f.name)}" data-cc-secret="${f.secret ? '1' : '0'}" value="${esc(val)}" placeholder="${esc(ph)}" autocomplete="${f.secret ? 'new-password' : 'off'}">`;
        }
        return `<label class="cc-field"><span>${esc(f.label)}${req}</span>${input}<em>${f.secret ? '只写不读，提交后不再回显 · ' : ''}${esc(f.help || '')}</em></label>`;
      }).join('')}</div>`;
    }

    function stepBodyHtml(c) {
      const step = wiz.step;
      if (step === 1) {
        const opts = (c.modes || []).map((m) => {
          const disabled = c.id === 'wecom' && m.id === 'app_credentials';
          return `<label class="cc-field" style="flex-direction:row;align-items:flex-start;gap:8px;padding:8px 10px;border:1px solid var(--line);border-radius:7px;cursor:${disabled ? 'not-allowed' : 'pointer'}">
            <input type="radio" name="ccMode" value="${esc(m.id)}" ${m.id === wiz.mode ? 'checked' : ''} ${disabled ? 'disabled' : ''} style="width:auto;margin-top:2px">
            <span style="flex:1"><b style="font-weight:500;color:var(--text)">${esc(m.label)}</b><br><em>auth_mode = ${esc(m.auth_mode)}${disabled ? ' · 需可信域名/桥接，首版不启用' : ''}</em></span>
          </label>`;
        }).join('');
        return `<div class="cc-sec">第 1 步 · 选择授权方式</div>
          <p class="cc-card__sum">${esc(c.summary || '')}</p>
          <div class="cc-list">${opts}</div>
          ${c.id === 'feishu' ? `<div class="cc-note">路径 A（Webhook）最快，只需群机器人地址；路径 B（自建应用）可收群消息与按钮回调，需要运行长连接 sidecar。</div>` : ''}
          <div class="cc-actions"><button type="button" class="cc-btn cc-btn--primary" data-cc-wiz="next">下一步</button><button type="button" class="cc-btn" data-cc-wiz="cancel">取消</button></div>`;
      }
      if (step === 2) {
        const scopes = (c.scopes || []).map((s) => `<li>${esc(s)}</li>`).join('');
        return `<div class="cc-sec">第 2 步 · 平台操作指引与权限清单</div>
          <div class="cc-guide">${esc(c.guide || '')}</div>
          <div class="cc-note">将申请的权限（最小集）：</div>
          <ul class="cc-alt">${scopes}</ul>
          ${c.sidecar_required ? `<div class="cc-msg cc-msg--warn">自建应用的入站事件与按钮回调需要可选 sidecar（yuheng-feishu.exe）；未安装时仅路径 A Webhook 可用。</div>` : ''}
          ${c.docs_url ? `<div class="cc-note">官方文档：<a href="${esc(c.docs_url)}" target="_blank" rel="noopener" style="color:var(--accent)">${esc(c.docs_url)}</a></div>` : ''}
          <div class="cc-actions"><button type="button" class="cc-btn" data-cc-wiz="back">上一步</button><button type="button" class="cc-btn cc-btn--primary" data-cc-wiz="next">下一步</button></div>`;
      }
      if (step === 3) {
        return `<div class="cc-sec">第 3 步 · 填写凭证 / 回调信息</div>
          ${wiz.group === 'pricing' ? `<div class="cc-note">属于你自己的凭证（不内置任何组织或平台的共享 key）；凭证提交后只写不读。</div>` : `<div class="cc-note">密码框提交后不再回显；任何页面都不显示明文密钥。</div>`}
          ${fieldsHtml(c)}
          <div id="ccWizErr">${wiz.error ? `<div class="cc-msg cc-msg--err">${esc(wiz.error)}</div>` : ''}</div>
          <div class="cc-actions">
            <button type="button" class="cc-btn" data-cc-wiz="back">上一步</button>
            <button type="button" class="cc-btn cc-btn--primary" data-cc-wiz="submit" ${busy ? 'disabled' : ''}>${busy ? '保存中…' : (registryAuth(c) === 'oauth2_pkce' ? '生成授权链接' : '保存并继续')}</button>
          </div>
          <div class="cc-note">提交成功不代表已连接：下一步必须测试通过才会显示「已连接」。</div>`;
      }
      if (step === 4) {
        if (registryAuth(c) === 'oauth2_pkce') {
          const ok = wiz.testOk;
          return `<div class="cc-sec">第 4 步 · OAuth 授权回调</div>
            ${wiz.authorizeUrl ? `<div class="cc-note">打开授权链接完成登录授权（state 5 分钟内有效）：</div>
              <div class="cc-msg cc-msg--warn" style="word-break:break-all"><a href="${esc(wiz.authorizeUrl)}" target="_blank" rel="noopener" style="color:var(--accent)">${esc(wiz.authorizeUrl)}</a></div>` : ''}
            <div class="cc-fields">
              <label class="cc-field"><span>回调 state</span><input type="text" data-cc-cb="state" value="${esc(wiz.cbState || '')}" placeholder="授权回调里的 state"></label>
              <label class="cc-field"><span>回调 code</span><input type="text" data-cc-cb="code" value="${esc(wiz.cbCode || '')}" placeholder="授权回调里的 code"></label>
            </div>
            ${ok ? `<div class="cc-msg cc-msg--ok">${esc((wiz.testRes && wiz.testRes.note) || '授权回调校验通过，已连接')}</div>` : ''}
            ${wiz.testError ? `<div class="cc-msg cc-msg--err">${esc(wiz.testError)}</div>` : ''}
            <div class="cc-actions">
              <button type="button" class="cc-btn" data-cc-wiz="back">上一步</button>
              <button type="button" class="cc-btn cc-btn--primary" data-cc-wiz="callback" ${busy ? 'disabled' : ''}>提交回调 state/code</button>
              <button type="button" class="cc-btn cc-btn--primary" data-cc-wiz="next" ${wiz.testOk ? '' : 'disabled'}>下一步</button>
            </div>`;
        }
        const res = wiz.testRes;
        const inner = res ? (res.result || res) : null;
        const okNote = inner && (inner.note || '测试通过，已连接');
        const offers = inner && Array.isArray(inner.offers) ? inner.offers : [];
        return `<div class="cc-sec">第 4 步 · 测试发送 / 测试查询</div>
          ${wiz.group === 'pricing' ? `<div class="cc-fields"><label class="cc-field"><span>测试查询一个型号/料号</span><input type="text" data-cc-testq value="${esc(wiz.testQ || 'test')}" placeholder="如 STM32F405RGT6"><em>只发这一次只读查询；不缓存、不下单</em></label></div>` : `<div class="cc-note">${c.id === 'feishu' && wiz.mode === 'webhook' ? '将发送一张带「打开玉衡」链接按钮的测试交互卡片。' : (c.id === 'feishu' ? '将发送一张带「批准 / 拒绝 / 打开玉衡」按钮的测试交互卡片（按钮回调需 sidecar）。' : '将发送一条测试消息；失败不会显示已连接。')}</div>`}
          ${wiz.error ? `<div class="cc-msg cc-msg--err">${esc(wiz.error)}</div>` : ''}
          ${wiz.testError ? `<div class="cc-msg cc-msg--err">测试失败：${esc(wiz.testError)}</div>` : ''}
          ${wiz.testOk && inner ? `<div class="cc-msg cc-msg--ok">${esc(okNote)}${inner.sent ? '（' + esc(inner.sent) + '）' : ''}${inner.count != null ? ' · ' + num(inner.count, 0) + ' 条报价' : ''}</div>
            ${offers.length ? `<div class="cc-table-wrap"><table class="cc-table"><thead><tr><th>型号</th><th>名称</th><th>价格</th><th>MOQ</th><th>交期</th><th>供应商</th></tr></thead><tbody>${offers.map((o) => `<tr><td>${esc(o.mpn || '')}</td><td>${esc(o.name || '')}</td><td>${o.price != null ? esc(String(o.price)) : '—'} ${esc(o.currency || '')}</td><td>${o.moq != null ? esc(String(o.moq)) : '—'}</td><td>${o.lead_time_days != null ? esc(String(o.lead_time_days)) : '—'}</td><td>${esc(o.supplier || '—')}</td></tr>`).join('')}</tbody></table></div>` : ''}` : ''}
          <div class="cc-actions">
            <button type="button" class="cc-btn" data-cc-wiz="back">上一步</button>
            <button type="button" class="cc-btn cc-btn--primary" data-cc-wiz="test" ${busy ? 'disabled' : ''}>${busy ? '测试中…' : (wiz.group === 'pricing' ? '测试查一个件' : '发送测试')}</button>
            <button type="button" class="cc-btn cc-btn--primary" data-cc-wiz="next" ${wiz.testOk ? '' : 'disabled'}>下一步</button>
          </div>
          <div class="cc-note">当前状态：${esc(c.state_label || c.state)}${wiz.testOk ? '（测试通过）' : '（未通过测试前不会标为已连接）'}</div>`;
      }
      // step 5
      const wl = c.capabilities && (c.capabilities.inbound || c.id === 'feishu' || c.id === 'webhook') && wiz.group === 'channel';
      return `<div class="cc-sec">第 5 步 · 白名单 / 完成</div>
        ${wl ? `<div class="cc-note">只监听白名单里的群/用户（留空 = 不限制；配置后不匹配会被拒绝）。</div>
          <div class="cc-fields">
            <label class="cc-field"><span>监听群 chat_id</span><textarea data-cc-wl="chats" placeholder="一行一个；如 oc_xxxx">${esc(wiz.whitelist.chats || '')}</textarea></label>
            <label class="cc-field"><span>监听用户 open_id</span><textarea data-cc-wl="users" placeholder="一行一个；如 ou_xxxx">${esc(wiz.whitelist.users || '')}</textarea></label>
            <label class="cc-field"><span>租户 tenant_id（可选）</span><textarea data-cc-wl="tenants" placeholder="一行一个">${esc(wiz.whitelist.tenants || '')}</textarea></label>
          </div>` : `<div class="cc-msg cc-msg--ok">${esc(c.name)} 已连接。可在「管理」里查看权限、脱敏事件日志、重测与断开。</div>`}
        ${wiz.error ? `<div class="cc-msg cc-msg--err">${esc(wiz.error)}</div>` : ''}
        <div class="cc-actions">
          <button type="button" class="cc-btn" data-cc-wiz="back">上一步</button>
          <button type="button" class="cc-btn cc-btn--primary" data-cc-wiz="finish" ${busy ? 'disabled' : ''}>${busy ? '保存中…' : '完成'}</button>
        </div>`;
    }

    function registryAuth(c) {
      const m = (c.modes || []).find((x) => x.id === wiz.mode);
      return (m && m.auth_mode) || c.auth_mode || '';
    }

    function renderWizard() {
      const chEl = $('ccChannelWizard');
      const prEl = $('ccPricingWizard');
      if (!wiz) { if (chEl) { chEl.hidden = true; chEl.innerHTML = ''; } if (prEl) { prEl.hidden = true; prEl.innerHTML = ''; } return; }
      const c = byId(wiz.id);
      const el = wizEl();
      if (!c || !el) return;
      const other = wiz.group === 'pricing' ? chEl : prEl;
      if (other) { other.hidden = true; other.innerHTML = ''; }
      el.hidden = false;
      el.innerHTML = `<div class="cc-wiz__head"><b>${esc(c.name)} · 授权向导</b><span class="cc-badge cc-badge--${esc(c.state || 'unconfigured')}">${esc(c.state_label || c.state)}</span></div>
        ${wizStepsHtml()}${stepBodyHtml(c)}`;
    }

    /* ------------------------------ 详情 ------------------------------ */

    function openDetail(id) {
      const c = byId(id);
      if (!c) return;
      detail = { group: c.group === 'pricing' ? 'pricing' : 'channel', id };
      if (wiz) { wiz = null; renderWizard(); }
      if (detail.group === 'pricing') switchTab('pricing');
      renderDetail();
      const el = detailEl();
      if (el && !el.hidden) el.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    }

    function closeDetail() { detail = null; renderDetail(); }

    function renderDetail() {
      const chEl = $('ccChannelDetail');
      const prEl = $('ccPricingDetail');
      if (!detail) { if (chEl) { chEl.hidden = true; chEl.innerHTML = ''; } if (prEl) { prEl.hidden = true; prEl.innerHTML = ''; } return; }
      const c = byId(detail.id);
      const el = detailEl();
      if (!c || !el) return;
      const other = detail.group === 'pricing' ? chEl : prEl;
      if (other) { other.hidden = true; other.innerHTML = ''; }
      el.hidden = false;
      const wl = c.whitelist || {};
      const evs = (c.events || []).slice().reverse();
      const evHtml = evs.length ? evs.map((e) => `<div class="cc-ev"><em>${esc(fmtTime(e.at))}</em><em>${esc(e.kind || '')}</em><span>${esc(e.summary || '')}</span></div>`).join('') : `<div class="cc-note">暂无脱敏事件日志</div>`;
      const side = c.sidecar ? `<dt>sidecar</dt><dd>${c.sidecar.running ? '在线' : (c.sidecar.available ? '已安装未运行' : '未安装')} · ${esc(c.sidecar.note || '')}</dd>` : '';
      const pricingBits = detail.group === 'pricing' ? `<dt>缓存</dt><dd>TTL ${num(c.cache_ttl_hours != null ? c.cache_ttl_hours : 24, 0)}h · 已有 ${num((c.cache && c.cache.entries) || 0, 0)} 条缓存</dd>
        <dt>限流</dt><dd>${num((c.rate_limit && c.rate_limit.per_min) || 20, 0)} 次/分钟 · ${num((c.rate_limit && c.rate_limit.per_day) || 500, 0)} 次/日</dd>
        <dt>权限边界</dt><dd>只读价格/MOQ/交期 · 不自动下单/支付（auto_order=${c.auto_order === true ? 'true' : 'false'}）</dd>` : '';
      el.innerHTML = `<div class="cc-wiz__head"><b>${esc(c.name)} · 连接详情</b><div class="cc-actions"><span class="cc-badge cc-badge--${esc(c.state || 'unconfigured')}">${esc(c.state_label || c.state)}</span><button type="button" class="cc-btn" data-cc-act="close-detail">关闭</button></div></div>
        <dl class="cc-kv">
          <dt>授权方式</dt><dd>${esc(c.mode_label || c.mode || '—')} <span style="color:var(--text-3)">（${esc(c.auth_mode || '')}）</span></dd>
          <dt>密钥</dt><dd>${c.has_secret ? '已配置：' + esc((c.secret_fields || []).join(' / ')) + '（只写不读，不回显）' : '未配置 / 无需密钥'}</dd>
          <dt>最后活动</dt><dd>${esc(fmtTime(c.last_activity_at))}</dd>
          <dt>连接时间</dt><dd>${esc(fmtTime(c.connected_at_text))}</dd>
          ${c.last_error ? `<dt>最近错误</dt><dd><span style="color:#ff8a80">${esc(c.last_error)}</span>${c.error_code ? '（' + esc(c.error_code) + '）' : ''}</dd>` : ''}
          ${side}${pricingBits}
        </dl>
        <div class="cc-sec">权限清单（最小集）</div>
        <ul class="cc-alt">${(c.scopes || []).map((s) => `<li>${esc(s)}</li>`).join('')}</ul>
        ${detail.group === 'channel' ? `<div class="cc-sec">白名单</div>
          <div class="cc-fields">
            <label class="cc-field"><span>监听群 chat_id</span><textarea data-cc-wl="chats" placeholder="一行一个">${esc((wl.chats || []).join('\n'))}</textarea></label>
            <label class="cc-field"><span>监听用户 open_id</span><textarea data-cc-wl="users" placeholder="一行一个">${esc((wl.users || []).join('\n'))}</textarea></label>
            <label class="cc-field"><span>租户 tenant_id</span><textarea data-cc-wl="tenants" placeholder="一行一个">${esc((wl.tenants || []).join('\n'))}</textarea></label>
          </div>
          <div class="cc-actions"><button type="button" class="cc-btn" data-cc-act="save-wl" data-cc-id="${esc(c.id)}">保存白名单</button></div>` : ''}
        <div class="cc-sec">脱敏事件日志（最近 30 条）</div>
        <div class="cc-list">${evHtml}</div>
        <div class="cc-actions">
          <button type="button" class="cc-btn cc-btn--primary" data-cc-act="retest" data-cc-id="${esc(c.id)}">重新测试</button>
          <button type="button" class="cc-btn" data-cc-act="wizard" data-cc-id="${esc(c.id)}">重新连接</button>
          <button type="button" class="cc-btn cc-btn--danger" data-cc-act="revoke" data-cc-id="${esc(c.id)}">断开连接</button>
        </div>
        <div class="cc-note">断开后会清除 DPAPI 密钥，不再发送/接收；历史脱敏日志保留。</div>`;
    }

    /* ------------------------------ 动作 ------------------------------ */

    async function doTest(id) {
      try {
        const r = await api.post('/connectors/' + encodeURIComponent(id) + '/test', {});
        const res = r.result || {};
        toast('测试通过：' + (res.note || '连接正常'), 'ok');
      } catch (e) { showError(e, '测试连接'); }
      await load();
    }

    async function doRevoke(id) {
      const c = byId(id);
      if (!window.confirm(`确定断开「${c ? c.name : id}」？\n断开后会清除 DPAPI 密钥，不再发送消息/接收事件/刷新价格（历史日志保留）。`)) return;
      try {
        await api.post('/connectors/' + encodeURIComponent(id) + '/revoke', {});
        toast('已断开并清除密钥', 'ok');
        if (detail && detail.id === id) detail = null;
        if (wiz && wiz.id === id) wiz = null;
        await load();
      } catch (e) { showError(e, '断开连接'); }
    }

    async function saveWhitelist(id) {
      const c = byId(id);
      const el = detailEl();
      if (!c || !el) return;
      const getv = (k) => { const n = el.querySelector(`[data-cc-wl="${k}"]`); return n ? n.value : ''; };
      const whitelist = { chats: splitList(getv('chats')), users: splitList(getv('users')), tenants: splitList(getv('tenants')) };
      try {
        await api.post('/connectors/' + encodeURIComponent(id) + '/connect', { mode: c.mode, whitelist });
        toast('白名单已保存', 'ok');
        await load();
      } catch (e) { showError(e, '保存白名单'); }
    }

    async function wizSubmit() {
      if (busy || !wiz) return;
      const c = byId(wiz.id);
      const el = wizEl();
      if (!c || !el) return;
      const payload = { mode: wiz.mode };
      $$('[data-cc-field]', el).forEach((inp) => {
        const name = inp.dataset.ccField;
        const val = String(inp.value || '').trim();
        const secret = inp.dataset.ccSecret === '1';
        if (secret) { if (val) payload[name] = val; }
        else { payload[name] = val; wiz.form[name] = val; }
      });
      busy = true; wiz.error = ''; renderWizard();
      try {
        const r = await api.post('/connectors/' + encodeURIComponent(wiz.id) + '/connect', payload);
        wiz.connectRes = r;
        wiz.authorizeUrl = r.authorize_url || '';
        wiz.step = 4;
        wiz.testOk = false; wiz.testRes = null; wiz.testError = '';
        await refreshData();
      } catch (e) {
        wiz.error = e.message || '提交失败';
      }
      busy = false;
      renderTabs();
      renderWizard();
    }

    async function wizTest() {
      if (busy || !wiz) return;
      const el = wizEl();
      const qInp = el && el.querySelector('[data-cc-testq]');
      if (qInp) wiz.testQ = qInp.value.trim() || 'test';
      busy = true; wiz.error = ''; wiz.testError = ''; renderWizard();
      try {
        const payload = wiz.group === 'pricing' ? { q: wiz.testQ || 'test' } : {};
        const r = await api.post('/connectors/' + encodeURIComponent(wiz.id) + '/test', payload);
        wiz.testOk = true; wiz.testRes = r;
        await refreshData();
      } catch (e) {
        wiz.testOk = false; wiz.testRes = null; wiz.testError = e.message || '测试失败';
      }
      busy = false;
      renderTabs();
      renderWizard();
    }

    async function wizCallback() {
      if (busy || !wiz) return;
      const el = wizEl();
      const sv = el && el.querySelector('[data-cc-cb="state"]');
      const cv = el && el.querySelector('[data-cc-cb="code"]');
      wiz.cbState = sv ? sv.value.trim() : '';
      wiz.cbCode = cv ? cv.value.trim() : '';
      busy = true; wiz.testError = ''; renderWizard();
      try {
        const r = await api.post('/connectors/' + encodeURIComponent(wiz.id) + '/callback', { state: wiz.cbState, code: wiz.cbCode });
        wiz.testOk = true; wiz.testRes = r;
        await refreshData();
      } catch (e) {
        wiz.testOk = false; wiz.testRes = null; wiz.testError = e.message || '回调失败';
      }
      busy = false;
      renderTabs();
      renderWizard();
    }

    async function wizFinish() {
      if (busy || !wiz) return;
      const c = byId(wiz.id);
      const el = wizEl();
      if (!c) { closeWizard(); return; }
      busy = true; wiz.error = ''; renderWizard();
      try {
        if (wiz.group === 'channel') {
          const getv = (k) => { const n = el && el.querySelector(`[data-cc-wl="${k}"]`); return n ? n.value : ''; };
          const hasWlInputs = el && el.querySelector('[data-cc-wl="chats"]');
          if (hasWlInputs) {
            await api.post('/connectors/' + encodeURIComponent(wiz.id) + '/connect', {
              mode: wiz.mode,
              whitelist: { chats: splitList(getv('chats')), users: splitList(getv('users')), tenants: splitList(getv('tenants')) },
            });
          }
        }
        busy = false;
        const id = wiz.id;
        wiz = null;
        await load();
        toast(c.name + ' 已连接', 'ok');
        openDetail(id);
      } catch (e) {
        busy = false;
        wiz.error = e.message || '保存失败';
        renderWizard();
      }
    }

    /* ------------------------------ BOM 价格（采购） ------------------------------ */

    let boms = [];
    let bs = {
      path: localStorage.getItem('yuheng.cc.bom') || '',
      view: null,
      viewError: '',
      needConfirm: null,
      refresh: null,
      preview: null,
      applyRes: null,
      rfq: null,
      impMode: 'quote',
      impText: '',
      impPath: '',
      impMap: '',
      rfqPath: '',
      rfqDate: '',
      rfqTarget: '',
      rfqMaterial: '',
      rfqProcess: '',
      rfqAll: true,
      rfqEmail: false,
    };

    function quoteBadge(st) {
      if (st === 'quoted') return 'cc-badge--connected';
      if (st === 'listed' || st === 'last_paid' || st === 'estimated') return 'cc-badge--authorizing';
      return 'cc-badge--unconfigured';
    }

    async function loadBoms(force) {
      try {
        const r = await api.route('/pricing/boms');
        boms = (r && r.boms) || [];
        bomsLoaded = true;
      } catch (e) { boms = []; bomsLoaded = true; }
      if (!bs.path && boms.length) bs.path = boms[0].path;
      if (bs.path) await loadBomView();
      else renderBom();
    }

    async function loadBomView() {
      if (!bs.path) { bs.view = null; renderBom(); return; }
      try {
        bs.view = await api.route('/pricing/bom?path=' + encodeURIComponent(bs.path));
        bs.viewError = '';
        localStorage.setItem('yuheng.cc.bom', bs.path);
      } catch (e) {
        bs.view = null;
        bs.viewError = e.message || '读取 BOM 失败';
      }
      renderBom();
    }

    function syncBomInputs() {
      if (tab !== 'bom') return;
      const center = $('connectorCenter');
      if (!center) return;
      const q = (sel) => center.querySelector(sel);
      const val = (sel) => { const el = q(sel); return el ? String(el.value || '') : ''; };
      const p = q('[data-bom="path"]');
      if (p) bs.path = val('[data-bom="path"]').trim();
      const im = q('[data-bom="impMode"]');
      if (im) bs.impMode = im.value;
      const ta = q('[data-bom="impText"]');
      if (ta) bs.impText = String(ta.value || '');
      bs.impPath = val('[data-bom="impPath"]').trim();
      bs.impMap = val('[data-bom="impMap"]').trim();
      bs.rfqPath = val('[data-bom="rfqPath"]').trim();
      bs.rfqDate = val('[data-bom="rfqDate"]').trim();
      bs.rfqTarget = val('[data-bom="rfqTarget"]').trim();
      bs.rfqMaterial = val('[data-bom="rfqMaterial"]').trim();
      bs.rfqProcess = val('[data-bom="rfqProcess"]').trim();
      const a = q('[data-bom="rfqAll"]');
      if (a) bs.rfqAll = !!a.checked;
      const em = q('[data-bom="rfqEmail"]');
      if (em) bs.rfqEmail = !!em.checked;
    }

    function buildImportPayload() {
      const payload = { bom: bs.path, mode: bs.impMode === 'rfq' ? 'rfq' : 'quote' };
      const text = String(bs.impText || '').trim();
      const path = String(bs.impPath || '').trim();
      if (text) payload.csv_text = text;
      else if (path) payload.csv = path;
      else throw new Error('请粘贴报价 CSV 文本，或填写项目内 CSV/XLSX 相对路径');
      const mapText = String(bs.impMap || '').trim();
      if (mapText) {
        let m;
        try { m = JSON.parse(mapText); } catch (e) { throw new Error('列映射必须是合法 JSON，例如 {"match":"料号","price":"单价"}'); }
        payload.mapping = m;
      }
      return payload;
    }

    function renderRefreshResult(r) {
      if (!r || r.need_confirm) return '';
      const rows = (r.diff || []).map((d) => {
        const o = d.old || {};
        const n = d.new || {};
        const change = d.ok
          ? `${esc(o.unit_price || '—')} → ${esc(n.unit_price || '—')} ${esc(n.currency || '')} · ${esc(n.quote_status || '')}/${esc(n.price_source || '')}`
          : '—';
        return `<tr>
          <td>${esc(d.part_id || '')}</td><td>${esc(d.name || '')}</td><td>${esc(d.keyword || '')}</td>
          <td>${esc(d.provider || '—')}</td><td>${d.cached ? '是' : '否'}</td>
          <td>${change}</td>
          <td>${d.ok ? '成功' : '失败：' + esc(d.error || '')}</td>
        </tr>`;
      }).join('');
      return `<div class="cc-msg ${r.updated > 0 ? 'cc-msg--ok' : 'cc-msg--warn'}">更新 ${num(r.updated, 0)} 行 · 无匹配/失败 ${num(r.failed, 0)} 行 · 差异报告 ${esc(r.report_path || '')}</div>
        ${rows ? `<div class="cc-table-wrap"><table class="cc-table">
          <thead><tr><th>件号</th><th>名称</th><th>查询词</th><th>平台</th><th>缓存</th><th>旧值 → 新值</th><th>结果</th></tr></thead>
          <tbody>${rows}</tbody></table></div>` : ''}
        <div class="cc-note">${esc(r.disclaimer || '')}</div>`;
    }

    function renderImportResult(r) {
      if (!r) return '';
      const changes = (r.changes || []).map((c) => {
        const o = c.old || {};
        const n = c.new || {};
        return `<tr>
          <td>${esc(c.part_id || '')}</td><td>${esc(c.match || '')}</td>
          <td>${esc(o.unit_price || '—')} → ${esc(n.unit_price || '—')}</td>
          <td>${esc(n.quote_status || '')} / ${esc(n.price_source || '')}</td>
          <td>${esc(n.supplier || '—')}</td><td>${esc(fmtTime(n.price_updated_at))}</td><td>${num(c.row, 0)}</td>
        </tr>`;
      }).join('');
      const unmatched = (r.unmatched || []).map((u) => `<div class="cc-note">第 ${num(u.row, 0)} 行${u.key ? '（' + esc(u.key) + '）' : ''}：${esc(u.reason || '未匹配')}</div>`).join('');
      const mapRows = Object.keys(r.mapping || {}).map((k) => `<span class="cc-tag">${esc(k)} ← ${esc(r.mapping[k])}</span>`).join(' ');
      return `<div class="cc-msg ${(r.matched || r.updated || 0) > 0 ? 'cc-msg--ok' : 'cc-msg--warn'}">
          ${r.updated != null ? '已回写 ' + num(r.updated, 0) + ' 行' : '预览匹配 ' + num(r.matched, 0) + ' 行'} · 未匹配 ${(r.unmatched || []).length} 行 · CSV 数据行 ${num(r.csv_rows, 0)}
          ${r.history_path ? ' · 历史 ' + esc(r.history_path) : ''}
        </div>
        <div class="cc-tags">${mapRows}</div>
        ${(r.warnings || []).length ? `<div class="cc-msg cc-msg--warn">${esc((r.warnings || []).join('；'))}</div>` : ''}
        ${changes ? `<div class="cc-table-wrap"><table class="cc-table">
          <thead><tr><th>件号</th><th>匹配键</th><th>单价 旧→新</th><th>状态 / 来源</th><th>供应商</th><th>报价时间</th><th>行</th></tr></thead>
          <tbody>${changes}</tbody></table></div>` : ''}
        ${unmatched}`;
    }

    function renderBom() {
      const box = $('ccBomPanel');
      if (!box) return;
      if (!bomsLoaded) { box.innerHTML = `<div class="cc-note">读取 BOM 列表…</div>`; return; }
      const opts = boms.map((b) => `<option value="${esc(b.path)}" ${b.path === bs.path ? 'selected' : ''}>${esc(b.label || 'BOM')} · ${esc(b.asset || b.path)}（${num(b.rows, 0)} 行）</option>`).join('');
      const view = bs.view;
      const sum = (view && view.summary) || {};
      const rows = view ? view.rows.slice(0, 60).map((r) => `<tr>
          <td>${esc(r.part_id)}</td><td>${esc(r.name)}</td><td>${esc(r.spec)}</td>
          <td>${esc(r.qty)} ${esc(r.unit || '')}</td>
          <td>${esc(r.supplier || '—')}</td><td>${esc(r.sku || '—')}</td>
          <td>${esc(r.unit_price || '—')} ${esc(r.currency || '')}</td>
          <td><span class="cc-badge ${quoteBadge(r.quote_status)}">${esc(r.quote_status || 'unquoted')}</span></td>
          <td>${esc(r.price_source || '—')}</td><td>${esc(fmtTime(r.price_updated_at))}</td>
          <td>${esc(r.notes || '')}</td>
        </tr>`).join('') : '';
      const nf = bs.needConfirm;
      box.innerHTML = `
        <div class="cc__detail">
          <div class="cc-sec">BOM 价格（bom.line@1：每个价格都带来源 + 状态 + 时间）</div>
          <div class="cc-fields">
            <label class="cc-field"><span>项目内已有 BOM</span><select data-bom="select"><option value="">— 选择 BOM —</option>${opts}</select></label>
            <label class="cc-field"><span>或输入相对项目根的路径</span><input type="text" data-bom="path" value="${esc(bs.path)}" placeholder="deliverables/<asset>/BOM.csv 或 output/<name>/docs/BOM.csv"></label>
          </div>
          <div class="cc-actions">
            <button type="button" class="cc-btn cc-btn--primary" data-cc-bom="load">读取 BOM</button>
            ${view ? `<span class="cc-note">${num(view.count, 0)} 行 · 已询价 ${num(sum.quoted, 0)} · 平台标价 ${num(sum.listed, 0)} · 估算 ${num(sum.estimated, 0)} · 未报价 ${num(sum.unquoted, 0)}${view.legacy ? ' · 旧中文表头（回写时转标准列）' : ''}</span>` : ''}
          </div>
          ${bs.viewError ? `<div class="cc-msg cc-msg--err">${esc(bs.viewError)}</div>` : ''}
          ${rows ? `<div class="cc-table-wrap"><table class="cc-table">
            <thead><tr><th>件号</th><th>名称</th><th>规格</th><th>数量</th><th>供应商</th><th>料号</th><th>单价</th><th>价格状态</th><th>来源</th><th>更新时间</th><th>备注</th></tr></thead>
            <tbody>${rows}</tbody></table></div>${view.count > 60 ? `<div class="cc-note">仅显示前 60 行（共 ${num(view.count, 0)} 行）</div>` : ''}` : `<div class="cc-note">选择或输入 BOM 路径后点「读取 BOM」；旧格式会自动识别参考价/待补。</div>`}
        </div>

        <div class="cc__detail">
          <div class="cc-sec">刷新价格（仅点此按钮时按型号查询 · 批量前确认 · 缓存 24h）</div>
          <div class="cc-actions">
            <button type="button" class="cc-btn cc-btn--primary" data-cc-bom="refresh" ${view ? '' : 'disabled'}>刷新价格</button>
            <span class="cc-note">只向已授权的采购数据源发只读查询；不写爬虫、不做自动下单/支付；先预览再确认。</span>
          </div>
          ${nf ? `<div class="cc-msg cc-msg--warn">${esc(nf.message || '批量查询需确认')}</div>
            <div class="cc-note">平台：${esc((nf.providers || []).join(' / '))} · 条目 ${num(nf.count, 0)}</div>
            <pre class="cc-pre">${esc((nf.preview || []).map((p) => `${p.part_id}  ${p.keyword}`).join('\n'))}</pre>
            <div class="cc-actions">
              <button type="button" class="cc-btn cc-btn--primary" data-cc-bom="refresh-confirm">确认发送（${num(nf.count, 0)} 条）</button>
              <button type="button" class="cc-btn" data-cc-bom="refresh-cancel">取消</button>
            </div>` : ''}
          ${bs.refresh ? renderRefreshResult(bs.refresh) : ''}
        </div>

        <div class="cc__detail">
          <div class="cc-sec">导入供应商报价 / RFQ 回填（列映射 → 预览 → 回写 BOM）</div>
          <div class="cc-fields">
            <label class="cc-field"><span>导入模式</span><select data-bom="impMode">
              <option value="quote" ${bs.impMode !== 'rfq' ? 'selected' : ''}>供应商报价 CSV → quoted + quote_csv</option>
              <option value="rfq" ${bs.impMode === 'rfq' ? 'selected' : ''}>RFQ 回填 → quoted + rfq</option>
            </select></label>
            <label class="cc-field"><span>项目内文件路径（CSV / XLSX）</span><input type="text" data-bom="impPath" value="${esc(bs.impPath)}" placeholder="如 output/demo/quote.csv；XLSX 可走此路径自动转换"></label>
            <label class="cc-field"><span>或选择 CSV 文件（读文本）</span><input type="file" accept=".csv,.txt" data-bom-file style="padding:4px"></label>
            <label class="cc-field"><span>列映射（可选 JSON）</span><input type="text" data-bom="impMap" value="${esc(bs.impMap)}" placeholder='{"match":"料号","price":"单价"}；留空自动识别'></label>
          </div>
          <label class="cc-field"><span>报价 CSV 文本（表头 + 数据行）</span><textarea data-bom="impText" rows="4" placeholder="料号,单价,起订量,交期,供应商,报价日期,备注&#10;STM32F405RGT6,40.50,5,7,华强电子,2026-12-01">${esc(bs.impText)}</textarea></label>
          <div class="cc-actions">
            <button type="button" class="cc-btn" data-cc-bom="imp-preview" ${view ? '' : 'disabled'}>预览</button>
            <button type="button" class="cc-btn cc-btn--primary" data-cc-bom="imp-apply" ${view ? '' : 'disabled'}>回写 BOM</button>
            <span class="cc-note">回写只标 quoted 并保留来源与日期；estimated 不会被伪装成 quoted。</span>
          </div>
          ${bs.applyRes ? renderImportResult(bs.applyRes) : (bs.preview ? renderImportResult(bs.preview) : '')}
        </div>

        <div class="cc__detail">
          <div class="cc-sec">RFQ 询价单（导出 → 邮件 → 回填闭环）</div>
          <div class="cc-fields">
            <label class="cc-field"><span>导出路径（可选）</span><input type="text" data-bom="rfqPath" value="${esc(bs.rfqPath)}" placeholder="默认 .yuheng/pricing/rfq/RFQ_<name>.csv"></label>
            <label class="cc-field"><span>期望交期</span><input type="text" data-bom="rfqDate" value="${esc(bs.rfqDate)}" placeholder="2026-12-30"></label>
            <label class="cc-field"><span>目标价（可选，留空不编价）</span><input type="text" data-bom="rfqTarget" value="${esc(bs.rfqTarget)}" placeholder="如 35"></label>
            <label class="cc-field"><span>材质（可选）</span><input type="text" data-bom="rfqMaterial" value="${esc(bs.rfqMaterial)}" placeholder="如 7075-T6"></label>
            <label class="cc-field"><span>工艺（可选）</span><input type="text" data-bom="rfqProcess" value="${esc(bs.rfqProcess)}" placeholder="如 CNC / SLS"></label>
          </div>
          <div class="cc-actions">
            <label class="cc-check"><input type="checkbox" data-bom="rfqAll" ${bs.rfqAll ? 'checked' : ''}> 包含已询价行（默认只导未询价）</label>
            <label class="cc-check"><input type="checkbox" data-bom="rfqEmail" ${bs.rfqEmail ? 'checked' : ''}> 同时用已连接邮件发送</label>
            <button type="button" class="cc-btn cc-btn--primary" data-cc-bom="rfq" ${view ? '' : 'disabled'}>导出 RFQ</button>
          </div>
          ${bs.rfq ? `<div class="cc-msg cc-msg--ok">已导出 ${esc(bs.rfq.path)}（${num(bs.rfq.count, 0)} 项）${bs.rfq.email_note ? ' · ' + esc(bs.rfq.email_note) : ''}</div>
            <pre class="cc-pre">${esc(bs.rfq.csv || '')}</pre>
            <div class="cc-note">${esc(bs.rfq.disclaimer || '')}</div>` : ''}
        </div>`;
    }

    async function onBomAction(act, el) {
      if (act === 'refresh-cancel') { bs.needConfirm = null; renderBom(); return; }
      syncBomInputs();
      if (act === 'load') { await loadBomView(); return; }
      if (!bs.path) { toast('请先选择或输入 BOM 路径', 'warn'); return; }
      try {
        if (act === 'refresh') {
          bs.needConfirm = null; bs.refresh = null; bs.viewError = '';
          const r = await api.post('/pricing/refresh', { bom: bs.path, confirm: false });
          if (r && r.need_confirm) bs.needConfirm = r;
          else bs.refresh = r;
          await loadBomView();
        } else if (act === 'refresh-confirm') {
          bs.needConfirm = null;
          const r = await api.post('/pricing/refresh', { bom: bs.path, confirm: true });
          bs.refresh = r;
          toast(`刷新完成：更新 ${num(r.updated, 0)} 行，失败 ${num(r.failed, 0)} 行`, r.updated > 0 ? 'ok' : 'warn');
          await loadBomView();
        } else if (act === 'imp-preview') {
          const payload = buildImportPayload();
          bs.applyRes = null;
          bs.preview = await api.post('/pricing/import/preview', payload);
          renderBom();
        } else if (act === 'imp-apply') {
          const payload = buildImportPayload();
          const url = bs.impMode === 'rfq' ? '/pricing/rfq/backfill' : '/pricing/import/apply';
          bs.preview = null;
          bs.applyRes = await api.post(url, payload);
          toast(`已回写 ${num(bs.applyRes.updated || 0, 0)} 行（quoted）`, 'ok');
          await loadBomView();
        } else if (act === 'rfq') {
          const payload = {
            bom: bs.path,
            all: !!bs.rfqAll,
            send_email: !!bs.rfqEmail,
          };
          if (bs.rfqPath) payload.out_path = bs.rfqPath;
          if (bs.rfqDate) payload.need_date = bs.rfqDate;
          if (bs.rfqTarget) payload.target_price = bs.rfqTarget;
          if (bs.rfqMaterial) payload.material = bs.rfqMaterial;
          if (bs.rfqProcess) payload.process = bs.rfqProcess;
          bs.rfq = await api.post('/pricing/rfq/export', payload);
          toast(`已导出 RFQ：${num(bs.rfq.count, 0)} 项`, 'ok');
          renderBom();
        }
      } catch (e) {
        bs.viewError = e.message || '操作失败';
        showError(e, 'BOM 采购操作');
        renderBom();
      }
    }

    /* ------------------------------ 事件绑定 ------------------------------ */

    ensureBoundImpl();
    function ensureBoundImpl() {
      if (bound) return;
      const center = $('connectorCenter');
      if (!center) return;
      bound = true;
      center.addEventListener('click', (e) => {
        const tb = e.target.closest('[data-cc-tab]');
        if (tb) { switchTab(tb.dataset.ccTab); return; }
        const wb = e.target.closest('[data-cc-wiz]');
        if (wb) {
          const act = wb.dataset.ccWiz;
          if (act === 'cancel') { closeWizard(); return; }
          if (act === 'next') {
            if (wiz && wiz.step === 1) {
              const sel = wizEl() && wizEl().querySelector('input[name="ccMode"]:checked');
              if (sel) wiz.mode = sel.value;
            }
            if (wiz && wiz.step === 4 && !wiz.testOk) return;
            if (wiz) { wiz.step = Math.min(5, wiz.step + 1); wiz.error = ''; renderWizard(); }
            return;
          }
          if (act === 'back') { if (wiz) { wiz.step = Math.max(1, wiz.step - 1); wiz.error = ''; wiz.testError = ''; renderWizard(); } return; }
          if (act === 'submit') { wizSubmit(); return; }
          if (act === 'test') { wizTest(); return; }
          if (act === 'callback') { wizCallback(); return; }
          if (act === 'finish') { wizFinish(); return; }
        }
        const bb = e.target.closest('[data-cc-bom]');
        if (bb) { onBomAction(bb.dataset.ccBom, bb); return; }
        const ab = e.target.closest('[data-cc-act]');
        if (!ab) return;
        const act = ab.dataset.ccAct;
        const id = ab.dataset.ccId || (detail && detail.id) || (wiz && wiz.id) || '';
        if (act === 'wizard') { openWizard(id); return; }
        if (act === 'detail') { openDetail(id); return; }
        if (act === 'test' || act === 'retest') { doTest(id); return; }
        if (act === 'revoke') { doRevoke(id); return; }
        if (act === 'close-detail') { closeDetail(); return; }
        if (act === 'save-wl') { saveWhitelist(id); return; }
        if (act === 'alts') {
          const c = byId('douyin');
          toast((c && c.alternatives && c.alternatives[0]) || '可用替代方案：通用 Webhook / 分享链接', 'warn');
          if (byId('webhook')) openWizard('webhook');
          return;
        }
      });
      center.addEventListener('change', (e) => {
        if (e.target && e.target.matches && e.target.matches('[data-bom-file]')) {
          const f = e.target.files && e.target.files[0];
          if (!f) return;
          if (/\.xlsx?$/i.test(f.name || '')) { toast('浏览器端只读 CSV 文本；XLSX 请填项目内相对路径或另存为 CSV', 'warn'); return; }
          const rd = new FileReader();
          rd.onload = () => {
            const t = String(rd.result || '');
            const ta = $('connectorCenter') && $('connectorCenter').querySelector('[data-bom="impText"]');
            if (ta) ta.value = t;
            if (bs) bs.impText = t;
            toast('已读取文件 ' + f.name, 'ok');
          };
          rd.readAsText(f);
          return;
        }
        if (e.target && e.target.matches && e.target.matches('[data-bom="select"]')) {
          if (bs) bs.path = e.target.value;
          loadBomView();
          return;
        }
      });
    }

    // 由 Team 的通道页签调用
    function open() {
      ensureBoundImpl();
      return load();
    }

    return { open, load, switchTab };
  })();

  /* ------------------------------ 助手（PC-26 / PC-27） ------------------------------ */
  const Assistant = (function () {
    let bound = false;
    let data = null;

    function mode() { return (data && data.mode) || S.mode || null; }
    function trigLabel(t) {
      return { schedule: '定时到点', gate: '门禁 fail', message: '群消息', goal: '目标到期', status: '任务状态', manual: '手动' }[t] || t || '触发';
    }
    function statusLabel(st) {
      return { new: '待处理', done: '已完成', failed: '执行失败', dismissed: '已忽略', approved: '已批准' }[st] || st || 'new';
    }

    function applyMode(m) {
      if (!m) return;
      S.mode = m;
      const teamMode = m.effective === 'team' || m.effective === 'team_shared';
      const solo = !teamMode;
      const navTeam = document.querySelector('.nav__item[data-nav="team"]');
      // WP5：团队导航始终显示；模型不足只禁用执行，不隐藏历史/浏览
      if (navTeam) navTeam.hidden = false;
      const chip = $('modeChip');
      const label = $('modeChipLabel');
      if (chip && label) {
        label.textContent = m.effective === 'team_shared' ? '团队模式（同模型多视角）' : (teamMode ? '团队模式' : '单模型个人模式');
        chip.classList.toggle('is-team', teamMode);
        chip.classList.toggle('is-downgraded', !!m.downgraded);
        chip.title = (m.reason || '') + '（点击进入助手）';
      }
      const teamModeBtn = $('teamModeBtn');
      if (teamModeBtn) {
        teamModeBtn.textContent = m.effective === 'team_shared' ? '同模型多视角 · 设置' : (teamMode ? '团队模式 · 设置' : '单模型模式 · 设置');
      }
      const badge = $('navAssistBadge');
      const active = data ? ((data.suggestions || []).filter((x) => x.status === 'new').length) : 0;
      if (badge) { badge.hidden = !active; badge.textContent = active > 99 ? '99+' : String(active); }
      if (S.view === 'team') Team.reload().catch(() => {});
    }

    function renderTopRoute() {
      const box = $('topRoute');
      if (!box) return;
      const top = data && data.top_route;
      if (!top || !top.headline) { box.hidden = true; return; }
      $('topRouteHeadline').textContent = top.headline;
      $('topRouteRec').textContent = top.recommendation || '';
      const doc = $('topRouteDoc');
      if (doc) {
        doc.hidden = !top.doc_path;
        doc.onclick = () => openDoc(top.doc_path, top.headline);
      }
      box.hidden = false;
    }

    function renderMode(m) {
      if (!m) return;
      const teamMode = m.effective === 'team' || m.effective === 'team_shared';
      const solo = !teamMode;
      const name = $('assistModeName');
      if (name) name.textContent = (m.label || (solo ? '单模型个人模式' : '团队模式')) + (m.downgraded ? '（已自动降级）' : '');
      const pill = $('assistModePill');
      if (pill) pill.textContent = m.label || '';
      const lab = $('assistModeLabel');
      if (lab) lab.textContent = m.schema || 'assistant.mode@1';
      const reason = $('assistModeReason');
      if (reason) reason.textContent = m.reason || '';
      const note = $('assistModeNote');
      const notes = [];
      if (m.downgraded && m.downgrade_reason) notes.push('自动降级：' + m.downgrade_reason);
      if (m.shared_model && m.shared_model_note) notes.push(m.shared_model_note + '（仅结构化视角，增益有限）');
      if (note) note.textContent = notes.join(' · ');
      const st = m.stats || {};
      const budget = m.budget || {};
      const models = (st.models || []).map((x) => (x.provider ? x.provider + '/' : '') + x.model).join('、');
      if (note && note.textContent === '') note.textContent = '';
      const budgetBox = $('assistBudget');
      if (budgetBox) {
        budgetBox.innerHTML = `可用不同模型 <b>${num(st.distinct, 0)}</b>（启用 ${num(st.routes_enabled, 0)} / 可用 ${num(st.routes_usable, 0)} / 失败 ${(st.failed || []).length}）${models ? '：' + esc(models) : ''}<br>${esc(budget.note || '')}${budget.today_calls != null ? ' · 今日调用 ' + num(budget.today_calls, 0) + ' 次' : ''}`;
      }
      const ops = $('assistModeOps');
      if (ops) {
        if (solo) {
          const enough = st.enough_for_team === true;
          const hasOne = (Number(st.distinct) || 0) >= 1;
          ops.innerHTML = `<button class="btn btn--primary btn--sm" type="button" data-mode-set="team" ${enough ? '' : 'disabled'}>开启团队模式（需 ≥2 个不同模型）</button>` +
            `<button class="ghost-btn btn--sm" type="button" data-mode-set="team_shared" ${hasOne ? '' : 'disabled'}>开启同一模型多视角（需 1 个模型 + 确认）</button>` +
            (enough ? '' : `<span class="mono-label">${hasOne ? '同一模型多视角会让所有角色共用同一个模型，能力有限；不是多个独立模型' : '先添加至少 1 个可用模型；不同模型按 provider + model 去重（换端口不算新模型）'}</span>`);
        } else {
          const extra = m.effective === 'team_shared'
            ? `<button class="btn btn--sm" type="button" data-mode-set="team" ${st.enough_for_team === true ? '' : 'disabled'}>升级为团队模式（需 ≥2 个不同模型）</button>`
            : '';
          ops.innerHTML = `${extra}<button class="ghost-btn btn--sm" type="button" data-mode-set="solo">切回单模型个人模式</button><span class="mono-label">${m.effective === 'team_shared' ? '所有角色共用同一模型，能力有限' : '团队模式会调用多个模型，增加成本与延迟'}</span>`;
        }
      }
    }

    function renderTop() {
      const top = (data && data.top_route) || {};
      const h = $('assistTopHeadline');
      if (h) h.textContent = top.headline || '—';
      const r = $('assistTopRec');
      if (r) r.textContent = top.recommendation || '';
      const w = $('assistTopWhy');
      if (w) w.textContent = [top.why || '', top.source ? '来源 ' + top.source : '', top.trigger ? '触发 ' + trigLabel(top.trigger) : ''].filter(Boolean).join(' · ');
      const ops = $('assistTopOps');
      if (ops) {
        let hh = '';
        if (top.doc_path) hh += `<button class="ghost-btn btn--sm" type="button" data-doc="${esc(top.doc_path)}" data-doc-title="${esc(top.headline || '详细文档')}">查看详细文档</button>`;
        if (top.suggestion_id) hh += `<button class="ghost-btn btn--sm" type="button" data-focus-sug="${esc(top.suggestion_id)}">定位到建议卡</button>`;
        ops.innerHTML = hh;
      }
    }

    function renderSuggestions() {
      const box = $('assistSuggestions');
      if (!box) return;
      const list = (data && data.suggestions) || [];
      const cnt = $('assistSugCount');
      if (cnt) cnt.textContent = `${list.filter((s) => s.status === 'new').length} 待处理 / ${list.length} 总`;
      if (!list.length) {
        box.innerHTML = `<div class="alist__empty">还没有建议卡。点上方「生成建议」、配一个提醒/定时任务，或等门禁 fail / 目标到期 / 群消息触发。</div>`;
        return;
      }
      box.innerHTML = list.map((s) => {
        const st = s.status || 'new';
        const exec = s.exec && s.exec.tool ? s.exec.tool : '';
        const pr = s.priority === 'high' ? '<span class="mtag is-warn">高优先级</span>' : '';
        const sup = s.suppressed ? `<span class="mtag">${s.suppressed === 'dnd' ? '静默时段未推送' : '达上限未推送'}</span>` : '';
        const execRes = s.exec_result && s.exec_result.summary ? `<div class="asg__r">执行结果：${esc(String(s.exec_result.summary).slice(0, 220))}</div>` : '';
        const ops = [];
        if (s.doc_path) ops.push(`<button type="button" data-doc="${esc(s.doc_path)}" data-doc-title="${esc(s.headline || '详细文档')}">查看详细文档</button>`);
        if (st === 'new' && exec) ops.push(`<button type="button" class="is-primary" data-asg-approve="${esc(s.id)}" data-asg-tool="${esc(exec)}">批准执行（${esc(exec)}）</button>`);
        if (st === 'new') ops.push(`<button type="button" data-asg-done="${esc(s.id)}">标记已处理</button>`);
        if (st === 'new') ops.push(`<button type="button" data-asg-dismiss="${esc(s.id)}">忽略</button>`);
        const cls = st === 'new' ? ' is-new' : (st === 'done' ? ' is-done' : (st === 'dismissed' ? ' is-dismissed' : ''));
        const tone = st === 'new' ? 'is-warn' : (st === 'done' ? 'is-ok' : 'is-bad');
        return `<div class="asg${cls}" data-sug-id="${esc(s.id)}">
          <div class="asg__h">${esc(s.headline || s.title || '')}</div>
          <div class="asg__r">${esc(s.recommendation || '')}</div>
          ${execRes}
          <div class="asg__meta">
            <span class="mtag">${esc(trigLabel(s.trigger))}</span>
            <span class="mtag ${tone}">${esc(statusLabel(st))}</span>
            ${pr}${sup}
            <span>${esc(String(s.created_at || '').slice(5, 16).replace('T', ' '))}</span>
          </div>
          <div class="asg__ops">${ops.join('')}</div>
        </div>`;
      }).join('');
    }

    function renderReminders() {
      const box = $('assistReminders');
      if (!box) return;
      const list = (data && data.reminders) || [];
      const cnt = $('assistRemCount');
      if (cnt) cnt.textContent = `${list.filter((r) => r.status === 'pending').length} 待触发 / ${list.length} 总`;
      if (!list.length) {
        box.innerHTML = `<div class="alist__empty">没有提醒。到点会落本地收件箱并进通知中心；飞书已连接时同步外发。</div>`;
        return;
      }
      box.innerHTML = list.map((r) => {
        const st = r.status || 'pending';
        return `<div class="alist__item">
          <div><b>${esc(r.title || '')}</b><br><span class="mono-label">${esc(st)} · ${esc(String(r.remind_iso || '').slice(5, 16).replace('T', ' '))}${r.note ? ' · ' + esc(r.note) : ''}</span>${r.channel_note ? '<br><em class="mono-label">' + esc(r.channel_note) + '</em>' : ''}</div>
          <div class="alist__ops">${st === 'pending' ? `<button type="button" data-rem-done="${esc(r.id)}">完成</button><button type="button" data-rem-cancel="${esc(r.id)}">取消</button>` : ''}</div>
        </div>`;
      }).join('');
    }

    function renderGoals() {
      const box = $('assistGoals');
      if (!box) return;
      const list = (data && data.goals) || [];
      const cnt = $('assistGoalCount');
      if (cnt) cnt.textContent = `${list.filter((g) => g.status === 'active').length} 进行中 / ${list.length} 总`;
      if (!list.length) {
        box.innerHTML = `<div class="alist__empty">没有目标。目标到期前 24 小时会自动产出「下一步路线」建议卡。</div>`;
        return;
      }
      box.innerHTML = list.map((g) => `<div class="alist__item">
        <div><b>${esc(g.title || '')}</b><br><span class="mono-label">${esc(g.status || '')}${g.due ? ' · 截止 ' + esc(String(g.due).slice(0, 16).replace('T', ' ')) : ''}</span>${g.note ? '<br>' + esc(g.note) : ''}</div>
        <div class="alist__ops">${g.status === 'active' ? `<button type="button" data-goal-done="${esc(g.id)}">完成</button>` : ''}</div>
      </div>`).join('');
    }

    function renderChecklist() {
      const box = $('assistChecklist');
      if (!box) return;
      const list = (data && data.solo_checklist) || [];
      if (!list.length) { box.innerHTML = `<div class="alist__empty">暂无自检项</div>`; return; }
      box.innerHTML = list.map((c) => {
        const st = c.status || 'unknown';
        const label = { pass: '通过', fail: '未过', todo: '待办', unknown: '未知' }[st] || st;
        return `<div class="chk"><span class="chk__s is-${esc(st)}">${esc(label)}</span><div><b>${esc(c.title || c.id)}</b><div class="chk__d">${esc(c.detail || '')}</div></div></div>`;
      }).join('');
    }

    function renderInbox() {
      const box = $('assistInbox');
      if (!box) return;
      const list = (data && data.inbox) || [];
      const hint = $('assistInboxHint');
      if (hint) hint.textContent = '站内（未配置通道时不假装外发）';
      if (!list.length) { box.innerHTML = `<div class="alist__empty">收件箱为空。提醒到点或建议卡通知会落在这里。</div>`; return; }
      box.innerHTML = list.slice(0, 20).map((it) => `<div class="alist__item">
        <div><b>${esc(it.title || it.headline || '')}</b><br><span class="mono-label">${esc(it.kind || '')}${it.at ? ' · ' + ago(it.at) : ''}</span>${it.note ? '<br><em class="mono-label">' + esc(it.note) + '</em>' : ''}</div>
      </div>`).join('');
    }

    function renderChannel() {
      const box = $('assistChannel');
      if (!box) return;
      const ch = (data && data.channel) || {};
      const conn = ch.connected === true;
      box.innerHTML = `<div class="alist__item"><div><b>${conn ? '飞书已连接' : '未连接'}</b>（${esc(ch.state_label || ch.state || '未配置')}）<br><span class="mono-label">${esc(ch.note || '未配置外部通道：提醒只落本地收件箱/通知中心')}</span></div></div>`;
    }

    function renderAll() {
      const m = mode();
      applyMode(m);
      renderTopRoute();
      renderMode(m);
      renderTop();
      renderSuggestions();
      renderReminders();
      renderGoals();
      renderChecklist();
      renderInbox();
      renderChannel();
    }

    async function reload() {
      try {
        data = await api.route('/assistant/state?limit=60');
        S.mode = data.mode || S.mode;
        applyMode(data.mode || S.mode);
        renderAll();
      } catch (e) {
        applyMode(S.mode);
        if (S.view === 'assistant') showError(e, '读取助手');
      }
    }

    async function refreshTopRoute() {
      try {
        const r = await api.route('/assistant/route');
        if (!data) data = {};
        data.top_route = r.top || data.top_route;
        renderTopRoute();
        if (S.view === 'assistant') renderTop();
      } catch (e) { /* 离线保持原样 */ }
    }

    async function setMode(next, confirmShared) {
      const body = { mode: next };
      if (confirmShared) body.confirm_shared = '1';
      const r = await api.post('/assistant/mode', body);
      S.mode = r;
      await reload();
      toast(next === 'team' ? '已开启团队模式' : (next === 'team_shared' ? '已开启同一模型多视角' : '已切回单模型个人模式'), 'ok');
      return r;
    }

    async function onSetMode(next) {
      if (next === 'team_shared') {
        const ok = await confirmGate({
          title: '开启同一模型多视角',
          desc: '所有角色会共用同一个模型：这不是多个独立模型，能力有限。仍要开启吗？',
          okText: '确认开启',
          danger: false,
        });
        if (!ok) return;
        try {
          await setMode('team_shared', true);
        } catch (e) {
          if (e.code === 'mode_unavailable' || e.code === 'shared_model_confirm') toast(e.message, 'bad');
          else throw e;
        }
        return;
      }
      if (next === 'team') {
        const ok = await confirmGate({
          title: '开启团队模式',
          desc: '团队模式会把角色绑定到不同模型路由进行多视角评审，会产生额外 token 成本与延迟；只调用已配置的模型路由，不新建账号、不上云。',
          okText: '确认开启',
          danger: false,
        });
        if (!ok) return;
        try {
          await setMode('team');
        } catch (e) {
          if (e.code === 'shared_model_confirm') {
            const ok2 = await confirmGate({
              title: '同一模型多角色',
              desc: '当前队员解析后都落在同一个模型上：这是「同一模型多角色（仅结构化视角，增益有限）」。仍要坚持开启吗？',
              okText: '仍要开启',
              danger: false,
            });
            if (!ok2) return;
            await setMode('team', true);
          } else if (e.code === 'mode_unavailable') {
            toast(e.message, 'bad');
          } else throw e;
        }
      } else {
        await setMode('solo');
      }
    }

    async function approveSuggestion(id, tool) {
      const ok = await confirmGate({
        title: '批准执行建议',
        desc: `将调用 ${tool || 'agent.run / skill.run'} 执行这条建议；写/执行仍走确认闸门，结果会回填卡片与详细文档。`,
        detail: JSON.stringify({ id, tool }, null, 2),
        okText: '批准并派活',
        danger: false,
      });
      if (!ok) return;
      const r = await api.post('/assistant/suggest', { action: 'approve', id });
      await reload();
      toast(r && r.ok ? '已派活并回填结果' : ('执行失败：' + ((r && r.error) || '')), r && r.ok ? 'ok' : 'bad');
    }

    async function act(url, body, okMsg) {
      const r = await api.post(url, body);
      await reload();
      if (okMsg) toast(okMsg, 'ok');
      return r;
    }

    function bind() {
      if (bound) return;
      bound = true;
      const rl = $('assistReload');
      if (rl) rl.addEventListener('click', () => reload().then(() => toast('助手已刷新', 'ok')).catch((e) => showError(e, '刷新助手')));
      const modeCard = $('assistModeCard');
      if (modeCard) modeCard.addEventListener('click', (e) => {
        const b = e.target.closest('[data-mode-set]');
        if (!b || b.disabled) return;
        onSetMode(b.dataset.modeSet).catch((err) => showError(err, '切换模式'));
      });
      const topBox = $('assistTop');
      if (topBox) topBox.addEventListener('click', (e) => {
        const doc = e.target.closest('[data-doc]');
        if (doc) { openDoc(doc.dataset.doc, doc.dataset.docTitle); return; }
        const f = e.target.closest('[data-focus-sug]');
        if (f) {
          const el = document.querySelector('[data-sug-id="' + f.dataset.focusSug + '"]');
          if (el && el.scrollIntoView) el.scrollIntoView({ behavior: 'smooth', block: 'center' });
        }
      });
      const sugBox = $('assistSuggestions');
      if (sugBox) sugBox.addEventListener('click', (e) => {
        const doc = e.target.closest('[data-doc]');
        if (doc) { openDoc(doc.dataset.doc, doc.dataset.docTitle); return; }
        const ap = e.target.closest('[data-asg-approve]');
        if (ap) { approveSuggestion(ap.dataset.asgApprove, ap.dataset.asgTool).catch((err) => showError(err, '批准建议')); return; }
        const dn = e.target.closest('[data-asg-done]');
        if (dn) { act('/assistant/suggest', { action: 'done', id: dn.dataset.asgDone }, '已标记处理').catch((err) => showError(err, '标记建议')); return; }
        const ds = e.target.closest('[data-asg-dismiss]');
        if (ds) { act('/assistant/suggest', { action: 'dismiss', id: ds.dataset.asgDismiss }, '已忽略').catch((err) => showError(err, '忽略建议')); }
      });
      const quickBtn = $('asgQuickBtn');
      if (quickBtn) quickBtn.addEventListener('click', () => {
        const v = (($('asgQuick') && $('asgQuick').value) || '').trim();
        confirmGate({ title: '手动生成建议', desc: '按最新状态生成一条建议卡（含详细文档），进入通知中心与助手页。', okText: '生成', danger: false }).then((ok) => {
          if (!ok) return null;
          return api.post('/assistant/suggest', { trigger: 'manual', title: v });
        }).then((r) => {
          if (!r) return null;
          if ($('asgQuick')) $('asgQuick').value = '';
          toast(r && r.created ? '已生成建议卡' : ('未生成：' + ((r && r.reason) || '')), r && r.created ? 'ok' : 'bad');
          return reload();
        }).catch((err) => showError(err, '生成建议'));
      });
      const remBox = $('assistReminders');
      if (remBox) remBox.addEventListener('click', (e) => {
        const d = e.target.closest('[data-rem-done]');
        if (d) { act('/assistant/remind', { action: 'done', id: d.dataset.remDone }, '提醒已完成').catch((err) => showError(err, '提醒')); return; }
        const c = e.target.closest('[data-rem-cancel]');
        if (c) { act('/assistant/remind', { action: 'cancel', id: c.dataset.remCancel }, '提醒已取消').catch((err) => showError(err, '提醒')); }
      });
      const remForm = $('remForm');
      if (remForm) remForm.addEventListener('submit', (e) => {
        e.preventDefault();
        const title = (($('remTitle') && $('remTitle').value) || '').trim();
        const at = (($('remAt') && $('remAt').value) || '').trim();
        if (!title || !at) { toast('请填提醒内容和时间', 'warn'); return; }
        act('/assistant/remind', { action: 'add', title, at, note: ($('remNote') && $('remNote').value) || '' }, '提醒已添加').then(() => { remForm.reset(); }).catch((err) => showError(err, '添加提醒'));
      });
      const goalBox = $('assistGoals');
      if (goalBox) goalBox.addEventListener('click', (e) => {
        const d = e.target.closest('[data-goal-done]');
        if (d) { act('/assistant/goal', { action: 'done', id: d.dataset.goalDone }, '目标已完成').catch((err) => showError(err, '目标')); }
      });
      const goalForm = $('goalForm');
      if (goalForm) goalForm.addEventListener('submit', (e) => {
        e.preventDefault();
        const title = (($('goalTitle') && $('goalTitle').value) || '').trim();
        if (!title) { toast('请填目标', 'warn'); return; }
        act('/assistant/goal', { action: 'add', title, due: ($('goalDue') && $('goalDue').value) || '' }, '目标已添加').then(() => { goalForm.reset(); }).catch((err) => showError(err, '添加目标'));
      });
      const schForm = $('asgSchForm');
      if (schForm) schForm.addEventListener('submit', (e) => {
        e.preventDefault();
        const name = (($('asgSchName') && $('asgSchName').value) || '').trim();
        const expr = (($('asgSchExpr') && $('asgSchExpr').value) || '').trim() || 'daily 09:00';
        if (!name) { toast('请填任务名', 'warn'); return; }
        const rec = (($('asgSchRec') && $('asgSchRec').value) || '').trim();
        const payload = { trigger: 'schedule', title: name };
        if (rec) payload.recommendation = rec;
        api.post('/schedule/save', {
          name, expr, tool: 'assistant.suggest',
          args: JSON.stringify(payload),
          relate_to_goal: '0', notify_threshold: '0.6', enabled: '1',
        }).then(() => {
          toast('定时任务已保存：到点会生成建议卡', 'ok');
          schForm.reset();
          if ($('asgSchExpr')) $('asgSchExpr').value = 'daily 09:00';
        }).catch((err) => showError(err, '保存定时任务'));
      });
    }

    function activate() {
      bind();
      reload().catch(() => {});
    }

    function start() {
      bind();
      const chip = $('modeChip');
      if (chip) chip.addEventListener('click', () => switchView('assistant'));
      const to = $('topRouteOpen');
      if (to) to.addEventListener('click', () => switchView('assistant'));
      refreshTopRoute().catch(() => {});
      if (S.mode) applyMode(S.mode);
    }

    return { activate, reload, start, refreshTopRoute, applyMode };
  })();

  /* ------------------------------ 团队 ------------------------------ */
  const Team = (function () {
    let booted = false;
    let state = null;
    let rooms = [];
    let room = 'team';
    let msgs = [];
    let reply = '';
    let pool = null;
    let sch = null;
    let st = null;
    let ch = null;
    let plan = null;

    function activate() {
      if (!booted) { booted = true; bind(); }
      return reload();
    }

    function bind() {
      const rl = $('teamReload');
      if (rl) rl.addEventListener('click', () => reload().then(() => toast('团队已刷新', 'ok')).catch((e) => showError(e, '刷新团队')));
      const modeBtn = $('teamModeBtn');
      if (modeBtn) modeBtn.addEventListener('click', () => {
        switchView('assistant');
        const card = $('assistModeCard');
        if (card && card.scrollIntoView) card.scrollIntoView({ behavior: 'smooth', block: 'start' });
      });
      const mt = $('teamModelTags');
      if (mt) {
        mt.checked = localStorage.getItem('yuheng.team.modelTags') !== '0';
        mt.addEventListener('change', () => {
          localStorage.setItem('yuheng.team.modelTags', mt.checked ? '1' : '0');
          renderMsgs();
          if (pool) renderDecisions();
        });
      }
      const memBox = $('teamMembers');
      if (memBox) {
        memBox.addEventListener('click', (e) => {
          const m = e.target.closest('[data-member]');
          if (m) openMember(m.dataset.member);
        });
      }
      const mm = $('mMember');
      if (mm) {
        mm.addEventListener('click', (e) => { if (e.target === mm) mm.hidden = true; });
        $$('[data-close-member]', mm).forEach((b) => b.addEventListener('click', () => { mm.hidden = true; }));
        document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !mm.hidden) mm.hidden = true; });
      }
      $$('#teamTabs [data-team-tab]').forEach((b) => b.addEventListener('click', () => switchTab(b.dataset.teamTab)));
      const list = $('teamRooms');
      if (list) {
        list.addEventListener('click', (e) => {
          const b = e.target.closest('[data-room]');
          if (b) setRoom(b.dataset.room).catch((err) => showError(err, '切换房间'));
        });
      }
      const send = $('teamSend');
      if (send) send.addEventListener('click', () => post().catch((e) => showError(e, '发送消息')));
      const ta = $('teamInput');
      if (ta) {
        ta.addEventListener('keydown', (e) => {
          if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
            e.preventDefault();
            post().catch((err) => showError(err, '发送消息'));
          }
        });
      }
      const box = $('teamMsgs');
      if (box) {
        box.addEventListener('click', (e) => {
          const mem = e.target.closest('[data-member]');
          if (mem) { openMember(mem.dataset.member); return; }
          const b = e.target.closest('[data-reply]');
          if (!b) return;
          reply = b.dataset.reply;
          renderCompose();
          if (ta) ta.focus();
        });
      }
      const men = $('teamMentions');
      if (men) {
        men.addEventListener('click', (e) => {
          const b = e.target.closest('[data-mention]');
          if (!b || !ta || ta.disabled) return;
          const at = '@' + b.dataset.mention + ' ';
          ta.value = ta.value.includes(at) ? ta.value : (ta.value + at);
          ta.focus();
        });
      }
      const cr = $('teamClearReply');
      if (cr) cr.addEventListener('click', () => { reply = ''; renderCompose(); });
      const dp = $('teamDecisions');
      if (dp) {
        dp.addEventListener('click', (e) => {
          const doc = e.target.closest('[data-doc]');
          if (doc) { openDoc(doc.dataset.doc, doc.dataset.docTitle); return; }
          const rev = e.target.closest('[data-revoke]');
          if (rev) { decide(rev.dataset.revoke, '', true, false).catch((err) => showError(err, '撤销决定')); return; }
          const b = e.target.closest('[data-decide]');
          if (!b) return;
          decide(b.dataset.decide, b.dataset.opt, false, b.dataset.change === '1')
            .catch((err) => showError(err, '裁决'));
        });
      }
      const schBox = $('teamSchedules');
      if (schBox) {
        schBox.addEventListener('click', (e) => {
          const run = e.target.closest('[data-run]');
          if (run) { runJob(run.dataset.run).catch((err) => showError(err, '执行定时任务')); return; }
          const tg = e.target.closest('[data-toggle]');
          if (tg) { toggleJob(tg.dataset.toggle, tg.dataset.on === '1').catch((err) => showError(err, '启停定时任务')); return; }
          const ed = e.target.closest('[data-edit]');
          if (ed) { fillForm(ed.dataset.edit); return; }
          const del = e.target.closest('[data-del]');
          if (del) { deleteJob(del.dataset.del).catch((err) => showError(err, '删除定时任务')); }
        });
      }
      const form = $('schForm');
      if (form) {
        form.addEventListener('submit', (e) => {
          e.preventDefault();
          saveJob().catch((err) => showError(err, '保存定时任务'));
        });
      }
      const reset = $('schReset');
      if (reset) reset.addEventListener('click', () => fillForm(''));
      const chReal = $('teamChannelReal');
      if (chReal) {
        chReal.addEventListener('click', (e) => {
          if (e.target.closest('[data-ch-open]')) {
            const cc = $('connectorCenter');
            if (cc && cc.scrollIntoView) cc.scrollIntoView({ behavior: 'smooth', block: 'start' });
            return;
          }
          if (e.target.closest('[data-ch-test]')) {
            testChannel().catch((err) => showError(err, '测试飞书通道'));
          }
        });
      }
    }

    function switchTab(name) {
      $$('#teamTabs [data-team-tab]').forEach((b) => b.classList.toggle('is-active', b.dataset.teamTab === name));
      $$('.team__pane[data-team-pane]').forEach((p) => { p.hidden = p.dataset.teamPane !== name; });
      if (name === 'mail') loadMail().catch((e) => showError(e, '读取信箱'));
      if (name === 'decision') loadDecisions().catch((e) => showError(e, '读取决定池'));
      if (name === 'tasks') loadTasks().catch((e) => showError(e, '读取任务记录'));
      if (name === 'schedule') loadSchedules().catch((e) => showError(e, '读取定时任务'));
      if (name === 'stats') loadStats().catch((e) => showError(e, '读取统计'));
      if (name === 'channel') {
        loadChannels().catch((e) => showError(e, '读取通道'));
        ConnectorCenter.open();
      }
    }

    function agentOf(id) {
      return ((state && state.agents) || []).find((a) => a.agent_id === id) || null;
    }

    function nameOf(id) {
      if (!id || id === 'owner') return '你';
      const a = agentOf(id);
      return (a && a.name) || id;
    }

    function avatarOf(id) {
      const a = agentOf(id);
      if (!a || !a.avatar) return esc(String(nameOf(id)).slice(0, 1));
      return `<img src="${esc(api.url('/' + a.avatar))}" alt="">`;
    }

    function roomTitle(id) {
      if (id === 'team') return { name: '全员群', sub: '群聊 · 全员可见' };
      const rest = String(id).replace(/^dm:/, '');
      const ps = rest.split('__');
      if (ps.includes('owner')) {
        const other = ps.find((p) => p !== 'owner') || '';
        return { name: '与 ' + nameOf(other) + ' 私聊', sub: '你与队员 · 主策划可见' };
      }
      return { name: ps.map(nameOf).join(' ⇄ '), sub: '队员私聊 · 旁听只读' };
    }

    function composeMode() {
      if (room === 'team') return { ok: true, hint: '群聊 · 全员可见' };
      const r = rooms.find((x) => x.room === room);
      const ps = (r && r.participants) || String(room).replace(/^dm:/, '').split('__');
      if (ps.includes('owner')) {
        const other = ps.find((p) => p !== 'owner') || '';
        return { ok: true, hint: '与 ' + nameOf(other) + ' 私聊 · 主策划可见' };
      }
      return { ok: false, hint: '旁听：仅可查看，队伍私聊不能插话' };
    }

    function timeOf(at) {
      const s = String(at || '');
      return s.length >= 16 ? s.slice(11, 16) : s;
    }

    async function reload() {
      const pill = $('teamPill');
      try {
        state = await api.route('/team/state');
        const r = await api.route('/team/rooms');
        rooms = (r && r.rooms) || [];
        if (!rooms.some((x) => x.room === room)) room = 'team';
        msgs = await loadMsgs();
        if (pill) {
          const backlog = state.mail_backlog || 0;
          const bud = (S.mode && S.mode.effective === 'team' && S.mode.budget) ? ` · 今日 ${num(S.mode.budget.today_tokens, 0)} tokens` : '';
          pill.textContent = `${(state.agents || []).length} 位成员 · ${rooms.length} 个房间 · 积压 ${backlog}${bud}`;
        }
      } catch (e) {
        state = null; rooms = []; msgs = [];
        if (pill) pill.textContent = '读取失败';
        showError(e, '读取团队');
      }
      renderRooms();
      renderMsgs();
      renderCompose();
      renderMembers();
      const mailPane = document.querySelector('.team__pane[data-team-pane="mail"]');
      if (mailPane && !mailPane.hidden) loadMail().catch(() => {});
      const dpPane = document.querySelector('.team__pane[data-team-pane="decision"]');
      if (dpPane && !dpPane.hidden) loadDecisions().catch(() => {});
      const schPane = document.querySelector('.team__pane[data-team-pane="schedule"]');
      if (schPane && !schPane.hidden) loadSchedules().catch(() => {});
      const tkPane = document.querySelector('.team__pane[data-team-pane="tasks"]');
      if (tkPane && !tkPane.hidden) loadTasks().catch(() => {});
      const stPane = document.querySelector('.team__pane[data-team-pane="stats"]');
      if (stPane && !stPane.hidden) loadStats().catch(() => {});
      const chPane = document.querySelector('.team__pane[data-team-pane="channel"]');
      if (chPane && !chPane.hidden) {
        loadChannels().catch(() => {});
        ConnectorCenter.load().catch(() => {});
      }
    }

    async function loadMsgs() {
      const r = await api.tool('msg.list', { room, limit: '200' });
      return (r && r.messages) || [];
    }

    async function setRoom(id) {
      room = id;
      reply = '';
      renderRooms();
      try {
        msgs = await loadMsgs();
      } catch (e) {
        msgs = [];
        showError(e, '读取消息');
      }
      renderMsgs();
      renderCompose();
    }

    function renderRooms() {
      const box = $('teamRooms');
      if (!box) return;
      if (!rooms.length) {
        box.innerHTML = `<div class="team-empty">还没有房间<br>先招人，再来发言</div>`;
        return;
      }
      box.innerHTML = rooms.map((r) => {
        const t = roomTitle(r.room);
        const on = r.room === room ? ' is-on' : '';
        return `<button class="team-room${on}" type="button" data-room="${esc(r.room)}">${esc(t.name)}<em>${esc(t.sub)}</em></button>`;
      }).join('');
    }

    function modelTagsOn() {
      const mt = $('teamModelTags');
      return !mt || mt.checked;
    }

    // 成员实际模型信息：优先 identity.model，其次顶层 model；未绑定/失效明确标注
    function modelInfo(a) {
      const src = (a && a.identity && a.identity.model) || (a && a.model) || {};
      const st = src.status || 'unbound';
      const text = { bound: '已绑定', default: '默认路由 · 未绑定', invalid: '路由失效 · 已回退', unbound: '未绑定模型' }[st] || st;
      const tone = { bound: 'is-ok', default: 'is-warn', invalid: 'is-bad', unbound: 'is-bad' }[st] || '';
      return { model: src, status: st, statusText: text, tone, name: src.model || '' };
    }

    function bubble(m) {
      const s = m.sender || {};
      const mine = s.kind === 'owner';
      const mid = mine ? '' : (s.agent_id || '');
      const memberAttr = mid ? ` data-member="${esc(mid)}"` : '';
      const modelTag = mid && modelTagsOn() && s.model
        ? `<span class="bub__model" title="${esc(s.model_status || '')}">${esc(s.model)}</span>` : '';
      const refs = (m.refs || []).map((x) => `<span class="bub__ref">${esc((x && x.type) || 'ref')}:${esc((x && x.id) || '')}</span>`).join('');
      const rep = m.reply_to ? `<div class="bub__reply">↳ 回复 ${esc(m.reply_to)}</div>` : '';
      return `<div class="bub${mine ? ' is-me' : ''}" data-msg="${esc(m.msg_id)}">
        <div class="bub__av"${memberAttr}>${avatarOf(s.agent_id)}</div>
        <div class="bub__body">
          <div class="bub__who">
            <b${memberAttr}>${esc(s.name || s.agent_id || '?')}</b>
            ${s.role ? `<span>${esc(s.role)}</span>` : ''}
            ${modelTag}
            <span class="bub__tag${mine ? ' is-owner' : ''}">${esc(s.kind || '')}</span>
            <span>${esc(timeOf(m.at))}</span>
          </div>
          ${rep}
          <div class="bub__box">${esc(m.body)}</div>
          ${refs ? `<div class="bub__refs">${refs}</div>` : ''}
          <div class="bub__tools"><button type="button" data-reply="${esc(m.msg_id)}">引用</button></div>
        </div>
      </div>`;
    }

    function renderMsgs() {
      const box = $('teamMsgs');
      if (!box) return;
      if (!msgs.length) {
        box.innerHTML = `<div class="team-empty">这个房间还没有消息${room === 'team' ? '<br>说句话，让主策划把它变成一封信封' : ''}</div>`;
        return;
      }
      box.innerHTML = msgs.map(bubble).join('');
      box.scrollTop = box.scrollHeight;
    }

    function renderCompose() {
      const mode = composeMode();
      const hint = $('teamComposeHint');
      const ta = $('teamInput');
      const btn = $('teamSend');
      if (hint) hint.textContent = mode.hint;
      if (ta) {
        ta.disabled = !mode.ok;
        ta.placeholder = mode.ok ? 'Ctrl+Enter 发送；点上方成员插入 @' : '仅可查看，不能插话';
        if (!mode.ok) ta.value = '';
      }
      if (btn) btn.disabled = !mode.ok;
      const men = $('teamMentions');
      if (men) {
        men.innerHTML = ((state && state.agents) || [])
          .map((a) => `<button type="button" data-mention="${esc(a.name)}">@${esc(a.name)}</button>`)
          .join('');
      }
      const cr = $('teamClearReply');
      if (cr) cr.hidden = !reply;
      if (cr && reply) cr.textContent = '取消引用 ' + reply.slice(0, 18);
    }

    function renderMembers() {
      const box = $('teamMembers');
      if (!box) return;
      const list = (state && state.agents) || [];
      if (!list.length) {
        box.innerHTML = `<div class="team-empty">还没有成员<br>用 team.agent.hire 招第一个，昵称与头像由他自己决定</div>`;
        return;
      }
      box.innerHTML = list.map((a) => {
        const caps = a.capabilities || {};
        const capHtml = Object.keys(caps)
          .sort((x, y) => (caps[y] || 0) - (caps[x] || 0))
          .slice(0, 4)
          .map((k) => `<span class="mcard__cap">${esc(k)} ${num(caps[k], 2)}</span>`).join('');
        const hist = (a.history || []).slice(0, 3).map((h) => {
          const to = h.active ? '至今' : ago(h.to_at);
          return `${esc(h.slot_key)} · ${esc(h.reason || '调岗')} · ${to}`;
        }).join('<br>');
        const mi = modelInfo(a);
        const modelLine = `<div class="mcard__model">
          <b>${esc(mi.name || '未绑定模型')}</b>
          <span class="mtag ${mi.tone}">${esc(mi.statusText)}</span>
          ${mi.model.provider ? `<span class="mtag">${esc(mi.model.provider)}</span>` : ''}
        </div>`;
        return `<div class="mcard" data-member="${esc(a.agent_id)}" role="button" tabindex="0" title="点击查看身份卡与模型">
          <div class="mcard__av">${avatarOf(a.agent_id)}</div>
          <div class="mcard__body">
            <b>${esc(a.name)}</b><em>${esc(a.role_title || a.slot || '')}</em>
            ${modelLine}
            <div class="mcard__caps">${capHtml}${a.name_source === 'fallback' ? '<span class="mcard__cap">词表取名</span>' : ''}</div>
            ${hist ? `<div class="mcard__hist">${hist}</div>` : ''}
          </div>
        </div>`;
      }).join('');
    }

    // 成员身份卡详情（PC-34 与 PC-52 共用：身份、权限、模型、用量）
    function openMember(id) {
      const a = agentOf(id);
      const modal = $('mMember');
      const box = $('memberDetail');
      if (!a || !modal || !box) return;
      const idn = a.identity || {};
      const mi = modelInfo(a);
      const caps = a.capabilities || {};
      const capHtml = Object.keys(caps)
        .sort((x, y) => (caps[y] || 0) - (caps[x] || 0))
        .map((k) => `<span class="mcard__cap">${esc(k)} ${num(caps[k], 2)}</span>`).join('');
      const u = a.usage || {};
      const hist = (a.history || []).map((h) => {
        const to = h.active ? '至今' : ago(h.to_at);
        return `<div>${esc(h.slot_key)} · ${esc(h.reason || '调岗')} · ${to}</div>`;
      }).join('');
      const tools = idn.tools || {};
      const perms = idn.permissions || {};
      const oc = idn.output_contract || {};
      const mt = $('mmTitle');
      if (mt) mt.textContent = `${a.name || a.agent_id} · 身份卡`;
      box.innerHTML = `<div class="md">
        <div class="md__hd">
          <div class="md__av">${avatarOf(a.agent_id)}</div>
          <div>
            <b>${esc(a.name || a.agent_id)}</b><em>${esc(a.role_title || a.slot || '')}${a.slot ? '（' + esc(a.slot) + '）' : ''}</em>
            <div class="md__tags">
              <span class="mtag">${esc(idn.schema || 'team.identity@1')}</span>
              ${mi.name ? `<span class="mtag ${mi.tone}">${esc(mi.name)}</span>` : ''}
              <span class="mtag ${mi.tone}">${esc(mi.statusText)}</span>
            </div>
          </div>
        </div>
        <div class="md__sec">
          <h4>职责</h4>
          <div>${esc(idn.duties || '—')}</div>
          <div class="md__tags">${capHtml || '<span class="mtag">无能力权重</span>'}</div>
        </div>
        <div class="md__sec">
          <h4>权限</h4>
          <div class="md__kv">
            <span>读写</span><span>${idn.can_write ? '可读写（写/执行仍需批准）' : '只读（禁止写/执行工具）'}</span>
            <span>can_write</span><span><code>${idn.can_write ? 'true' : 'false'}</code></span>
            <span>工具白名单</span><span><code>${num(tools.count, 0)} 个（只读 ${num(tools.readonly_count, 0)} / 写执行 ${num(tools.write_count, 0)}）</code></span>
            <span>输出契约</span><span><code>${esc(oc.schema || 'opinion.card@1')} · headline ≤ ${num(oc.headline_max_chars, 40)} 字 · doc_path 必填</code></span>
            ${perms.approval ? `<span>审批</span><span>${esc(perms.approval)}</span>` : ''}
          </div>
        </div>
        <div class="md__sec">
          <h4>模型与用量</h4>
          <div class="md__kv">
            <span>model_route_id</span><span><code>${num(mi.model.requested_route_id, 0)}${mi.model.bound ? '（已绑定）' : '（未绑定）'}</code></span>
            <span>实际模型</span><span><code>${esc(mi.name || '未绑定')}</code></span>
            <span>provider</span><span><code>${esc(mi.model.provider || '—')}</code></span>
            <span>base_url</span><span><code>${esc(mi.model.base_url_masked || '—')}</code></span>
            <span>路由状态</span><span><span class="mtag ${mi.tone}">${esc(mi.statusText)}</span>${mi.model.note ? ' ' + esc(mi.model.note) : ''}</span>
            <span>累计用量</span><span><code>${num(u.tokens != null ? u.tokens : u.total, 0)} tokens · ${num(u.calls, 0)} 次调用</code></span>
          </div>
        </div>
        ${hist ? `<div class="md__sec"><h4>任职履历</h4><div class="md__hist">${hist}</div></div>` : ''}
      </div>`;
      modal.hidden = false;
    }

    async function loadMail() {
      const box = $('teamMail');
      if (!box) return;
      box.innerHTML = `<div class="team-empty">读取信箱…</div>`;
      const mail = (state && state.mail) || {};
      const ids = Object.keys(mail);
      const chips = ids.map((id) => {
        const m = mail[id];
        return `<span class="team-mail__chip">${esc(nameOf(id))} · 收 ${m.inbox || 0} / 办 ${m.processing || 0} / 毕 ${m.done || 0}</span>`;
      }).join('');
      let items = [];
      try {
        const r = await api.tool('mailbox.list', { state: 'inbox', limit: '50' });
        items = (r && r.items) || [];
      } catch (e) { /* 离线时空列表即可 */ }
      const rows = items.map((it) => `<div class="team-mail__row">
          <b>${esc(it.title || it.event_id || '—')}</b>
          <span>${esc(nameOf(it.agent_id))} · ${esc(it.kind || '')} · ${esc(it.priority || '')} · ${esc(timeOf(it.received_at))}</span>
        </div>`).join('');
      box.innerHTML = `<div class="team-mail__sum">${chips || '<span class="team-mail__chip">还没有成员</span>'}</div>
        <div class="team-mail__list">${rows || '<div class="team-mail__row"><span>收件箱是空的</span></div>'}</div>`;
    }

    async function loadDecisions() {
      const box = $('teamDecisions');
      if (!box) return;
      if (!pool) box.innerHTML = `<div class="team-empty">读取决定池…</div>`;
      pool = await api.route('/team/decisions');
      renderDecisions();
    }

    function decCard(it) {
      const opts = (it.options || []);
      const chips = opts.map((o) => {
        const on = o.id === it.default ? ' is-default' : '';
        const label = o.label && o.label !== o.id ? ' · ' + esc(o.label) : '';
        const cost = o.cost ? '（代价 ' + esc(o.cost) + '）' : '';
        return `<span class="dp-card__opt${on}">${esc(o.id)}${label}${cost}</span>`;
      }).join('');
      const badge = it.auto_replay ? `<span class="dp-card__badge">沿用 · 第 ${Number((it.history && it.history.hits) || 0) + 1} 次</span>` : '';
      const headline = it.headline || it.question || '';
      const rec = it.recommendation || '';
      const need = it.need_user === true ? '<span class="dp-card__badge">需你拍板</span>' : '';
      const dlv = dlvBadge(it.delivery || null);
      const dlvNote = it.delivery && it.delivery.note ? `<div class="dp-card__meta">${esc(it.delivery.note)}</div>` : '';
      const cyc = it.cycle_id ? `<span class="dp-card__meta">cycle ${esc(it.cycle_id)}</span>` : '';
      const docPath = it.doc_path == null ? '' : String(it.doc_path).trim();
      const docBtn = docPath
        ? `<button type="button" class="ghost-btn dp-card__doc" data-doc="${esc(docPath)}" data-doc-title="${esc(it.title || '详细文档')}">查看详细文档</button>`
        : '<span class="dp-card__meta">旧卡无详细文档</span>';
      const ops = (it.opinions || []).map((o) => {
        const mtag = o.model && modelTagsOn() ? ` <span class="dec__model">${esc(o.model)}</span>` : '';
        return `<div>· ${esc(o.role || o.agent_id)}（${esc(o.stance)}，${esc(o.confidence)}）${mtag}：${esc(o.text)}</div>`;
      }).join('');
      const ev = (it.evidence || []).map((x) => `<div>· ${esc(x.path || '')} ${esc(x.quote || '')}</div>`).join('');
      const hist = it.history
        ? `同类已决 ${num(it.history.hits, 0)} 次${it.history.last_opt ? ' · 上次 ' + esc(it.history.last_opt) : ''}`
        : '';
      const decided = it.decided_opt ? `裁决 ${esc(it.decided_opt)} · ${esc(it.decided_by || '')}` : '';
      const due = it.due ? String(it.due).slice(5, 16).replace('T', ' ') : '';
      const actions = String(it.state) === 'pending'
        ? `<div class="dp-card__actions">
            <button type="button" class="is-primary" data-decide="${esc(it.decision_id)}" data-opt="${esc(it.default)}">采纳 ${esc(it.default)}</button>
            ${opts.filter((o) => o.id !== it.default).map((o) => `<button type="button" data-decide="${esc(it.decision_id)}" data-opt="${esc(o.id)}" data-change="1">改 ${esc(o.id)}</button>`).join('')}
            <button type="button" data-revoke="${esc(it.decision_id)}">撤销</button>
          </div>`
        : '';
      return `<div class="dp-card${it.auto_replay ? ' is-replay' : ''}">
        <div class="dp-card__headline">${esc(headline)}</div>
        <div class="dp-card__row">${badge}${need}${dlv}${docBtn}</div>
        ${dlvNote}${cyc}
        <div class="dp-card__q">${esc(it.question || it.title || '')}</div>
        ${rec ? `<div class="dp-card__rec"><b>推荐</b>${esc(rec)}</div>` : ''}
        <div class="dp-card__opts">${chips}</div>
        <div class="dp-card__meta">${esc(it.kind || 'choice')}${due ? ' · 截止 ' + esc(due) : ''}${it.default ? ' · 默认 ' + esc(it.default) : ''}${it.legacy_card ? ' · 旧卡兼容读' : ''}</div>
        ${decided ? `<div class="dp-card__meta">${decided}</div>` : ''}
        <details class="dp-card__more"><summary>推荐 / 意见 / 证据</summary>
          <div class="dp-card__body">
            <div>主策划：${esc(it.planner_opinion || '—')}</div>
            <div>分歧：${esc(it.disagreement || '—')}</div>
            ${ops}${ev}
            ${hist ? `<div class="dp-card__meta">${hist}</div>` : ''}
          </div>
        </details>
        ${actions}
      </div>`;
    }

    function renderDecisions() {
      const box = $('teamDecisions');
      if (!box) return;
      const cols = (pool && pool.columns) || {};
      const counts = (pool && pool.counts) || {};
      const defs = [['pending', '待决'], ['decided', '已决'], ['auto', '自动沿用'], ['revoked', '已撤销']];
      box.innerHTML = defs.map(([k, label]) => {
        const list = cols[k] || [];
        return `<div class="dp__col">
          <header><b>${esc(label)}</b><span>${num(counts[k], 0)}</span></header>
          ${list.length ? list.map(decCard).join('') : '<div class="team-empty">空</div>'}
        </div>`;
      }).join('');
    }

    async function decide(id, opt, revoke, change) {
      const body = { decision: id };
      if (opt) body.option = opt;
      if (revoke) body.revoke = '1';
      if (change) body.change = '1';
      const r = await api.post('/decision/decide', body);
      await loadDecisions();
      toast(revoke ? '已撤销' : '已裁决 ' + ((r && r.option) || opt || ''), 'ok');
    }

    function schTime(iso) {
      const s = String(iso || '');
      return s.length >= 16 ? s.slice(5, 16).replace('T', ' ') : '—';
    }

    function schById(id) {
      return ((sch && sch.jobs) || []).find((j) => j.id === id) || null;
    }

    async function loadSchedules() {
      const box = $('teamSchedules');
      if (!box) return;
      if (!sch) box.innerHTML = `<div class="team-empty">读取定时任务…</div>`;
      sch = await api.route('/team/schedules');
      renderSchedules();
    }

    function renderSchedules() {
      const box = $('teamSchedules');
      if (!box) return;
      const jobs = (sch && sch.jobs) || [];
      if (!jobs.length) {
        box.innerHTML = `<div class="team-empty">还没有定时任务<br>用下面的表单建一个，保存后每 15 秒检查一次是否到点</div>`;
        return;
      }
      box.innerHTML = jobs.map((j) => {
        const last = j.last || null;
        const lastTxt = last
          ? (last.ok
            ? `${esc(last.priority || '')} · 相关 ${num(last.relevance, 2)} · ${esc(String(last.ms || 0))} ms`
            : `失败 · ${esc(last.error || '')}`)
          : '还没跑过';
        const args = j.args && Object.keys(j.args).length ? JSON.stringify(j.args) : '';
        return `<div class="sch__row${j.enabled ? '' : ' is-off'}">
          <div><b>${esc(j.name)}</b><em>${esc(j.id)} · ${esc(j.tool)} ${esc(args)}</em></div>
          <div><b>${esc(j.expr)}</b><em>${j.enabled ? '启用' : '已停用'} · 连续失败 ${num(j.fail_count, 0)}</em></div>
          <div><b>${esc(schTime(j.next_run))}</b><em>下次</em></div>
          <div><b>${esc(schTime(j.last_run))}</b><em>上次</em></div>
          <div><em style="margin:0">${lastTxt}</em></div>
          <div class="sch__ops">
            <button type="button" class="is-primary" data-run="${esc(j.id)}">运行</button>
            <button type="button" data-toggle="${esc(j.id)}" data-on="${j.enabled ? '0' : '1'}">${j.enabled ? '停用' : '启用'}</button>
            <button type="button" data-edit="${esc(j.id)}">编辑</button>
            <button type="button" data-del="${esc(j.id)}">删除</button>
          </div>
        </div>`;
      }).join('');
    }

    function fillForm(id) {
      const j = id ? schById(id) : null;
      const set = (el, v) => { if (el) el.value = v; };
      set($('schName'), j ? j.name : '');
      set($('schExpr'), j ? j.expr : 'daily 09:00');
      set($('schTool'), j ? j.tool : 'rag.search');
      set($('schArgs'), j && j.args && Object.keys(j.args).length ? JSON.stringify(j.args) : '');
      set($('schThreshold'), j ? String(j.notify_threshold) : '0.6');
      const rel = $('schRelate');
      if (rel) rel.checked = j ? !!j.relate_to_goal : true;
      const en = $('schEnabled');
      if (en) en.checked = j ? !!j.enabled : true;
      const hint = $('schHint');
      if (hint) hint.textContent = j ? `正在编辑 ${j.id}；保存后立即生效` : '保存即生效，下次运行时间立刻重算';
      const name = $('schName');
      if (name) name.dataset.jobId = j ? j.id : '';
      if (name) name.focus();
    }

    async function saveJob() {
      const id = ($('schName') && $('schName').dataset.jobId) || '';
      const name = (($('schName') && $('schName').value) || '').trim();
      const expr = (($('schExpr') && $('schExpr').value) || '').trim();
      const tool = (($('schTool') && $('schTool').value) || '').trim();
      const args = (($('schArgs') && $('schArgs').value) || '').trim();
      if (!name) { toast('先给任务起个名字', 'warn'); return; }
      if (!expr) { toast('表达式不能为空', 'warn'); return; }
      if (!tool) { toast('工具不能为空', 'warn'); return; }
      if (args) {
        try {
          const v = JSON.parse(args);
          if (!v || typeof v !== 'object' || Array.isArray(v)) throw new Error('必须是对象');
        } catch (e) {
          toast('参数要是 JSON 对象，如 {"q":"AI 大事"}', 'warn');
          return;
        }
      }
      const body = {
        name,
        expr,
        tool,
        relate_to_goal: $('schRelate') && $('schRelate').checked ? '1' : '0',
        notify_threshold: ($('schThreshold') && $('schThreshold').value) || '0.6',
        enabled: $('schEnabled') && $('schEnabled').checked ? '1' : '0',
        args: args || '{}',
      };
      if (id) body.id = id;
      await api.post('/schedule/save', body);
      await loadSchedules();
      fillForm('');
      toast(id ? '任务已更新' : '任务已创建', 'ok');
    }

    async function runJob(id) {
      toast('正在执行 ' + id + '…', 'ok');
      const r = await api.post('/schedule/run', { id });
      await loadSchedules();
      if (r && r.ok) toast(`跑完了 · ${r.priority || 'p2'} · 相关度 ${num(r.relevance, 2)}`, 'ok');
      else toast('执行失败：' + ((r && r.error) || '看上次结果'), 'warn');
    }

    async function toggleJob(id, on) {
      await api.post('/schedule/save', { id, enabled: on ? '1' : '0' });
      await loadSchedules();
      toast(on ? '已启用' : '已停用', 'ok');
    }

    async function deleteJob(id) {
      await api.post('/schedule/save', { id, delete: '1' });
      await loadSchedules();
      toast('已删除 ' + id, 'ok');
    }

    async function loadStats() {
      const box = $('teamStats');
      if (!box) return;
      if (!st) box.innerHTML = `<div class="team-empty">统计中…</div>`;
      st = await api.route('/team/stats');
      renderStats();
    }

    function renderStats() {
      const box = $('teamStats');
      if (!box) return;
      const slots = (st && st.slots) || [];
      const funnel = (st && st.funnel) || {};
      const talk = (st && st.talk) || {};
      const cost = (st && st.cost) || {};
      const cards = slots.map((s) => {
        const rows = (s.agents || []).map((a) => {
          const low = a.insufficient;
          return `<div class="st__row">
            <span><b>${esc(a.name || a.agent_id)}</b> <em style="font-style:normal;font-size:10px;color:var(--text-3)">${esc(a.role || '')}</em></span>
            <span>${num(a.tasks, 0)}</span>
            <span>${num(a.completion, 2)}</span>
            <span>${num(a.first_pass, 2)}</span>
            <span>${num(a.adoption, 2)}</span>
            <span class="${low ? 'is-low' : ''}">${num(a.score, 3)}</span>
            <span class="${low ? 'is-low' : ''}">${low ? '样本不足' : num(a.sample, 0) + ' 样本'}</span>
          </div>`;
        }).join('');
        const best = s.best ? `${esc(s.best.name || s.best.agent_id)} · ${num(s.best.score, 3)}` : '样本不足';
        return `<div class="st__card">
          <div class="st__hd"><b>${esc(s.title || s.slot_key)}</b><em>最佳：${best} · 在岗 ${(s.holders || []).length}</em></div>
          <div class="st__row is-head"><span>成员</span><span>任务</span><span>完成率</span><span>一次通过</span><span>采纳</span><span>绩效</span><span>样本</span></div>
          ${rows || `<div class="team-empty">这个岗位还没有任务记录</div>`}
        </div>`;
      }).join('');

      const outbox = (funnel.outbox || []).map((o) => `${esc(o.state)} ${num(o.count, 0)}`).join(' · ') || '—';
      const events = funnel.events ? Object.keys(funnel.events).reduce((acc, k) => { acc += `${k}:${Object.values(funnel.events[k] || {}).reduce((a, b) => a + Number(b || 0), 0)} `; return acc; }, '') : '—';
      const rooms = (talk.rooms || []).slice(0, 4).map((r) => `${esc(r.room)} ${num(r.count, 0)}`).join(' · ') || '—';
      box.innerHTML = (cards || `<div class="team-empty">还没有岗位绩效数据</div>`) + `
        <div class="st__card">
          <div class="st__hd"><b>漏斗与花费</b><em>${esc(st && st.generated_at || '')}</em></div>
          <div class="st__sum">
            <span>信封 ${events}</span>
            <span>投递 ${outbox}</span>
            <span>对话 ${rooms}</span>
            <span>tokens ${num(cost.total_tokens, 0)}</span>
          </div>
        </div>`;
    }

    function chById(id) {
      return ((ch && ch.channels) || []).find((x) => String(x.id) === String(id)) || null;
    }

    // PC-22：真实飞书投递状态徽标
    function dlvBadge(d) {
      if (!d || !d.state) return '';
      if (d.state === 'acked') return '<span class="dlv is-ok">回调已确认</span>';
      if (d.state === 'sent') return `<span class="dlv ${d.callback ? 'is-warn' : 'is-ok'}">${d.callback ? '已发送 · 等待回调' : '已发送 · 仅通知'}</span>`;
      if (d.state === 'not_connected') return '<span class="dlv is-warn">未连接 · 未外发</span>';
      if (d.state === 'failed') return '<span class="dlv is-bad">发送失败</span>';
      return `<span class="dlv">${esc(d.state)}</span>`;
    }

    async function loadChannels() {
      const box = $('teamChannelStatus');
      if (!box) return;
      if (!ch) box.innerHTML = `<div class="cc-note">读取通道状态…</div>`;
      try {
        ch = await api.route('/team/channels');
      } catch (e) {
        box.innerHTML = `<div class="cc-note">读取通道状态失败：${esc((e && e.message) || e)}</div>`;
        return;
      }
      renderChannels();
    }

    function renderChannels() {
      const box = $('teamChannelStatus');
      const dbox = $('teamChannelDeliveries');
      if (!box) return;
      const real = (ch && ch.real) || {};
      const conn = real.connected === true;
      box.innerHTML = `<div class="tch__row">
          <span class="dlv ${conn ? 'is-ok' : 'is-warn'}">${conn ? '已连接' : '未连接'}</span>
          <b>${esc(real.provider === 'feishu' ? '飞书' : (real.provider || '—'))}</b>
          <span class="mono-label">${esc(real.state_label || real.state || '未配置')}${real.mode ? ' · ' + esc(real.mode_label || real.mode) : ''}${real.target_masked ? ' · 目标 ' + esc(real.target_masked) : ''}</span>
        </div>
        <div class="tch__row">${esc(real.note || (ch && ch.note) || '')}</div>
        <div class="cta">
          ${conn ? '<button class="ghost-btn btn--sm" type="button" data-ch-test="1">通过飞书发测试卡片</button>' : ''}
          <button class="ghost-btn btn--sm" type="button" data-ch-open="1">${conn ? '打开通道平台' : '去连接飞书'}</button>
        </div>`;
      if (dbox) {
        const list = (ch && ch.deliveries) || [];
        dbox.innerHTML = `<div class="mono-label" style="margin-bottom:4px">最近真实投递（不产生假 outbox）</div>` + (list.length
          ? list.slice(0, 8).map((d) => `<div class="tch__row"><span class="dlv ${d.ok ? (d.callback ? 'is-warn' : 'is-ok') : 'is-bad'}">${d.ok ? (d.callback ? '已发送 · 待回调' : '已通知') : '失败'}</span><span>${esc(d.decision_id || '')} · ${esc(String(d.at_iso || '').slice(5, 16).replace('T', ' '))}${d.error ? ' · ' + esc(d.error) : ''}</span></div>`).join('')
          : '<div class="alist__empty">还没有真实投递记录。未连接飞书时，决定卡只在决定池里裁决；连接后决定卡会自动发到飞书。</div>');
      }
    }

    function fillChannel(id) {
      const c = id ? chById(id) : null;
      const set = (el, v) => { if (el) el.value = v; };
      set($('chKind'), c ? c.kind : 'feishu');
      set($('chLabel'), c ? c.label : '');
      set($('chTarget'), c ? c.target : '');
      set($('chSecret'), '');
      const caps = c && c.caps ? [c.caps.can_reply ? 'reply' : '', c.caps.can_exec ? 'exec' : ''].filter(Boolean).join(',') : '';
      set($('chCaps'), caps);
      const en = $('chEnabled');
      if (en) en.checked = c ? !!c.enabled : true;
      const hint = $('chHint');
      if (hint) hint.textContent = c ? `正在编辑 #${c.id}；secret 留空表示不改` : '回调：POST /channel/callback/<token>；签名 = HMAC-SHA256(secret, "<ts>.<body>")';
      const label = $('chLabel');
      if (label) label.dataset.chId = c ? c.id : '';
      if (label) label.focus();
    }

    async function saveChannel() {
      const id = ($('chLabel') && $('chLabel').dataset.chId) || '';
      const label = (($('chLabel') && $('chLabel').value) || '').trim();
      if (!label) { toast('先给通道起个名字', 'warn'); return; }
      const body = {
        kind: ($('chKind') && $('chKind').value) || 'feishu',
        label,
        target: ($('chTarget') && $('chTarget').value) || '',
        caps: ($('chCaps') && $('chCaps').value) || '',
        enabled: $('chEnabled') && $('chEnabled').checked ? '1' : '0',
      };
      const secret = ($('chSecret') && $('chSecret').value) || '';
      if (secret) body.secret = secret;
      if (id) body.id = id;
      await api.post('/channel/save', body);
      await loadChannels();
      fillChannel('');
      toast(id ? '通道已更新' : '通道已创建', 'ok');
    }

    async function testChannel() {
      const r = await api.post('/channel/test', {});
      toast((r && r.note) || '已通过真实飞书发送测试', 'ok');
      await loadChannels();
    }

    async function toggleChannel(id, on) {
      await api.post('/channel/save', { id, enabled: on ? '1' : '0' });
      await loadChannels();
      toast(on ? '通道已启用' : '通道已停用', 'ok');
    }

    async function deleteChannel(id) {
      await api.post('/channel/save', { id, delete: '1' });
      await loadChannels();
      toast('已删除通道 #' + id, 'ok');
    }

    // PC-22：团队任务页签——真实 tasks 表 + results 文件（非假数据）
    async function loadTasks() {
      const box = $('teamTasks');
      if (!box) return;
      if (!plan) box.innerHTML = `<div class="team-empty">读取任务记录…</div>`;
      plan = await api.route('/team/plan');
      renderTasks();
    }

    function renderTasks() {
      const box = $('teamTasks');
      if (!box) return;
      const cycles = (plan && plan.cycles && plan.cycles.cycles) || [];
      const counts = (plan && plan.tasks) || {};
      const cntTxt = Object.keys(counts).map((k) => `${k} ${num(counts[k], 0)}`).join(' · ') || '—';
      const head = `<div class="st__sum" style="margin-bottom:8px"><span>真实 cycle ${cycles.length}</span><span>任务状态：${esc(cntTxt)}</span></div>`;
      if (!cycles.length) {
        box.innerHTML = head + `<div class="team-empty">还没有真实任务记录<br>团队模式下用 plan.cycle 派活后，这里会列出每个 cycle 的任务、执行模型与结果（来自 tasks 表与 results 文件）</div>`;
        return;
      }
      box.innerHTML = head + cycles.map((c) => {
        const tasks = c.task_list || [];
        const outcome = c.outcome || {};
        const st = c.state || outcome.state || '';
        const tone = st === 'closed' ? 'is-ok' : (st === 'failed' ? 'is-bad' : 'is-warn');
        const rows = tasks.map((t) => {
          const res = t.result ? String(t.result).slice(0, 220) : '';
          return `<div class="tk__task"><b>${esc(t.goal || t.task_id || '')}</b>
            <span class="mtag ${t.state === 'done' ? 'is-ok' : (t.state === 'failed' ? 'is-bad' : 'is-warn')}">${esc(t.state || '')}</span>
            ${t.role_title ? `<span class="mtag">${esc(t.role_title)}</span>` : ''}
            ${t.model ? `<span class="mtag">${esc(t.model)}</span>` : ''}
            <div class="tk__res">${esc(t.task_id || '')}${t.agent_id ? ' · ' + esc(t.agent_id) : ''}${res ? ' · 结果：' + esc(res) : ''}</div>
          </div>`;
        }).join('');
        return `<div class="tk"><div class="tk__hd">
            <b>${esc(c.cycle_id || '')}</b>
            <span class="mtag ${tone}">${esc(st || '—')}</span>
            ${c.verdict ? `<span>verdict ${esc(c.verdict)}</span>` : ''}
            ${c.source ? `<span>source ${esc(c.source)}</span>` : ''}
            <span>任务 ${num(c.done, 0)}/${num(c.tasks, 0)}</span>
            <span>tokens ${num(c.tokens, 0)}</span>
            ${c.round ? `<span>round ${num(c.round, 0)}</span>` : ''}
          </div>${rows || '<div class="tk__task">没有任务明细</div>'}</div>`;
      }).join('');
    }

    async function post() {
      const ta = $('teamInput');
      const body = ((ta && ta.value) || '').trim();
      if (!body) return;
      const mode = composeMode();
      if (!mode.ok) { toast(mode.hint, 'warn'); return; }
      await api.post('/msg/send', { room, body, reply_to: reply, refs: '[]' });
      if (ta) ta.value = '';
      reply = '';
      await reload();
      toast('已发送', 'ok');
    }

    return { activate, reload };
  })();

  /* ------------------------------ 命令面板 ------------------------------ */
  const PALETTE = [
    { group: '动作', items: [
      { label: '新建对话', hint: 'N', icon: 'i-plus', action: () => Chat.newChat() },
      { label: '刷新全部', hint: 'R', icon: 'i-refresh', action: () => refreshAll() },
      { label: '折叠 / 展开侧栏', hint: 'Ctrl+B', icon: 'i-layers', action: () => $('railToggle').click() },
      { label: '检查面板', hint: 'Ctrl+J', icon: 'i-layers', action: () => $('btnInspector').click() },
      { label: '设置', hint: '', icon: 'i-sliders', action: openSettings },
    ] },
    { group: '对话', items: [
      { label: '对话', hint: 'G C', icon: 'i-chat', action: () => switchView('chat') },
      { label: '团队', hint: 'G M', icon: 'i-user', action: () => switchView('team') },
      { label: '建议', hint: 'G H', icon: 'i-cpu', action: () => switchView('assistant') },
      { label: '切换工作区', hint: 'ws', icon: 'i-layers', action: () => openWorkspaceModal() },
    ] },
    { group: '验证', items: [
      { label: '验证 / 整机（3D）', hint: 'G B', icon: 'i-code', action: () => switchView('bench') },
      { label: '验证 / 固件', hint: '', icon: 'i-cpu', action: () => switchView('firmware') },
      { label: '验证 / 资产', hint: 'G A', icon: 'i-db', action: () => switchView('assets') },
    ] },
    { group: '运行', items: [
      { label: '运行 / 运行日志', hint: 'G R', icon: 'i-activity', action: () => switchView('runs') },
      { label: '运行 / 编排', hint: 'G F', icon: 'i-branch', action: () => switchView('flow') },
      { label: '运行 / 审批', hint: '', icon: 'i-check', action: () => switchView('approvals') },
      { label: '运行交付链', hint: 'chain.run', icon: 'i-play', action: () => { switchView('flow'); setTimeout(() => $('runFlow').click(), 200); } },
    ] },
    { group: '扩展', items: [
      { label: '扩展 / 技能', hint: 'G K', icon: 'i-zap', action: () => switchView('skill') },
      { label: '扩展 / 插件', hint: '', icon: 'i-grid', action: () => switchView('plugins') },
      { label: '扩展 / 源码', hint: 'G S', icon: 'i-terminal', action: () => switchView('code') },
    ] },
  ];

  const Palette = (function () {
    let flat = [];
    let idx = 0;

    function open() {
      $('palette').hidden = false;
      $('paletteInput').value = '';
      render('');
      $('paletteInput').focus();
    }
    function close() { $('palette').hidden = true; }
    function render(q) {
      const query = q.trim().toLowerCase();
      flat = [];
      let html = '';
      PALETTE.forEach((g) => {
        const items = g.items.filter((it) => !query || it.label.toLowerCase().includes(query));
        if (!items.length) return;
        html += `<li class="p-group">${esc(g.group)}</li>`;
        items.forEach((it) => {
          flat.push(it);
          html += `<li data-i="${flat.length - 1}">${ICON(it.icon, 'ico ico--sm')}<span>${esc(it.label)}</span>${it.hint ? `<em>${esc(it.hint)}</em>` : ''}</li>`;
        });
      });
      if (!flat.length) html = `<li class="p-group">没有匹配项</li>`;
      $('paletteList').innerHTML = html;
      idx = 0;
      hi();
      $$('#paletteList li[data-i]').forEach((li) => {
        li.addEventListener('mouseenter', () => { idx = Number(li.dataset.i); hi(); });
        li.addEventListener('click', () => { idx = Number(li.dataset.i); run(); });
      });
    }
    function hi() {
      $$('#paletteList li[data-i]').forEach((li) => li.classList.toggle('is-active', Number(li.dataset.i) === idx));
    }
    function run() {
      const it = flat[idx];
      close();
      if (it) it.action();
    }
    function bind() {
      $('cmdBtn').addEventListener('click', open);
      $('paletteInput').addEventListener('input', (e) => render(e.target.value));
      document.addEventListener('keydown', (e) => {
        const on = (e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k';
        if (on) { e.preventDefault(); $('palette').hidden ? open() : close(); return; }
        if ($('palette').hidden) return;
        if (e.key === 'Escape') close();
        if (e.key === 'ArrowDown') { e.preventDefault(); idx = Math.min(flat.length - 1, idx + 1); hi(); }
        if (e.key === 'ArrowUp') { e.preventDefault(); idx = Math.max(0, idx - 1); hi(); }
        if (e.key === 'Enter') { e.preventDefault(); run(); }
      });
      $$('#palette [data-close]').forEach((el) => el.addEventListener('click', close));
    }
    return { bind, open };
  })();

  /* ------------------------------ 背景装饰 ------------------------------ */
  const FX = (function () {
    const canvas = $('fx');
    if (!canvas) return { bind() {} };
    const ctx = canvas.getContext('2d');
    const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    const GAP = 34;
    const BEAT = 2000;
    const SWEEP = 260;
    let W = 0, H = 0, raf = 0, last = 0;

    function resize() {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      W = window.innerWidth; H = window.innerHeight;
      canvas.width = Math.floor(W * dpr);
      canvas.height = Math.floor(H * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
    function draw(now) {
      ctx.clearRect(0, 0, W, H);
      const phase = (now % BEAT) / BEAT;
      const band = phase * (W + SWEEP * 2) - SWEEP;
      const cols = Math.ceil(W / GAP) + 1;
      const rows = Math.ceil(H / GAP) + 1;
      for (let r = 0; r < rows; r++) {
        for (let c = 0; c < cols; c++) {
          const x = c * GAP, y = r * GAP;
          const wave = Math.sin(c * 0.55 + r * 0.38 - now * 0.0015);
          const sw = Math.max(0, 1 - Math.abs(x - band) / SWEEP);
          const a = 0.02 + Math.max(0, wave) * 0.07 + sw * sw * 0.22;
          if (a < 0.03) continue;
          ctx.fillStyle = `rgba(255,${Math.round(88 - sw * 30)},72,${a.toFixed(3)})`;
          const s = 1.4 + sw * sw * 2.6;
          ctx.fillRect(x - s / 2, y - s / 2, s, s);
        }
      }
    }
    function loop(now) {
      raf = requestAnimationFrame(loop);
      draw(now);
    }
    function bind() {
      resize();
      window.addEventListener('resize', resize, { passive: true });
      if (reduced) { draw(0); return; }
      raf = requestAnimationFrame(loop);
      document.addEventListener('visibilitychange', () => {
        if (document.hidden) { cancelAnimationFrame(raf); raf = 0; }
        else if (!raf) { last = performance.now(); raf = requestAnimationFrame(loop); }
      });
      const spot = $('spotlight');
      let pending = 0;
      window.addEventListener('pointermove', (e) => {
        if (pending) return;
        pending = requestAnimationFrame(() => {
          spot.style.setProperty('--mx', e.clientX + 'px');
          spot.style.setProperty('--my', e.clientY + 'px');
          pending = 0;
        });
      }, { passive: true });
      document.addEventListener('pointerdown', (e) => {
        if (e.button !== 0) return;
        const ring = document.createElement('span');
        ring.className = 'click-ring';
        ring.style.left = e.clientX + 'px';
        ring.style.top = e.clientY + 'px';
        document.body.appendChild(ring);
        ring.addEventListener('animationend', () => ring.remove());
      }, { passive: true });
    }
    return { bind };
  })();

  /* ------------------------------ 通知中心（PC-32） ------------------------------ */
  const Notify = (function () {
    let es = null;
    let booted = false;
    const KINDS = ['suggestion', 'approval', 'decision', 'schedule', 'system'];
    const KIND_LABEL = { suggestion: '建议', approval: '待审批', decision: '决定', schedule: '定时', system: '系统' };

    function settings() { return (S.notify && S.notify.settings) || { dnd_start: '', dnd_end: '', desktop: true, categories: {} }; }
    function catOn(s, kind) { return !s.categories || s.categories[kind] !== false; }
    function inDnd(s) {
      if (!s.dnd_start || !s.dnd_end) return false;
      const [sh, sm] = String(s.dnd_start).split(':').map(Number);
      const [eh, em] = String(s.dnd_end).split(':').map(Number);
      if ([sh, sm, eh, em].some(Number.isNaN)) return false;
      const d = new Date();
      const cur = d.getHours() * 60 + d.getMinutes();
      const st = sh * 60 + sm;
      const en = eh * 60 + em;
      return st <= en ? (cur >= st && cur < en) : (cur >= st || cur < en);
    }
    function renderBadge() {
      const badge = $('bellBadge');
      const n = Number(S.notify.unread) || 0;
      if (badge) { badge.hidden = !n; badge.textContent = n > 99 ? '99+' : String(n); }
      const ab = $('navApprBadge');
      if (ab) {
        const cnt = (S.notify.entries || []).filter((e) => e.kind === 'approval' && !e.read).length;
        ab.hidden = !cnt;
        ab.textContent = String(cnt);
      }
    }
    function renderList() {
      const box = $('notifList');
      if (!box) return;
      const list = S.notify.entries || [];
      if (!list.length) { box.innerHTML = `<li class="rail__empty">暂无通知</li>`; return; }
      box.innerHTML = list.map((e) => `
        <li class="notif-item${e.read ? '' : ' is-unread'}" data-notif-id="${esc(e.id || '')}">
          <span class="notif-kind notif-kind--${esc(e.kind || 'system')}">${esc(KIND_LABEL[e.kind] || e.kind || '通知')}</span>
          <div class="notif-body"><b>${esc(e.title || '')}</b><p>${esc(e.headline || e.body || '')}</p><em class="mono-label">${ago(e.created_at)}${e.priority === 'high' ? ' · 高优先级' : ''}</em></div>
          ${e.read ? '' : '<i class="notif-dot"></i>'}
        </li>`).join('');
    }
    function renderSettings() {
      const s = settings();
      const ds = $('dndStart'); if (ds && document.activeElement !== ds) ds.value = s.dnd_start || '';
      const de = $('dndEnd'); if (de && document.activeElement !== de) de.value = s.dnd_end || '';
      const dk = $('notifDesktop'); if (dk) dk.checked = s.desktop !== false;
      $$('[data-notif-cat]').forEach((cb) => { cb.checked = catOn(s, cb.dataset.notifCat); });
      const perm = $('notifPerm');
      if (perm) {
        const st = ('Notification' in window) ? Notification.permission : 'unsupported';
        perm.textContent = st === 'granted' ? '桌面通知已授权' : st === 'denied' ? '桌面通知被拒绝（仅站内提醒）' : st === 'default' ? '尚未授权（勾选桌面通知会请求授权）' : '当前浏览器不支持桌面通知';
      }
    }
    function renderPanel() { renderList(); renderSettings(); }
    async function load() {
      try {
        const d = await api.route('/notifications?limit=50');
        S.notify.entries = d.entries || [];
        S.notify.unread = d.unread || 0;
        S.notify.settings = d.settings || settings();
        renderBadge();
        renderPanel();
      } catch (e) { /* daemon 离线时保持空态 */ }
    }
    async function markRead(id, all) {
      try {
        await api.control('/notifications/read', all ? { all: true } : { id });
        await load();
      } catch (e) { showError(e, '通知已读'); }
    }
    async function saveSettings(patch) {
      const s = settings();
      const next = Object.assign({}, s, patch);
      if (patch.categories) next.categories = Object.assign({}, s.categories || {}, patch.categories);
      try {
        const r = await api.control('/notifications/settings', next);
        S.notify.settings = r.settings || next;
        renderSettings();
      } catch (e) { showError(e, '通知设置'); }
    }
    function closePanel() { const p = $('notifPanel'); if (p) p.hidden = true; }
    function jump(link) {
      closePanel();
      if (!link) return;
      if (link.indexOf('chat:') === 0) { Chat.selectSession(link.slice(5)); return; }
      if (link.indexOf('assistant:') === 0) { switchView('assistant'); return; }
      if (link.indexOf('#') === 0) { switchView(link.slice(1)); return; }
      if (CRUMB[link]) { switchView(link); return; }
      switchView('approvals');
    }
    function maybeDesktop(entry) {
      const s = settings();
      if (!('Notification' in window) || Notification.permission !== 'granted') return;
      if (!s.desktop || inDnd(s) || !catOn(s, entry.kind)) return;
      if (!document.hidden && document.hasFocus()) return; // 失焦才弹
      try {
        const n = new Notification(entry.title || '玉衡通知', { body: entry.headline || entry.body || '', tag: entry.key || entry.id });
        n.onclick = () => { window.focus(); jump(entry.link); };
      } catch (e) { /* ignore */ }
    }
    function onEntry(entry, unread) {
      if (!entry || !entry.id) return;
      const list = S.notify.entries || [];
      if (list.some((x) => x.id === entry.id)) return;
      list.unshift(entry);
      S.notify.entries = list.slice(0, 100);
      S.notify.unread = (unread != null) ? unread : ((Number(S.notify.unread) || 0) + 1);
      renderBadge();
      renderPanel();
      if (!entry.read) maybeDesktop(entry);
    }
    function startSse() {
      if (es || !('EventSource' in window)) return;
      try {
        es = new EventSource(api.url('/notifications/stream'));
        es.onmessage = (m) => {
          let ev; try { ev = JSON.parse(m.data); } catch (e) { return; }
          if (ev.event === 'notification' && ev.entry) onEntry(ev.entry, ev.unread);
        };
        es.onerror = () => { /* EventSource 自动重连；离线时由轮询兜底 */ };
      } catch (e) { /* 不支持 SSE：降级轮询 */ }
    }
    function bind() {
      if (booted) return;
      booted = true;
      const bell = $('btnBell');
      if (bell) bell.addEventListener('click', (e) => {
        e.stopPropagation();
        const p = $('notifPanel');
        if (!p) return;
        p.hidden = !p.hidden;
        if (!p.hidden) { renderPanel(); load(); }
      });
      const close = $('notifClose'); if (close) close.addEventListener('click', closePanel);
      const all = $('notifReadAll'); if (all) all.addEventListener('click', () => markRead(null, true));
      document.addEventListener('click', (e) => {
        const p = $('notifPanel');
        if (!p || p.hidden) return;
        if (p.contains(e.target)) return;
        if (e.target.closest && e.target.closest('#btnBell')) return;
        closePanel();
      });
      const list = $('notifList');
      if (list) list.addEventListener('click', (e) => {
        const it = e.target.closest('[data-notif-id]');
        if (!it) return;
        const id = it.dataset.notifId;
        const entry = (S.notify.entries || []).find((x) => x.id === id);
        if (entry && !entry.read) { entry.read = true; markRead(id, false); }
        jump(entry && entry.link);
      });
      const panel = $('notifPanel');
      if (panel) panel.addEventListener('change', async (e) => {
        const t = e.target;
        if (t.id === 'notifDesktop') {
          if (t.checked && 'Notification' in window && Notification.permission === 'default') {
            try { const p = await Notification.requestPermission(); toast(p === 'granted' ? '桌面通知已授权' : '桌面通知未授权（仅站内提醒）', p === 'granted' ? 'ok' : 'bad'); } catch (err) { /* ignore */ }
            renderSettings();
          }
          await saveSettings({ desktop: t.checked });
          return;
        }
        if (t.id === 'dndStart' || t.id === 'dndEnd') {
          await saveSettings({ dnd_start: ($('dndStart') && $('dndStart').value) || '', dnd_end: ($('dndEnd') && $('dndEnd').value) || '' });
          return;
        }
        if (t.dataset && t.dataset.notifCat) {
          await saveSettings({ categories: { [t.dataset.notifCat]: t.checked } });
        }
      });
    }
    function start() {
      bind();
      load().then(() => startSse());
      setInterval(() => { load(); }, 25000); // 兜底轮询（SSE 断线也不丢未读）
    }
    return { start, reload: load, bind, renderBadge, kindLabel: (k) => KIND_LABEL[k] || k, kinds: KINDS };
  })();

  /* ------------------------------ 审批中心 + 自动审批规则（PC-31） ------------------------------ */
  const Approvals = (function () {
    let activated = false;
    function activate() { if (!activated) { activated = true; bind(); } reload(); }
    async function reload() {
      try { S.approvals = await api.route('/approvals'); } catch (e) { S.approvals = null; }
      render();
    }
    function render() {
      const d = S.approvals || {};
      const pending = d.pending || [];
      const rules = d.rules || [];
      const policy = d.policy || { allowed: [], forbidden: [] };
      const box = $('apprPending');
      if (box) {
        box.innerHTML = pending.length ? pending.map((p) => `
          <div class="appr-item">
            <input type="checkbox" data-appr-session="${esc(p.session || '')}" checked aria-label="选择该计划项">
            <div class="appr-item__main">
              <b>${esc(p.tool || '')}</b>
              <span class="mono-label">会话 ${esc(p.session || '')} · ${esc(p.safety || '')}</span>
              <pre class="appr-args">${esc(JSON.stringify(p.args || {}, null, 2))}</pre>
            </div>
            <div class="appr-act">
              <button class="btn btn--danger btn--sm" type="button" data-appr-act="approve" data-session="${esc(p.session || '')}">批准执行</button>
              <button class="ghost-btn btn--sm" type="button" data-appr-act="deny" data-session="${esc(p.session || '')}">拒绝</button>
            </div>
          </div>`).join('') : `<div class="empty"><b>没有待审批项</b><p>Agent 调用写 / 执行类工具时会挂起在这里，等你批准；默认全部需要人工确认。</p></div>`;
      }
      const rb = $('apprRules');
      if (rb) {
        rb.innerHTML = rules.length ? rules.map((r) => `
          <tr>
            <td><b class="mono-label">${esc(r.tool || '')}</b></td>
            <td class="mono-num">${esc(r.scope || '')}</td>
            <td class="mono-num">${r.max_size ? bytes(r.max_size) : '不限'}</td>
            <td class="mono-num">${r.max_uses ? `${r.used || 0}/${r.max_uses}` : (r.used || 0)}</td>
            <td class="mono-num">${r.expires_at ? new Date(Number(r.expires_at) * 1000).toLocaleString('zh-CN') : '长期'}</td>
            <td><span class="state state--${r.status === 'active' ? 'ok' : (r.status === 'expired' || r.status === 'exhausted') ? 'fail' : 'run'}">${esc(r.status || '')}</span></td>
            <td>
              <button class="ghost-btn btn--sm" type="button" data-rule-toggle="${esc(r.id || '')}" data-enabled="${r.enabled ? '0' : '1'}">${r.enabled ? '停用' : '启用'}</button>
              <button class="ghost-btn btn--sm" type="button" data-rule-del="${esc(r.id || '')}">删除</button>
            </td>
          </tr>`).join('') : `<tr><td colspan="7" class="table-empty">还没有自动审批规则（默认全部写 / 执行都需要人工确认）</td></tr>`;
      }
      const sel = $('ruleTool');
      if (sel) {
        const cur = sel.value;
        sel.innerHTML = (policy.allowed || []).map((t) => `<option value="${esc(t.tool)}">${esc(t.tool)}${t.needs_path_scope ? '（需限定路径）' : ''}</option>`).join('');
        if (cur) sel.value = cur;
        const fb = $('ruleForbidden');
        if (fb) fb.innerHTML = (policy.forbidden || []).map((f) => `<li><b>${esc(f.tool)}</b> — ${esc(f.reason)}</li>`).join('');
      }
      const cnt = $('apprCount');
      if (cnt) cnt.textContent = pending.length ? `${pending.length} 条待审批` : '无待审批';
    }
    function bind() {
      const rf = $('apprRefresh');
      if (rf) rf.addEventListener('click', () => reload().then(() => toast('已刷新审批', 'ok')).catch((e) => showError(e)));
      const box = $('apprPending');
      if (box) box.addEventListener('click', async (e) => {
        const b = e.target.closest('[data-appr-act]');
        if (!b) return;
        const act = b.dataset.apprAct;
        const session = b.dataset.session;
        const yes = await confirmGate({
          title: act === 'approve' ? '批准执行工具' : '拒绝执行工具',
          desc: `${act === 'approve' ? '将真实执行' : '拒绝执行'}会话 ${session} 的挂起工具，并写审计（approval_center）。`,
          okText: act === 'approve' ? '批准并执行' : '确认拒绝',
        });
        if (!yes) return;
        try {
          const r = await api.control('/approvals/decide', { session, decision: act });
          const res = (r && r.result) || {};
          toast(res.status === 'approved' ? (res.ok === false ? '已批准，但工具执行失败（见审计）' : '已批准并执行') : '已拒绝', res.status === 'approved' && res.ok === false ? 'bad' : 'ok');
          await reload();
          Notify.reload();
        } catch (err) { showError(err, '审批'); }
      });
      const batchApprove = $('apprBatchApprove');
      if (batchApprove) batchApprove.addEventListener('click', async () => {
        const boxes = $$('#apprPending input[data-appr-session]:checked');
        if (!boxes.length) { toast('先勾选要批准的计划项', 'bad'); return; }
        const sessions = boxes.map((b) => b.dataset.apprSession).filter(Boolean);
        const yes = await confirmGate({ title: '批量批准计划', desc: `将批量批准 ${sessions.length} 个会话的挂起工具，真实执行写 / 执行操作。`, detail: sessions.join(', '), okText: '全部批准' });
        if (!yes) return;
        try {
          const r = await api.control('/approvals/batch', { sessions, decision: 'approve' });
          toast(`批量批准：成功 ${r.ok_count || 0} / 失败 ${r.fail_count || 0}`, r.fail_count ? 'bad' : 'ok');
          await reload();
          Notify.reload();
        } catch (err) { showError(err, '批量批准'); }
      });
      const batchDeny = $('apprBatchDeny');
      if (batchDeny) batchDeny.addEventListener('click', async () => {
        const boxes = $$('#apprPending input[data-appr-session]:checked');
        if (!boxes.length) { toast('先勾选要拒绝的计划项', 'bad'); return; }
        const sessions = boxes.map((b) => b.dataset.apprSession).filter(Boolean);
        try {
          const r = await api.control('/approvals/batch', { sessions, decision: 'deny' });
          toast(`已拒绝 ${r.ok_count || 0} 条`, 'ok');
          await reload();
          Notify.reload();
        } catch (err) { showError(err, '批量拒绝'); }
      });
      const rb = $('apprRules');
      if (rb) rb.addEventListener('click', async (e) => {
        const tg = e.target.closest('[data-rule-toggle]');
        if (tg) {
          try { await api.control('/approval/rules', { action: 'toggle', id: tg.dataset.ruleToggle, enabled: tg.dataset.enabled === '1' }); toast('规则已更新（停用立即生效）', 'ok'); await reload(); }
          catch (err) { showError(err, '规则'); }
          return;
        }
        const dl = e.target.closest('[data-rule-del]');
        if (dl) {
          try { await api.control('/approval/rules', { action: 'delete', id: dl.dataset.ruleDel }); toast('规则已删除', 'ok'); await reload(); }
          catch (err) { showError(err, '规则'); }
        }
      });
      const form = $('ruleForm');
      if (form) form.addEventListener('submit', async (e) => {
        e.preventDefault();
        const tool = ($('ruleTool') && $('ruleTool').value) || '';
        const policy = (S.approvals && S.approvals.policy) || { forbidden: [] };
        const bad = (policy.forbidden || []).find((f) => f.tool === tool);
        if (bad) { toast(`禁止自动批准：${bad.tool}（${bad.reason}）`, 'bad'); return; } // UI 层拒绝
        const scopeEl = $('ruleScope');
        let scope = (scopeEl && scopeEl.value.trim()) || '';
        const isPathTool = /^(fs\.write|sandbox\.write|sandbox\.rm)$/.test(tool);
        if (isPathTool && (!scope || /^[\s*?\/\\.]+$/.test(scope))) {
          toast('路径写工具必须限定具体范围（如 deliverables/**），禁止任意路径', 'bad');
          return;
        }
        if (!isPathTool && !scope) scope = 'project';
        const body = {
          action: 'save', tool,
          scope,
          max_size: Number(($('ruleMaxSize') && $('ruleMaxSize').value) || 0),
          max_uses: Number(($('ruleMaxUses') && $('ruleMaxUses').value) || 0),
          expires_at: 0, enabled: true,
        };
        const exp = $('ruleExpires');
        if (exp && exp.value) { const t = new Date(exp.value).getTime(); if (!Number.isNaN(t)) body.expires_at = Math.floor(t / 1000); }
        try {
          await api.control('/approval/rules', body);
          toast('自动审批规则已建立', 'ok');
          form.reset();
          await reload();
        } catch (err) { showError(err, '建立规则'); }
      });
    }
    return { activate, reload };
  })();

  /* ------------------------------ 健康自检（PC-38） ------------------------------ */
  const Health = (function () {
    let activated = false;
    function activate() { if (!activated) { activated = true; bind(); } reload(); }
    async function reload() {
      try { S.healthReport = await api.route('/doctor'); } catch (e) { S.healthReport = null; }
      render();
    }
    function render() {
      const v = S.healthReport;
      const sum = $('healthSummary');
      const box = $('healthChecks');
      const btn = $('healthFix');
      if (!v) {
        if (sum) sum.innerHTML = '';
        if (box) box.innerHTML = `<div class="empty"><b>无法读取 doctor 报告</b><p>daemon 未连接或 /doctor 不可用</p></div>`;
        return;
      }
      const s = v.summary || {};
      if (sum) {
        sum.innerHTML = [
          { label: '检查项', value: s.total || 0, sub: '共 ' + (s.total || 0) + ' 项' },
          { label: '通过', value: s.ok || 0, sub: '退出码 ' + (v.exit_code != null ? v.exit_code : '—') },
          { label: '警告', value: s.warn || 0, sub: '不阻塞使用' },
          { label: '失败', value: s.fail || 0, sub: (s.fail || 0) ? '需处理' : '全部通过' },
        ].map((k, i) => `
          <div class="kpi glow" style="--i:${i}">
            <div class="kpi__label"><span class="mono-label">${esc(k.label)}</span></div>
            <div class="kpi__value"><span class="kpi__num">${esc(String(k.value))}</span></div>
            <div class="kpi__foot"><span>${esc(k.sub)}</span></div>
          </div>`).join('');
      }
      if (btn) btn.disabled = !((s.fail || 0) + (s.warn || 0));
      if (box) {
        box.innerHTML = (v.checks || []).map((c) => {
          const st = c.status === 'ok' ? 'ok' : c.status === 'warn' ? 'run' : 'fail';
          const label = c.status === 'ok' ? 'OK' : c.status === 'warn' ? 'WARN' : 'FAIL';
          return `
          <div class="health-item health-item--${esc(c.status || 'ok')}">
            <div class="health-item__head"><span class="state state--${st}">${label}</span><b>${esc(c.title || c.id || '')}</b></div>
            <div class="health-item__detail">${esc(c.detail || '')}</div>
            ${c.reason ? `<div class="health-item__reason">原因：${esc(c.reason)}</div>` : ''}
            ${c.fix && c.fix.label ? `<div class="health-item__fix"><span>修复入口：${esc(c.fix.label)}</span><em>${esc(c.fix.hint || '')}</em><button class="ghost-btn btn--sm" type="button" data-health-fix="${esc(c.fix.action || '')}">${esc(c.fix.label)}</button></div>` : ''}
          </div>`;
        }).join('');
      }
    }
    function bind() {
      const btn = $('healthFix');
      if (btn) btn.addEventListener('click', async () => {
        const yes = await confirmGate({ title: '一键修复', desc: '只建目录 / 拷贝 fixtures / 播种内嵌演示资产；不自动安装 Python 或模型，不联网。', okText: '开始修复' });
        if (!yes) return;
        try {
          const r = await api.control('/doctor/fix', {});
          toast(`一键修复完成：${(r.fix && r.fix.count) || 0} 项操作`, 'ok');
          await reload();
        } catch (e) { showError(e, '一键修复'); }
      });
      const re = $('healthReload');
      if (re) re.addEventListener('click', () => reload().then(() => toast('已重新检测', 'ok')));
      const cp = $('healthCopy');
      if (cp) cp.addEventListener('click', async () => {
        try {
          const v = await api.get('/doctor?redact=1');
          const text = (v && v.diagnostic) || '';
          if (navigator.clipboard && navigator.clipboard.writeText) await navigator.clipboard.writeText(text);
          else { const ta = document.createElement('textarea'); ta.value = text; document.body.appendChild(ta); ta.select(); document.execCommand('copy'); ta.remove(); }
          toast('已复制脱敏诊断', 'ok');
        } catch (e) { showError(e, '复制诊断'); }
      });
      const box = $('healthChecks');
      if (box) box.addEventListener('click', async (e) => {
        const b = e.target.closest('[data-health-fix]');
        if (!b) return;
        const act = b.dataset.healthFix;
        if (act === 'seed_demo' || act === 'check_plugins' || act === 'check_skills') {
          const fixBtn = $('healthFix');
          if (fixBtn) fixBtn.click();
          return;
        }
        const c = ((S.healthReport && S.healthReport.checks) || []).find((x) => x.fix && x.fix.action === act);
        toast((c && c.fix && c.fix.hint) || '按提示处理', 'ok');
        if (act === 'open_settings' || act === 'start_local_model') {
          try { openSettings(); } catch (err) { /* ignore */ }
        }
      });
    }
    return { activate, reload };
  })();

  /* ------------------------------ 插件管理（PC-20） ------------------------------ */
  const Plugins = (function () {
    let activated = false;
    let data = null;
    let health = { plugins: [] };

    async function activate() {
      if (!activated) { activated = true; bind(); }
      await reload();
    }

    function msg(text, kind) {
      const el = $('plugMsg');
      if (!el) return;
      if (!text) { el.hidden = true; el.textContent = ''; return; }
      el.hidden = false;
      el.className = 'plug-msg' + (kind ? ' is-' + kind : '');
      el.textContent = text;
    }

    function bind() {
      const rl = $('plugReload');
      if (rl) rl.addEventListener('click', () => reload().catch((e) => showError(e, '刷新插件')));
      const btn = $('plugInstallBtn');
      const inp = $('plugZip');
      if (btn && inp) {
        btn.addEventListener('click', () => inp.click());
        inp.addEventListener('change', () => {
          const f = inp.files && inp.files[0];
          if (f) installZip(f).catch((e) => showError(e, '安装插件'));
          inp.value = '';
        });
      }
      const grid = $('plugGrid');
      if (grid) {
        grid.addEventListener('click', async (e) => {
          const b = e.target.closest('[data-plug-act]');
          if (!b) return;
          const id = b.dataset.id;
          const act = b.dataset.plugAct;
          try {
            if (act === 'enable' || act === 'disable') {
              const r = await api.post('/plugin/' + act, { id });
              msg(`已${act === 'enable' ? '启用' : '停用'} ${id}：已加载 ${(r.tools || []).length} 个工具（/tools 立即生效）`, 'ok');
            } else if (act === 'uninstall') {
              const ok = await confirmGate({ title: '卸载插件 ' + id, desc: '删除 .yuheng/plugins/' + id + '/ 并热重载：其工具会从 /tools 消失。', okText: '卸载', danger: true });
              if (!ok) return;
              await api.post('/plugin/uninstall', { id });
              msg('已卸载 ' + id, 'ok');
            } else if (act === 'logs') {
              await showLogs(id);
              return;
            }
            await reload();
          } catch (err) { showError(err, '插件操作'); }
        });
      }
    }

    function fileToBase64(file) {
      return new Promise((resolve, reject) => {
        const rd = new FileReader();
        rd.onload = () => { const s = String(rd.result || ''); resolve(s.slice(s.indexOf(',') + 1)); };
        rd.onerror = () => reject(new Error('读取 zip 失败'));
        rd.readAsDataURL(file);
      });
    }

    async function installZip(file) {
      if (!/\.zip$/i.test(file.name || '')) { msg('请选择 .zip 插件包（manifest.json + 入口 exe）', 'bad'); return; }
      if (file.size > 32 * 1024 * 1024) { msg('zip 超过 32MB 上限', 'bad'); return; }
      msg('读取 zip 并安装中…', '');
      const b64 = await fileToBase64(file);
      try {
        const r = await api.post('/plugin/install', { zip: b64 });
        msg(`已安装 ${r.id} v${r.version || ''}：工具 ${(r.tools || []).join(', ') || '（无）'}`, 'ok');
        toast('插件已安装：' + r.id, 'ok');
      } catch (e) {
        if (e.code === 'conflict') {
          const ok = await confirmGate({ title: '插件已存在', desc: e.message + '\n将覆盖升级同名插件目录并热重载。', okText: '覆盖升级' });
          if (!ok) { msg(e.message, 'bad'); return; }
          const r = await api.post('/plugin/update', { zip: b64 });
          msg(`已升级 ${r.id} v${r.version || ''}：工具 ${(r.tools || []).join(', ') || '（无）'}`, 'ok');
          toast('插件已升级：' + r.id, 'ok');
        } else {
          msg('安装失败：' + (e.message || e), 'bad');
          toast(e.message || '安装失败', 'bad');
          return;
        }
      }
      await reload();
    }

    async function reload() {
      try {
        data = await api.route('/plugin/list');
      } catch (e) {
        data = null;
        msg('读取插件清单失败：' + (e.message || e), 'bad');
        render();
        return;
      }
      try { health = await api.route('/plugin/health'); } catch (e) { health = { plugins: [] }; }
      render();
    }

    function healthOf(id) {
      return ((health && health.plugins) || []).find((h) => h.id === id) || null;
    }

    function render() {
      const grid = $('plugGrid');
      const leg = $('plugLegacy');
      const cnt = $('plugCount');
      const dir = $('plugDir');
      const lc = $('plugLegacyCount');
      const list = (data && data.plugins) || [];
      const legacy = (data && data.legacy) || [];
      if (dir && data && data.root) dir.textContent = data.root;
      if (cnt) cnt.textContent = `${list.length} 个托管 · ${legacy.length} 个传统`;
      if (lc) lc.textContent = legacy.length ? legacy.length + ' 个' : '—';
      if (grid) {
        if (!list.length) {
          grid.innerHTML = `<div class="plug-msg" style="grid-column:1/-1;margin:0">还没有安装托管插件。点右上角「安装 zip」上传（manifest.json + 入口 exe）。</div>`;
        } else {
          grid.innerHTML = list.map((p) => {
            const h = healthOf(p.id) || {};
            const perms = p.permissions || {};
            const fs = perms.fs || {};
            const en = p.enabled === true;
            const st = h.status || (en ? (p.loaded ? 'ok' : 'broken') : 'disabled');
            const stText = st === 'ok' ? '运行中' : st === 'broken' ? '异常' : st === 'disabled' ? '已停用' : st;
            return `<div class="plug-card${en ? '' : ' is-off'}">
              <div class="plug-card__head"><b>${esc(p.id)}</b><span class="pill${st === 'ok' ? ' pill--live' : ''}" style="margin-left:auto">${esc(stText)}</span></div>
              <div class="plug-card__desc">${esc(p.description || '(无描述)')} · v${esc(p.version || '?')}</div>
              <div class="plug-card__meta">
                <span class="plug-perm${perms.net ? ' is-danger' : ' is-on'}">net ${perms.net ? '允许' : '禁'}</span>
                <span class="plug-perm${perms.exec ? ' is-danger' : ' is-on'}">exec ${perms.exec ? '允许' : '禁'}</span>
                <span class="plug-perm">fs ${(fs.allow || []).length} allow / ${(fs.deny || []).length} deny</span>
                <span class="plug-perm">超时 ${p.timeout_s || 20}s</span>
              </div>
              <div class="plug-card__meta">
                <span>工具 ${(p.tools || []).length} 个：${esc((p.tools || []).join(', ') || '—')}</span>
                <span>调用 ${h.calls != null ? h.calls : 0} · 越权 ${h.deny_calls || 0} · 超时 ${h.timeout_calls || 0}</span>
              </div>
              <div class="plug-card__act">
                <button class="ghost-btn ghost-btn--sm" type="button" data-plug-act="${en ? 'disable' : 'enable'}" data-id="${esc(p.id)}">${en ? '停用' : '启用'}</button>
                <button class="ghost-btn ghost-btn--sm" type="button" data-plug-act="logs" data-id="${esc(p.id)}">日志</button>
                <button class="ghost-btn ghost-btn--sm" type="button" data-plug-act="uninstall" data-id="${esc(p.id)}">卸载</button>
              </div>
            </div>`;
          }).join('');
        }
      }
      if (leg) {
        leg.innerHTML = legacy.length ? legacy.map((p) => `<div class="plug-card">
          <div class="plug-card__head"><b>${esc(p.name)}</b><span class="pill" style="margin-left:auto">传统</span></div>
          <div class="plug-card__desc">${esc(p.description || '')}</div>
          <div class="plug-card__meta"><span>v${esc(p.version || '?')}</span><span>工具 ${p.tools || 0} 个</span></div>
          <div class="plug-card__meta" style="word-break:break-all">${esc(p.exe || '')}</div>
        </div>`).join('') : `<div class="plug-msg" style="grid-column:1/-1;margin:0">暂无传统插件（同目录 yuheng-*.exe / plugins/ / YUHENG_PLUGINS）。</div>`;
      }
    }

    async function showLogs(id) {
      const panel = $('plugLogPanel');
      const box = $('plugLogBox');
      const title = $('plugLogTitle');
      const meta = $('plugLogMeta');
      if (!panel || !box) return;
      try {
        const r = await api.tool('plugin.logs', { id, limit: 80 });
        panel.hidden = false;
        if (title) title.textContent = '插件日志 · ' + id;
        if (meta) meta.textContent = `${r.count || 0} 条 · ${r.path || ''}`;
        const kindLabel = { call: '调用', deny: '越权拒绝', timeout: '超时' };
        box.textContent = (r.entries || []).map((e) => {
          const ts = e.ts ? new Date(Number(e.ts) * 1000).toLocaleTimeString('zh-CN') : '';
          const k = kindLabel[e.kind] || e.kind || '';
          if (e.kind === 'deny') return `${ts} [${k}] ${e.tool} · ${e.arg}=${e.value} · ${e.reason || ''}`;
          if (e.kind === 'timeout') return `${ts} [${k}] ${e.tool} · 超时`;
          return `${ts} [${k}] ${e.tool} · ${e.ok ? 'ok' : 'fail'} · ${e.ms != null ? Math.round(e.ms) + 'ms' : ''}${e.error ? ' · ' + e.error : ''}`;
        }).join('\n') || '（暂无日志）';
        panel.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      } catch (e) { showError(e, '读取插件日志'); }
    }

    return { activate, reload };
  })();

  /* ------------------------------ 语音输入与讨论（PC-33） ------------------------------ */
  const Voice = (function () {
    let bound = false;
    let panelOpen = false;
    let rec = null;
    let recChunks = [];
    let recStarted = 0;
    let recTimer = 0;
    let cur = null;
    let busy = false;
    let transcribeEngine = 'local';
    let cloudConsent = false;

    function bind() {
      if (bound) return;
      bound = true;
      const btn = $('btnVoice');
      if (btn) btn.addEventListener('click', () => togglePanel());
      const fin = $('voiceFile');
      if (fin) {
        fin.addEventListener('change', () => {
          const f = fin.files && fin.files[0];
          if (f) uploadFile(f).catch((e) => showError(e, '上传语音'));
          fin.value = '';
        });
      }
      const panel = $('voicePanel');
      if (panel) {
        panel.addEventListener('click', (e) => {
          const b = e.target.closest('[data-v]');
          if (!b) return;
          const act = b.dataset.v;
          if (act === 'close') togglePanel(false);
          else if (act === 'rec') toggleRec().catch((err) => showError(err, '录音'));
          else if (act === 'pick') { const f = $('voiceFile'); if (f) f.click(); }
          else if (act === 'transcribe') doTranscribe().catch((err) => showError(err, '转写'));
          else if (act === 'summarize') doSummarize().catch((err) => showError(err, '生成纪要'));
          else if (act === 'delete') doDelete().catch((err) => showError(err, '删除语音'));
          else if (act === 'new') { cur = null; render(); }
        });
        panel.addEventListener('change', (e) => {
          const el = e.target;
          if (el.dataset && el.dataset.v === 'engine') { transcribeEngine = el.value || 'local'; render(); }
          if (el.dataset && el.dataset.v === 'consent') { cloudConsent = !!el.checked; }
        });
      }
    }

    function togglePanel(force) {
      panelOpen = force != null ? !!force : !panelOpen;
      const p = $('voicePanel');
      if (!p) return;
      p.hidden = !panelOpen;
      if (panelOpen) render();
    }

    function fmtSec(sec) {
      const s = Math.max(0, Number(sec) || 0);
      const m = Math.floor(s / 60);
      const r = s - m * 60;
      return String(m).padStart(2, '0') + ':' + r.toFixed(1).padStart(4, '0');
    }

    function renderSteps(guide) {
      if (!guide || !Array.isArray(guide.steps)) return '';
      return `<div style="margin-top:6px">${guide.steps.map((x) => `<div>· ${esc(x)}</div>`).join('')}${guide.source ? `<div style="margin-top:4px;opacity:.8">来源：${esc(guide.source)}</div>` : ''}</div>`;
    }

    function render() {
      const p = $('voicePanel');
      if (!p) return;
      const recOn = !!rec && rec.state === 'recording';
      let html = `<div class="voice-panel__head">${ICON('i-zap', 'ico ico--sm')}<b>语音讨论</b>
          <span class="pill">${cur ? '已载入 ' + esc(cur.id) : '录音 / 上传 → 转写 → 观点卡'}</span>
          <button class="icon-btn icon-btn--xs" type="button" data-v="close" style="margin-left:auto" aria-label="关闭"><svg class="ico"><use href="#i-x"></use></svg></button></div>
        <div class="voice-panel__row">
          <button class="btn ${recOn ? 'btn--danger' : 'btn--primary'}" type="button" data-v="rec" style="width:auto;padding:7px 12px;font-size:12px">${recOn ? '■ 停止录音' : '● 录音'}</button>
          <button class="ghost-btn ghost-btn--sm" type="button" data-v="pick">上传音频文件</button>
          <select class="msel" data-v="engine" title="转写引擎">
            <option value="local"${transcribeEngine === 'local' ? ' selected' : ''}>本地 whisper.cpp（默认）</option>
            <option value="cloud"${transcribeEngine === 'cloud' ? ' selected' : ''}>云端 STT（需同意）</option>
          </select>
          ${transcribeEngine === 'cloud' ? `<label class="voice-consent"><input type="checkbox" data-v="consent" ${cloudConsent ? 'checked' : ''}> 同意将音频发送到已配置的云端 STT</label>` : ''}
          ${cur ? `<button class="ghost-btn ghost-btn--sm" type="button" data-v="new">换一条</button>` : ''}
        </div>
        ${recOn ? `<div class="mono-label" style="color:var(--amber)">录音中… <span id="voiceRecSec">0</span>s（到达 5 分钟会自动停止并校验上限）</div>` : ''}
        <div class="voice-privacy">录音 / 上传 ≤5 分钟、≤20MB；音频只落本地 <code>.yuheng/voice/</code>，可随时删除。转写默认走本地 whisper.cpp sidecar，不联网；云端转写必须显式勾选同意并留下同意记录。</div>`;
      if (cur) {
        html += `<div class="voice-panel__row">
            <span class="mono-label">${esc(cur.filename || 'audio')} · ${num(cur.duration_s, 1)}s · ${bytes(cur.bytes)}</span>
            ${cur.audio_deleted
              ? '<span class="pill">音频已删除</span>'
              : `<button class="ghost-btn ghost-btn--sm" type="button" data-v="transcribe">${busy ? '处理中…' : (cur.transcript ? '重新转写' : '开始转写')}</button>`}
            ${cur.transcript ? `<button class="ghost-btn ghost-btn--sm" type="button" data-v="summarize">${busy ? '处理中…' : (cur.summary ? '重新生成纪要' : '生成纪要 + 观点卡')}</button>` : ''}
            <button class="ghost-btn ghost-btn--sm" type="button" data-v="delete">${cur.audio_deleted ? '清理记录' : '删除音频'}</button>
          </div>`;
        if (cur.guideBox) html += `<div class="chat-error" style="margin:0">${esc(cur.guideBox.message || '')}${renderSteps(cur.guideBox.guide)}</div>`;
        if (cur.noteBox) html += `<div class="plug-msg ${cur.noteBox.bad ? 'is-bad' : 'is-ok'}" style="margin:0">${esc(cur.noteBox.text)}</div>`;
        if (cur.transcript && (cur.transcript.segments || []).length) {
          html += `<div class="voice-tr">${cur.transcript.segments.map((s) => `<div class="voice-seg"><time>${fmtSec(s.start)} – ${fmtSec(s.end)}</time><span>${esc(s.text || '')}</span></div>`).join('')}</div>`;
        } else if (cur.transcript && cur.transcript.text) {
          html += `<div class="voice-tr"><div class="voice-seg"><span>${esc(cur.transcript.text)}</span></div></div>`;
        }
        html += `<div id="voiceCard"></div>`;
      }
      p.innerHTML = html;
      if (cur && cur.summary) {
        const host = $('voiceCard');
        if (host) {
          const tip = document.createElement('div');
          tip.className = 'mono-label';
          tip.style.margin = '4px 0 2px';
          tip.textContent = 'opinion.card@1 · 详细文档 ' + (cur.summary.doc_path || '');
          host.appendChild(tip);
          Chat.renderOpinion(host, cur.summary, async (payload) => {
            const opt = (payload.selected && payload.selected[0]) || '';
            const r = await api.post('/voice/choose', { id: cur.id, option: opt, free_text: payload.free_text || '' });
            cur.noteBox = { bad: false, text: `已落盘：决定 ${r.decision_path}` + (r.task_path ? `；任务 ${r.task_path}` : '（「不做」不建任务）') };
            toast('已记录决定' + (r.task_path ? '并创建任务' : ''), 'ok');
            setTimeout(render, 60);
          });
        }
      }
    }

    function fileToBase64(file) {
      return new Promise((resolve, reject) => {
        const rd = new FileReader();
        rd.onload = () => { const s = String(rd.result || ''); resolve(s.slice(s.indexOf(',') + 1)); };
        rd.onerror = () => reject(new Error('读取音频失败'));
        rd.readAsDataURL(file);
      });
    }

    function guessDuration(file) {
      return new Promise((resolve) => {
        let done = false;
        const finish = (v) => { if (!done) { done = true; resolve(Number.isFinite(v) && v > 0 ? v : 0); } };
        try {
          const a = new Audio();
          const url = URL.createObjectURL(file);
          a.onloadedmetadata = () => { try { URL.revokeObjectURL(url); } catch (e) {} finish(a.duration); };
          a.onerror = () => { try { URL.revokeObjectURL(url); } catch (e) {} finish(0); };
          a.src = url;
          setTimeout(() => finish(0), 3000);
        } catch (e) { finish(0); }
      });
    }

    async function uploadFile(file, durOverride) {
      if (file.size > 20 * 1024 * 1024) { toast('音频超过 20MB 上限', 'bad'); return; }
      busy = true;
      render();
      try {
        const b64 = await fileToBase64(file);
        const dur = durOverride != null && durOverride > 0 ? durOverride : await guessDuration(file);
        const meta = await api.post('/voice/upload', { filename: file.name || 'recording.webm', data: b64, duration_s: dur, mime: file.type || '' });
        cur = Object.assign({}, meta, {
          transcript: null,
          summary: null,
          noteBox: { bad: false, text: '已保存到本地 .yuheng/voice/（可随时删除）' },
        });
        toast('音频已保存（本地）', 'ok');
      } catch (e) {
        toast(e.message || '上传失败', 'bad');
        showError(e, '上传语音');
      }
      busy = false;
      if (!panelOpen) togglePanel(true);
      render();
    }

    function resizeRecordingTimer(on) {
      clearInterval(recTimer);
      recTimer = 0;
      if (!on) return;
      recTimer = setInterval(() => {
        const sec = Math.floor((Date.now() - recStarted) / 1000);
        const el = $('voiceRecSec');
        if (el) el.textContent = String(sec);
        if (sec >= 300 && rec && rec.state === 'recording') { try { rec.stop(); } catch (e) { /* ignore */ } }
      }, 500);
    }

    async function toggleRec() {
      if (rec) {
        try { rec.stop(); } catch (e) { /* ignore */ }
        return;
      }
      if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia || typeof MediaRecorder === 'undefined') {
        toast('当前浏览器不支持录音：请用「上传音频文件」', 'bad');
        return;
      }
      try {
        const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        const chunks = [];
        const mr = new MediaRecorder(stream);
        rec = mr;
        recChunks = chunks;
        recStarted = Date.now();
        mr.ondataavailable = (ev) => { if (ev.data && ev.data.size) chunks.push(ev.data); };
        mr.onstop = async () => {
          try { stream.getTracks().forEach((t) => t.stop()); } catch (e) { /* ignore */ }
          rec = null;
          resizeRecordingTimer(false);
          const dur = (Date.now() - recStarted) / 1000;
          const mime = mr.mimeType || 'audio/webm';
          const ext = mime.includes('ogg') ? 'ogg' : (mime.includes('mp4') ? 'mp4' : 'webm');
          const blob = new Blob(chunks, { type: mime });
          if (!blob.size) { toast('没有录到声音', 'bad'); render(); return; }
          const f = new File([blob], 'recording.' + ext, { type: mime });
          await uploadFile(f, dur);
        };
        mr.start();
        resizeRecordingTimer(true);
        render();
      } catch (e) {
        toast('无法开始录音：' + (e.message || e), 'bad');
      }
    }

    async function doTranscribe() {
      if (!cur || busy) return;
      if (transcribeEngine === 'cloud' && !cloudConsent) { toast('云端转写需要先勾选同意', 'bad'); return; }
      busy = true;
      cur.noteBox = null;
      cur.guideBox = null;
      render();
      try {
        const body = { id: cur.id, engine: transcribeEngine };
        if (transcribeEngine === 'cloud' && cloudConsent) body.consent = true;
        const r = await api.post('/voice/transcribe', body);
        if (r && r.ok === false) {
          cur.guideBox = { message: r.message || '语音识别不可用', guide: r.guide || null };
          toast(r.code === 'stt_unavailable' ? '未找到本地语音识别引擎：已给出安装引导' : (r.message || '转写失败'), 'bad');
        } else {
          cur.transcript = { engine: r.engine, model: r.model, text: r.text || '', segments: r.segments || [] };
          cur.noteBox = {
            bad: false,
            text: `转写完成（${r.engine === 'cloud' ? '云端' : '本地 ' + (r.model || 'whisper')}）` + (r.consent_note ? ' · ' + r.consent_note : ''),
          };
          toast('转写完成', 'ok');
        }
      } catch (e) {
        cur.guideBox = { message: e.message || '转写失败' };
        toast(e.message || '转写失败', 'bad');
      }
      busy = false;
      render();
    }

    async function doSummarize() {
      if (!cur || busy) return;
      busy = true;
      cur.noteBox = null;
      render();
      try {
        const r = await api.post('/voice/summarize', { id: cur.id });
        if (r && r.ok === false) {
          const noModel = r.code === 'no_model';
          cur.noteBox = { bad: !noModel, text: r.message || (noModel ? '未配置模型：只给转写，不假装总结' : '生成纪要失败') };
          toast(noModel ? '未配置模型：只保留转写（不假装总结）' : '生成纪要失败', noModel ? 'ok' : 'bad');
        } else {
          cur.summary = r.card;
          cur.noteBox = { bad: false, text: '纪要已生成，详细文档：' + r.doc_path };
          toast('纪要 + 观点卡已生成', 'ok');
        }
      } catch (e) {
        toast(e.message || '生成纪要失败', 'bad');
      }
      busy = false;
      render();
    }

    async function doDelete() {
      if (!cur || busy) return;
      const purge = !!cur.audio_deleted;
      const ok = await confirmGate({
        title: purge ? '清理语音记录' : '删除音频文件',
        desc: purge ? '删除元信息 / 观点卡 / 纪要文档（不可恢复）。' : `删除 .yuheng/voice/ 下的音频文件（${cur.filename}），保留转写与纪要文本。`,
        okText: purge ? '清理' : '删除音频',
        danger: true,
      });
      if (!ok) return;
      try {
        const r = await api.post('/voice/delete', { id: cur.id, purge });
        if (purge) {
          cur = null;
          toast('已清理记录', 'ok');
        } else {
          cur.audio_deleted = true;
          cur.bytes = 0;
          cur.noteBox = { bad: false, text: '音频已删除（记录保留转写/纪要，可再点「清理记录」）' };
          toast('音频已删除', 'ok');
        }
      } catch (e) { showError(e, '删除语音'); }
      render();
    }

    return { bind, togglePanel };
  })();

  /* ------------------------------ 手机端 /m 配对（PC-39） ------------------------------ */
  const Mobile = (function () {
    let bound = false;
    let code = '';
    let expires = 0;

    function bind() {
      if (bound) return;
      bound = true;
      const btn = $('btnMobile');
      if (btn) btn.addEventListener('click', () => open().catch((e) => showError(e, '手机端')));
      $$('[data-close-mobile]').forEach((b) => b.addEventListener('click', close));
      const st = $('mobStart');
      if (st) st.addEventListener('click', () => start().catch((e) => showMobErr(e.message || '生成配对码失败')));
      const op = $('mobOpen');
      if (op) op.addEventListener('click', () => window.open('/m', '_blank'));
      const cp = $('mobCopy');
      if (cp) cp.addEventListener('click', () => copyUrl().catch(() => {}));
      const list = $('mobDevList');
      if (list) {
        list.addEventListener('click', async (e) => {
          const b = e.target.closest('[data-revoke]');
          if (!b) return;
          const id = b.dataset.revoke;
          const ok = await confirmGate({
            title: '撤销设备',
            desc: id === 'all' ? '撤销全部已配对手机：它们调 /m/api/* 会立即被拒。' : '撤销后该手机会被立即拒绝，需要重新扫码配对。',
            okText: '确认撤销',
            danger: true,
          });
          if (!ok) return;
          try {
            await api.post('/device/revoke', { id });
            toast('已撤销', 'ok');
            await refreshDevices();
            if (code) await start();
          } catch (err) { showError(err, '撤销设备'); }
        });
      }
    }

    async function open() {
      const m = $('mMobile');
      if (!m) return;
      m.hidden = false;
      showMobErr('');
      await refreshDevices();
      if (!code) await start();
    }
    function close() { const m = $('mMobile'); if (m) m.hidden = true; }
    function showMobErr(msg) {
      const e = $('mobErr');
      if (!e) return;
      if (msg) { e.hidden = false; e.textContent = msg; } else { e.hidden = true; e.textContent = ''; }
    }

    async function start() {
      showMobErr('');
      try {
        const r = await api.post('/device/pair/start', {});
        code = r.code || '';
        expires = Number(r.expires_at) || (Date.now() / 1000 + 300);
        const ce = $('mobCode');
        if (ce) ce.textContent = code ? code.split('').join(' ') : '—';
        const ue = $('mobUrl');
        if (ue) ue.innerHTML = `${esc(r.url || '')}<br><span style="color:var(--text-3)">仅局域网直连 · 无云中继 · 配对码 5 分钟有效（剩 <span id="mobLeft">—</span>）</span>`;
        drawQr($('mobQr'), r.qr);
        startCountdown();
      } catch (e) {
        showMobErr('生成配对码失败：' + (e.message || e));
      }
    }

    function startCountdown() {
      clearInterval(startCountdown._t);
      const tick = () => {
        const el = $('mobLeft');
        if (!el) return;
        const left = Math.max(0, Math.ceil(expires - Date.now() / 1000));
        el.textContent = left > 0 ? left + 's' : '已过期，点刷新';
        if (left <= 0) clearInterval(startCountdown._t);
      };
      tick();
      startCountdown._t = setInterval(tick, 500);
    }

    function drawQr(cv, qr) {
      if (!cv) return;
      const ctx = cv.getContext('2d');
      if (!ctx) return;
      const size = cv.width;
      ctx.fillStyle = '#fff';
      ctx.fillRect(0, 0, size, size);
      if (!qr || !Array.isArray(qr.modules) || !qr.modules.length) {
        ctx.fillStyle = '#555';
        ctx.font = '16px sans-serif';
        ctx.textAlign = 'center';
        ctx.fillText('二维码不可用，请手动输入', size / 2, size / 2 - 10);
        ctx.fillText('下方地址 + 6 位配对码', size / 2, size / 2 + 18);
        return;
      }
      const n = qr.modules.length;
      const quiet = 4;
      const cell = Math.max(2, Math.floor(size / (n + quiet * 2)));
      const off = Math.floor((size - cell * n) / 2);
      ctx.fillStyle = '#0b0c0f';
      for (let r = 0; r < n; r++) {
        const row = String(qr.modules[r] || '');
        for (let c = 0; c < n; c++) {
          if (row[c] === '1') ctx.fillRect(off + c * cell, off + r * cell, cell, cell);
        }
      }
    }

    async function refreshDevices() {
      const box = $('mobDevList');
      const cnt = $('mobDevCount');
      try {
        const r = await api.route('/device/list');
        const list = r.devices || [];
        if (cnt) cnt.textContent = `${r.active || 0} 台在线 / 共 ${list.length} 台`;
        if (!box) return;
        box.innerHTML = list.length ? list.map((d) => `<div class="mob-dev${d.revoked ? ' is-rev' : ''}">
            <b>${esc(d.name || d.id)}</b>
            <span>配对 ${ago(d.created_at)} · 最近 ${d.last_seen_at ? ago(d.last_seen_at) : '—'}</span>
            ${d.revoked ? '<span class="pill">已撤销</span>' : `<button class="ghost-btn ghost-btn--sm" type="button" data-revoke="${esc(d.id)}">撤销</button>`}
          </div>`).join('') : '<div class="rail__empty">还没有配对设备</div>';
      } catch (e) {
        if (box) box.innerHTML = `<div class="rail__empty">${esc(e.message || '读取设备失败')}</div>`;
      }
    }

    async function copyUrl() {
      const t = $('mobUrl');
      const txt = t ? (t.textContent || '').split('\n')[0].trim().split('仅局域网')[0].trim() : '';
      if (!txt) { toast('先生成配对码', 'bad'); return; }
      try { await navigator.clipboard.writeText(txt); toast('已复制地址', 'ok'); } catch (e) { toast('复制失败，请手动复制', 'bad'); }
    }

    return { bind, open };
  })();

  /* ------------------------------ 启动 ------------------------------ */
  async function refreshAll() {
    const ok = await loadHealth();
    if (!ok) { toast('daemon 未连接：http://127.0.0.1:7420', 'bad'); return; }
    await Promise.all([
      loadProject(),
      loadSessions(),
      loadConfig(),
      loadUsage(),
      loadRag(),
    ]);
    try { S.gates = await api.tool('gates.open', {}); } catch (e) { S.gates = null; }
    updateChatSide();
    loadContextInfo().catch(() => {});
    if (S.view === 'bench') Bench.reload().catch(() => {});
    if (S.view === 'assets') Assets.reload().catch(() => {});
    if (S.view === 'skill') Skill.reload().catch(() => {});
    if (S.view === 'flow') Flow.reload().catch(() => {});
    if (S.view === 'runs') Runs.reload().catch(() => {});
    if (S.view === 'approvals') Approvals.reload().catch(() => {});
    if (S.view === 'health') Health.reload().catch(() => {});
    Notify.reload();
    Assistant.reload().catch(() => {});
  }

  /* ------------------------------ M6：侧栏折叠 / 右手抽屉 ------------------------------ */
  const RAIL_KEY = 'yuheng.railCollapsed';
  function setRail(collapsed) {
    const app = document.querySelector('.app');
    if (!app) return;
    app.classList.toggle('is-railed', collapsed);
    localStorage.setItem(RAIL_KEY, collapsed ? '1' : '0');
    const btn = $('railToggle');
    if (btn) btn.title = collapsed ? '展开侧栏（Ctrl+B）' : '折叠侧栏（Ctrl+B）';
  }
  function setInspector(on) {
    const app = document.querySelector('.app');
    if (!app) return;
    app.classList.toggle('show-inspector', !!on);
    const btn = $('btnInspector');
    if (btn) btn.title = on ? '收起检查面板（Ctrl+J）' : '检查面板（Ctrl+J）';
  }
  function inspectorOn() {
    const app = document.querySelector('.app');
    return !!(app && app.classList.contains('show-inspector'));
  }
  function bindRail() {
    const btn = $('railToggle');
    if (btn) btn.addEventListener('click', () => {
      const app = document.querySelector('.app');
      setRail(!(app && app.classList.contains('is-railed')));
    });
    const ins = $('btnInspector');
    if (ins) ins.addEventListener('click', () => setInspector(!inspectorOn()));
    // 记忆：没存过时按屏宽决定（≤980 默认折叠）
    const saved = localStorage.getItem(RAIL_KEY);
    setRail(saved === null ? window.innerWidth <= 980 : saved === '1');
    setInspector(false);
    document.addEventListener('keydown', (e) => {
      if (!(e.ctrlKey || e.metaKey)) return;
      const k = String(e.key || '').toLowerCase();
      if (k === 'b') {
        e.preventDefault();
        const app = document.querySelector('.app');
        setRail(!(app && app.classList.contains('is-railed')));
      }
      if (k === 'j') {
        e.preventDefault();
        setInspector(!inspectorOn());
      }
    });
  }

  function bindChrome() {
    // M6：主项与子 Tab 共用 data-nav；点击主项进入该组默认视图
    $$('[data-nav]').forEach((b) => {
      b.addEventListener('click', () => switchView(b.dataset.nav));
    });
    bindRail();
    $$('.inspector').forEach((ins) => {
      const tabs = $$('.tab[data-tab]', ins);
      const panes = $$('.tabpane[data-pane]', ins);
      tabs.forEach((tab) => {
        tab.addEventListener('click', () => {
          tabs.forEach((t) => t.classList.toggle('is-active', t === tab));
          panes.forEach((p) => p.classList.toggle('is-active', p.dataset.pane === tab.dataset.tab));
          if (tab.dataset.tab === 'lab') Lab.activate();
        });
      });
    });
    $$('[data-jump]').forEach((b) => b.addEventListener('click', () => switchView(b.dataset.jump)));
    $$('[data-tabjump]').forEach((b) => b.addEventListener('click', () => {
      const t = document.querySelector(`.tab[data-tab="${b.dataset.tabjump}"]`);
      if (t) t.click();
    }));
    $('recentList').addEventListener('click', async (e) => {
      const pin = e.target.closest('[data-sess-pin]');
      if (pin) { await manageSession(pin.dataset.on === '1' ? 'pin' : 'unpin', pin.dataset.sessPin); return; }
      const arch = e.target.closest('[data-sess-arch]');
      if (arch) { await manageSession('archive', arch.dataset.sessArch); return; }
      const del = e.target.closest('[data-sess-del]');
      if (del) { await manageSession('delete', del.dataset.sessDel); return; }
      const b = e.target.closest('[data-session]');
      if (b) Chat.selectSession(b.dataset.session);
    });
    const sessCollapse = $('sessCollapseBtn');
    if (sessCollapse) sessCollapse.addEventListener('click', () => {
      localStorage.setItem(SESS_EXPANDED_KEY, localStorage.getItem(SESS_EXPANDED_KEY) === '1' ? '0' : '1');
      renderRecentSessions();
    });
    const archSessToggle = $('archivedSessToggle');
    if (archSessToggle) archSessToggle.addEventListener('click', () => {
      localStorage.setItem(ARCHIVED_SESS_OPEN_KEY, localStorage.getItem(ARCHIVED_SESS_OPEN_KEY) === '1' ? '0' : '1');
      renderRecentSessions();
    });
    const archSessList = $('archivedSessList');
    if (archSessList) archSessList.addEventListener('click', async (e) => {
      const r = e.target.closest('[data-sess-restore]');
      if (r) { await manageSession('unarchive', r.dataset.sessRestore); return; }
      const d = e.target.closest('[data-sess-del]');
      if (d) { await manageSession('delete', d.dataset.sessDel); }
    });
    const onProjectClick = async (e) => {
      const pin = e.target.closest('[data-proj-pin]');
      if (pin) { await manageProject(pin.dataset.on === '1' ? 'pin' : 'unpin', pin.dataset.projPin); return; }
      const arch = e.target.closest('[data-proj-arch]');
      if (arch) { await manageProject('archive', arch.dataset.projArch); return; }
      const restore = e.target.closest('[data-proj-restore]');
      if (restore) { await manageProject('unarchive', restore.dataset.projRestore); return; }
      const del = e.target.closest('[data-proj-del]');
      if (del) { await manageProject('delete', del.dataset.projDel); return; }
      const ws = e.target.closest('[data-ws]');
      if (ws) {
        if (ws.classList.contains('is-on')) { closeWorkspaceModal(); return; }
        await switchWorkspace(ws.dataset.ws);
        return;
      }
      const b = e.target.closest('[data-project]');
      if (b) await switchWorkspace(b.dataset.project);
    };
    $('projList').addEventListener('click', onProjectClick);
    const archProjList = $('archivedProjList');
    if (archProjList) archProjList.addEventListener('click', onProjectClick);
    $('wsList').addEventListener('click', onProjectClick);
    const archProjToggle = $('archivedProjToggle');
    if (archProjToggle) archProjToggle.addEventListener('click', () => {
      localStorage.setItem(ARCHIVED_PROJ_OPEN_KEY, localStorage.getItem(ARCHIVED_PROJ_OPEN_KEY) === '1' ? '0' : '1');
      renderRailProjects();
    });
    $('wsChip').addEventListener('click', openWorkspaceModal);
    const recoverySwitch = $('recoverySwitch');
    if (recoverySwitch) recoverySwitch.addEventListener('click', openWorkspaceModal);
    const recoveryRechoose = $('recoveryRechoose');
    if (recoveryRechoose) recoveryRechoose.addEventListener('click', openProjectModal);
    const recoverySettings = $('recoverySettings');
    if (recoverySettings) recoverySettings.addEventListener('click', openSettings);
    $('wsNew').addEventListener('click', () => { closeWorkspaceModal(); openProjectModal(); });
    $$('[data-close-ws]').forEach((b) => b.addEventListener('click', closeWorkspaceModal));
    $('btnSettings').addEventListener('click', openSettings);
    const openModelCenter = () => { if (modelCenter) modelCenter.open(); else openSettings(); };
    $('modelChip').addEventListener('click', openModelCenter);
    const pickerBtn = $('modelPickerBtn');
    if (pickerBtn) pickerBtn.addEventListener('click', openModelCenter);
    const roConfig = $('readonlyConfig');
    if (roConfig) roConfig.addEventListener('click', openModelCenter);
    const roJudge = $('readonlyJudge');
    if (roJudge) roJudge.addEventListener('click', () => { if (onboarding) onboarding.startJudge(); });
    const btnOnb = $('btnReopenOnboarding');
    if (btnOnb) btnOnb.addEventListener('click', () => { closeSettings(); if (onboarding) onboarding.start(0); });
    const btnJudge = $('btnJudgePath');
    if (btnJudge) btnJudge.addEventListener('click', () => { closeSettings(); if (onboarding) onboarding.startJudge(); });
    // 顶栏铃铛（通知中心）由 Notify.bind 绑定；原审计入口保留为通知面板里的审计/审批跳转
    $$('[data-close-modal]').forEach((b) => b.addEventListener('click', closeSettings));
    $('msSave').addEventListener('click', saveSettings);
    $('envRun').addEventListener('click', runEnvCheck);
    $('msScan').addEventListener('click', scanLocalModels);
    $('msStartLocal').addEventListener('click', startLocalModel);
    $('msRouteAdd').addEventListener('click', addRoute);
    $('msMcpRefresh').addEventListener('click', refreshMcp);
    $('btnNewProject').addEventListener('click', openProjectModal);
    $('npCreate').addEventListener('click', createProject);
    $$('[data-close-project]').forEach((b) => b.addEventListener('click', closeProjectModal));
    $('runsBom').addEventListener('click', exportBom);
    $('sbRefresh').addEventListener('click', loadSandbox);
    $('sbRun').addEventListener('click', runSandbox);
    $('msTest').addEventListener('click', async () => {
      api.setHost($('msHost').value.trim());
      const ok = await loadHealth();
      toast(ok ? 'daemon 连通' : '连不上 daemon', ok ? 'ok' : 'bad');
    });
    $('cfYes').addEventListener('click', () => closeConfirm(true));
    $('cfNo').addEventListener('click', () => closeConfirm(false));
    $$('#mConfirm [data-cancel-confirm]').forEach((b) => b.addEventListener('click', () => closeConfirm(false)));
    $$('[data-close-doc]').forEach((b) => b.addEventListener('click', closeDoc));
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') {
        if ($('mDoc') && !$('mDoc').hidden) closeDoc();
        else if (!$('mConfirm').hidden) closeConfirm(false);
        else if (!$('mProject').hidden) closeProjectModal();
        else if (!$('mWorkspace').hidden) closeWorkspaceModal();
        else if (!$('mSettings').hidden) closeSettings();
      }
      if (e.key.toLowerCase() === 'n' && !e.metaKey && !e.ctrlKey && !/input|textarea/i.test(document.activeElement.tagName)) {
        Chat.newChat();
      }
    });
  }

  function boot() {
    S.ui.demoReadonly = new URLSearchParams(location.search).get('demo') === 'readonly';
    modelCenter = mountModelCenter({
      api, toast, confirmGate,
      onModelChanged: async () => { await loadConfig(); },
    });
    onboarding = initOnboarding({
      switchView,
      onOpenModelCenter: () => { if (modelCenter) modelCenter.open(); },
      toast,
    });
    FX.bind();
    bindChrome();
    Chat.bind();
    Voice.bind();
    Mobile.bind();
    bindChatSide();
    bindContextControls();
    Bench.bind();
    Palette.bind();
    Notify.start();
    Assistant.start();

    // M6：启动固定落在对话页（侧栏记忆只影响折叠，不影响视图），避免刷新后停在诊断等深处
    switchView('chat', { load: false });

    refreshAll().then(async () => {
      S.booted = true;
      if (S.view === 'assistant') Assistant.activate();
      if (S.view === 'chat') Chat.activate();
      if (S.view === 'bench') Bench.activate();
      if (S.view === 'assets') Assets.activate();
      if (S.view === 'skill') Skill.activate();
      if (S.view === 'plugins') Plugins.activate();
      if (S.view === 'flow') Flow.activate();
      if (S.view === 'runs') Runs.activate();
      if (S.view === 'code') Code.activate();
      if (S.view === 'approvals') Approvals.activate();
      if (S.view === 'health') Health.activate();
      renderReadonlyBanner();
      const params = new URLSearchParams(location.search);
      if (params.get('tour') === 'judge') {
        if (onboarding) onboarding.startJudge();
      } else if (params.get('open') === 'model') {
        // 深链：?open=model 直接打开模型中心（填 API Key 用），不再弹新手引导
        if (modelCenter) modelCenter.open();
      } else if (onboarding) {
        onboarding.maybeShow();
      }
      try {
        const l = await api.route('/agent/local');
        if (!(S.config && S.config.configured)) {
          toast('只读浏览模式：未配置模型，浏览 / 验证台可用；对话与总结不可用', 'ok');
        } else if (!(l && l.running && l.running.ok)) {
          toast('模型未就绪：打开「模型」可启动本机模型，或填云端 base_url', 'ok');
        }
      } catch (e) { /* 离线时已有状态提示 */ }
    });

    setInterval(() => {
      if (!S.health) loadHealth();
      if (S.view === 'flow' && !(S.chain && S.chain.running)) Flow.reload().catch(() => {});
      if (S.view === 'runs') Runs.reload().catch(() => {});
      if (S.view === 'approvals') Approvals.reload().catch(() => {});
      if (S.view === 'health') Health.reload().catch(() => {});
      if (S.view === 'chat') loadSessions().catch(() => {});
      if (S.view === 'assistant') Assistant.reload().catch(() => {});
      Assistant.refreshTopRoute().catch(() => {});
    }, 20000);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();
})();
