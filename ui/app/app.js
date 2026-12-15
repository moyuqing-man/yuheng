/* =========================================================================
   图铸 TUZHU · 控制台能力层
   ---------------------------------------------------------------------
   设计原则：
   1. 界面不内置任何业务数据；所有数值来自本机 daemon（默认 127.0.0.1:7420）。
   2. 只读走 GET /exec?tool=…（或固定路由），写/执行走 POST + confirm=1，
      且必须先经前端确认弹窗，用户点「批准」后才发出请求。
   3. 没有数据就显示空态，不编数字。
   ========================================================================= */
(function () {
  'use strict';

  /* ------------------------------ 基础工具 ------------------------------ */
  const $ = (id) => document.getElementById(id);
  const $$ = (sel, root) => Array.from((root || document).querySelectorAll(sel));
  const HOST_KEY = 'tuzhu.host';
  const VIEW_KEY = 'tuzhu.view';
  const SESSION_KEY = 'tuzhu.session';

  const ICON = (name, cls) => `<svg class="${cls || 'ico ico--sm'}" aria-hidden="true"><use href="#${name}"></use></svg>`;

  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({
      '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
    }[c]));
  }
  function num(n, dec) {
    if (n == null || n === '' || Number.isNaN(Number(n))) return '—';
    const v = Number(n);
    return dec == null ? v.toLocaleString('zh-CN') : v.toFixed(dec);
  }
  function bytes(n) {
    n = Number(n) || 0;
    if (n < 1024) return n + ' B';
    if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
    if (n < 1073741824) return (n / 1048576).toFixed(1) + ' MB';
    return (n / 1073741824).toFixed(2) + ' GB';
  }
  function clock(ts) {
    if (!ts) return '—';
    const d = new Date(ts * 1000);
    const p = (v) => String(v).padStart(2, '0');
    return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
  }
  function ago(ts) {
    if (!ts) return '—';
    const s = Math.max(0, Date.now() / 1000 - Number(ts));
    if (s < 60) return Math.floor(s) + ' 秒前';
    if (s < 3600) return Math.floor(s / 60) + ' 分钟前';
    if (s < 86400) return Math.floor(s / 3600) + ' 小时前';
    return Math.floor(s / 86400) + ' 天前';
  }
  function nowClock() {
    const d = new Date();
    const p = (v) => String(v).padStart(2, '0');
    return `${p(d.getHours())}:${p(d.getMinutes())}`;
  }

  /* ------------------------------ API 客户端 ------------------------------ */
  const api = {
    host() {
      return (localStorage.getItem(HOST_KEY) || location.origin || 'http://127.0.0.1:7420').replace(/\/+$/, '');
    },
    setHost(h) {
      if (h) localStorage.setItem(HOST_KEY, h.replace(/\/+$/, ''));
      else localStorage.removeItem(HOST_KEY);
    },
    url(path) { return this.host() + path; },
    async get(path) {
      const r = await fetch(this.url(path), { cache: 'no-store' });
      const text = await r.text();
      let data;
      try { data = JSON.parse(text); } catch (e) { throw new ApiError('bad_json', '返回不是 JSON（HTTP ' + r.status + '）'); }
      return data;
    },
    /* 只读工具：GET /exec?tool=… */
    async tool(name, params) {
      const q = new URLSearchParams({ tool: name });
      Object.keys(params || {}).forEach((k) => {
        if (params[k] != null && params[k] !== '') q.set(k, params[k]);
      });
      const j = await this.get('/exec?' + q.toString());
      if (!j || j.ok !== true) throw new ApiError(errCode(j), errMsg(j));
      return j.data;
    },
    /* 固定只读路由，如 /health /sessions /gates */
    async route(path) {
      const j = await this.get(path);
      if (j && j.ok === false) throw new ApiError(errCode(j), errMsg(j));
      return j && j.data !== undefined ? j.data : j;
    },
    /* 写/执行：必须 confirm=1（调用前一律先经确认弹窗） */
    async post(path, body) {
      const sep = path.includes('?') ? '&' : '?';
      const r = await fetch(this.url(path + sep + 'confirm=1'), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: body ? JSON.stringify(body) : '',
      });
      const text = await r.text();
      let j;
      try { j = JSON.parse(text); } catch (e) { throw new ApiError('bad_json', '返回不是 JSON（HTTP ' + r.status + '）'); }
      if (!j || j.ok === false) throw new ApiError(errCode(j), errMsg(j));
      return j.data !== undefined ? j.data : j;
    },
  };

  function errCode(j) { return (j && j.error && j.error.code) || (j && j.code) || 'error'; }
  function errMsg(j) { return (j && j.error && j.error.message) || (j && j.message) || '未知错误'; }

  class ApiError extends Error {
    constructor(code, message) { super(message); this.code = code; }
  }

  /* ------------------------------ 全局状态 ------------------------------ */
  const S = {
    view: 'bench',
    health: null,
    tools: [],
    project: null,
    projects: [],
    sessions: [],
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
    chat: { session: localStorage.getItem(SESSION_KEY) || 'main', busy: false, pending: null },
    caseId: '__unit__',
    booted: false,
  };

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
  }

  function showError(e, where) {
    const msg = (e && e.message) || String(e);
    toast((where ? where + '：' : '') + msg, 'bad');
    if (window.console) console.warn('[tuzhu]', where || '', e);
  }

  const empty = (title, desc) => `<div class="empty"><b>${esc(title)}</b><p>${esc(desc)}</p></div>`;

  /* ------------------------------ 确认闸门 ------------------------------ */
  let confirmResolver = null;
  function confirmGate(opt) {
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
  const CRUMB = { chat: '对话', team: '团队', bench: '验证台', assets: '资产库', skill: '技能', code: '源码', flow: '编排', runs: '运行观测' };

  function switchView(v, opts) {
    if (!CRUMB[v]) v = 'bench';
    S.view = v;
    localStorage.setItem(VIEW_KEY, v);
    document.body.dataset.view = v;
    $$('.nav__item[data-nav]').forEach((b) => b.classList.toggle('is-active', b.dataset.nav === v));
    $$('.view[data-view-panel]').forEach((p) => {
      const on = p.dataset.viewPanel === v;
      p.hidden = !on;
      if (on) {
        p.classList.remove('is-entering');
        void p.offsetWidth;
        p.classList.add('is-entering');
      }
    });
    $('crumbNow').textContent = CRUMB[v];
    if (!opts || opts.load !== false) {
      if (v === 'bench') Bench.activate();
      if (v === 'assets') Assets.activate();
      if (v === 'skill') Skill.activate();
      if (v === 'code') Code.activate();
      if (v === 'flow') Flow.activate();
      if (v === 'runs') Runs.activate();
      if (v === 'chat') Chat.activate();
      if (v === 'team') Team.activate();
    }
  }

  /* ------------------------------ 左栏与状态 ------------------------------ */
  async function loadHealth() {
    try {
      const h = await api.route('/health');
      S.health = h;
      const plugins = (h.plugins || []).map((p) => p.name).join(' / ');
      setConn(true, '运行时在线',
        `${h.tool_count} 工具 · ${(h.plugins || []).length} 插件${plugins ? ' · ' + plugins : ''}`);
      const foot = $('footValue');
      if (foot) foot.textContent = `${h.tool_count} 工具`;
      const bar = $('footBar');
      if (bar) bar.style.setProperty('--p', '100%');
      $('footLabel').textContent = 'daemon ' + (h.version || '');
      return true;
    } catch (e) {
      S.health = null;
      setConn(false, 'daemon 未连接', '请先启动 tuzhu-daemon');
      $('footLabel').textContent = '服务';
      $('footValue').textContent = '离线';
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
      S.projects = (list && list.projects) || [];
    } catch (e) {
      S.projects = S.project ? [S.project] : [];
    }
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
    const chipBtn = $('wsChip');
    if (chipBtn) chipBtn.title = '切换工作区' + (S.project && S.project.root ? '：' + S.project.root : '');
    updateChatSide();
  }

  function renderRailProjects() {
    const box = $('projList');
    if (!box) return;
    if (!S.projects.length) {
      box.innerHTML = `<li class="rail__empty">${S.health ? 'daemon 未登记工作区' : 'daemon 未连接'}</li>`;
      return;
    }
    box.innerHTML = S.projects.map((p) => `
      <li class="tint-a">
        <button class="agent${p.active ? ' is-active' : ''}" type="button" data-project="${esc(p.slug)}">
          <span class="agent__icon">${ICON('i-layers', 'ico ico--xs')}</span>
          <span class="agent__meta">
            <b>${esc(p.name || p.slug)}</b>
            <em>${p.deliverable_count ? `交付包 ${p.deliverable_pass || 0}/${p.deliverable_count}` : esc(p.slug || '')}</em>
          </span>
        </button>
      </li>`).join('');
  }

  async function loadSessions() {
    try {
      const r = await api.route('/sessions');
      S.sessions = (r && r.sessions) || [];
    } catch (e) {
      S.sessions = [];
    }
    const badge = $('navChatBadge');
    if (badge) {
      badge.hidden = !S.sessions.length;
      badge.textContent = String(S.sessions.length);
    }
    const box = $('recentList');
    if (!box) return;
    if (!S.sessions.length) {
      box.innerHTML = `<li class="rail__empty">暂无会话</li>`;
      return;
    }
    box.innerHTML = S.sessions.slice(0, 12).map((s) => `
      <li><button class="recent${s.name === S.chat.session ? ' is-active' : ''}" type="button" data-session="${esc(s.name)}">
        <span>${esc(s.name)}</span><em class="mono-label">${s.messages || 0}</em>
      </button></li>`).join('');
    updateChatSide();
  }

  /* ------------------------------ 对话 ------------------------------ */
  const Chat = (function () {
    let es = null;
    let answerEl = null;
    let traceEl = null;
    let pendingCard = null;
    let deltaBuf = '';
    let rafId = 0;

    function activate() {
      if (!S.config) loadConfig().catch(() => {});
      renderHead();
    }

    function renderHead() {
      const t = $('chatTitle');
      const s = $('chatSub');
      const model = S.config && S.config.configured
        ? (S.config.model || '未命名模型') + ' · ' + (S.config.local ? '本地' : '云端')
        : '模型未配置';
      const routes = S.config && Array.isArray(S.config.routes) ? S.config.routes.length : 0;
      if (t) t.textContent = S.chat.session === 'main' ? '新会话' : S.chat.session;
      if (s) s.textContent = `会话 ${S.chat.session} · ${model}${routes ? ` · ${routes} 条路由` : ''}`;
      const cap = $('composerCap');
      if (cap) cap.textContent = S.usage && S.usage.total ? `${num(S.usage.total)} tokens` : '— tokens';
      const lc = $('btnCtxLocal');
      const cc = $('btnCtxCloud');
      if (lc) lc.classList.toggle('is-on', !!(S.config && S.config.local));
      if (cc) cc.classList.toggle('is-on', !!(S.config && !S.config.local));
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
          </div>`;
      }
      $('thread').appendChild(art);
      scrollEnd();
      return art;
    }

    function scrollEnd() {
      const s = $('stream');
      if (s) s.scrollTop = s.scrollHeight;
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

    function openStream(params) {
      closeStream();
      const q = new URLSearchParams(Object.assign({ confirm: '1' }, params));
      es = new EventSource(api.url('/agent/stream?' + q.toString()));
      es.onmessage = (m) => {
        let ev;
        try { ev = JSON.parse(m.data); } catch (e) { return; }
        handleEvent(ev);
      };
      es.onerror = () => {
        if (!es) return;
        if (es.readyState === EventSource.CLOSED) {
          Chat.finish('连接中断', false);
        }
      };
    }

    function closeStream() {
      if (es) { es.close(); es = null; }
    }

    function handleEvent(ev) {
      if (ev.event === 'start') {
        const cap = $('composerCap');
        if (cap && ev.budget) cap.textContent = `预算 ${num(ev.budget)} 字`;
        return;
      }
      if (ev.event === 'delta') {
        deltaBuf += ev.text || '';
        if (!rafId) rafId = requestAnimationFrame(flushDelta);
        return;
      }
      if (ev.event === 'tool') {
        if (traceEl) addStep(traceEl, ev.tool || 'tool', !!ev.ok, ev.summary || '');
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
      }
      if (body) pill(body.parentElement, ok ? '已完成' : '失败', false);
      if (result) {
        if (answerEl && result.reply) answerEl.textContent = result.reply;
        if (Array.isArray(result.steps) && traceEl && !traceEl.children.length) {
          result.steps.forEach((s) => addStep(traceEl, s.tool || s.name || 'step', s.ok !== false, s.summary || ''));
        }
        if (result.status === 'need_confirm' && result.pending) {
          S.chat.pending = result.pending;
          renderPending(body, result.pending);
        }
        if (result.usage) {
          const cap = $('composerCap');
          if (cap) cap.textContent = `本轮 ${num(result.usage.turn && result.usage.turn.total)} tokens`;
        }
      }
      scrollEnd();
      loadSessions().catch(() => {});
      loadUsage().catch(() => {});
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
          <button class="ghost-btn" type="button" data-pending="deny">拒绝</button>
        </div>`;
      body.appendChild(box);
      pendingCard = box;
      box.addEventListener('click', async (e) => {
        const b = e.target.closest('[data-pending]');
        if (!b) return;
        const act = b.dataset.pending;
        const yes = await confirmGate({
          title: act === 'approve' ? '批准执行工具' : '拒绝执行工具',
          desc: act === 'approve'
            ? `即将真实执行 ${pending.name}，可能写文件或启动进程。`
            : `不执行 ${pending.name}，并在对话里告知模型。`,
          detail: args,
          okText: act === 'approve' ? '批准并执行' : '确认拒绝',
        });
        if (!yes) return;
        b.disabled = true;
        box.remove();
        S.chat.pending = null;
        const node = appendMsg('agent', '', { agent: 'Agent', model: 'continue' });
        traceEl = node.querySelector('.trace');
        answerEl = node.querySelector('.answer');
        S.chat.busy = true;
        setBusy(true);
        openStream(act === 'approve' ? { session: S.chat.session, approve: '1' } : { session: S.chat.session, deny: '1' });
      });
    }

    function setBusy(on) {
      const send = $('sendBtn');
      const stop = $('stopBtn');
      if (send) send.disabled = on;
      if (stop) stop.hidden = !on;
    }

    async function send(text) {
      const msg = String(text || '').trim();
      if (!msg || S.chat.busy) return;
      if (!S.health) {
        const ok = await loadHealth();
        if (!ok) { toast('daemon 未连接：先启动 tuzhu-daemon', 'bad'); return; }
      }
      S.chat.busy = true;
      setBusy(true);
      appendMsg('user', msg);
      const node = appendMsg('agent', '', {
        agent: 'Agent',
        model: (S.config && S.config.model) || 'auto',
      });
      traceEl = node.querySelector('.trace');
      answerEl = node.querySelector('.answer');
      deltaBuf = '';
      const mode = ($('askMode') && $('askMode').value) || 'run';
      if (mode === 'plan') { runPlan(msg, node); return; }
      if (mode === 'orchestrate') { runOrchestrate(msg, node); return; }
      openStream({ session: S.chat.session, message: msg });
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
      $('thread').querySelectorAll('.msg').forEach((n) => n.remove());
      const pend = $('thread').querySelectorAll('.pending');
      pend.forEach((n) => n.remove());
      showEmpty(true);
      renderHead();
      $('composerInput').focus();
    }

    function selectSession(name) {
      if (!name) return;
      S.chat.session = name;
      localStorage.setItem(SESSION_KEY, name);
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
    }

    return { activate, bind, send, selectSession, newChat, renderHead, showEmpty };
  })();

  /* ------------------------------ 验证台 ------------------------------ */
  const Bench = (function () {
    let activated = false;
    let sel = '__unit__';

    async function activate() {
      if (!activated) {
        activated = true;
        Bench3D.init();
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
      const want = localStorage.getItem('tuzhu.asset') || '';
      const pick = list.find((a) => a.name === want) || list[0];
      S.asset = await api.tool('asset.get', { name: pick.name });
      localStorage.setItem('tuzhu.asset', pick.name);
      return S.asset;
    }

    async function reload() {
      const sub = $('benchSub');
      if (!S.health) {
        const ok = await loadHealth();
        if (!ok) {
          $('benchSrc').textContent = 'daemon 离线';
          const be = $('benchEmpty');
          if (be) { be.hidden = false; be.innerHTML = empty('连不上 daemon', '先启动 tuzhu-daemon，验证台的数据全部来自它的工具（bench.scene / sim.physics / asset.get）。'); }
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
      if (sub) {
        const scenes = (S.scene && S.scene.scenes) || [];
        sub.textContent = `数据源：bench.scene ${scenes.length} 例 · sim.physics · asset.get` +
          (failed.length ? ` · ${failed.length} 项读取失败` : '');
      }
      renderHUD();
      renderCases();
      renderRig();
      renderPhysics();
      select(sel);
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
      if (cnt) cnt.textContent = scenes.length ? `${scenes.length} 个公开案例` : '无案例';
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
          : '没有资产包：在 deliverables/<name>/ 放 asset.json 与 *.glb 即可';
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
      if (!p) { box.innerHTML = `<li><span>—</span><b>无数据</b></li>`; return; }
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
        }, null, 2) : '— 无 sim.physics 数据 —';
      }
      const list = $('physChecks');
      if (list) {
        const reports = (S.sim && S.sim.reports) || [];
        if (!reports.length) { list.innerHTML = `<li class="rail__empty">没有仿真报告</li>`; }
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
      return localStorage.getItem('tuzhu.asset') || (cur && cur.name) || '';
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
        box.innerHTML = empty('这个工作区还没有资产', '在 deliverables/<name>/ 放 asset.json 与 *.glb，即可出现在这里；资产库跟着工作区切换。');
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
        const current = localStorage.getItem('tuzhu.asset') || (S.asset && S.asset.name) || '';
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
      localStorage.setItem('tuzhu.asset', cur.name);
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

    function init() {
      const canvas = $('benchCv3d');
      if (!canvas) return;
      if (typeof THREE === 'undefined' || !THREE.WebGLRenderer) {
        usingThree = false;
        setSource('2D 降级 · three.js 未加载');
        drawFallback2D();
        return;
      }
      try {
        renderer = new THREE.WebGLRenderer({ canvas, antialias: true, alpha: true });
        renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
        scene3 = new THREE.Scene();
        camera = new THREE.PerspectiveCamera(42, 1, 0.01, 100);
        controls = THREE.OrbitControls ? new THREE.OrbitControls(camera, renderer.domElement) : null;
        if (controls) {
          controls.enableDamping = true;
          controls.dampingFactor = 0.08;
          controls.minDistance = 0.6;
          controls.maxDistance = 24;
        }
        scene3.add(new THREE.AmbientLight(0xffffff, 0.62));
        const k = new THREE.DirectionalLight(0xffffff, 0.9);
        k.position.set(3, 6, 4);
        scene3.add(k);
        const f = new THREE.DirectionalLight(0x7fb2ff, 0.35);
        f.position.set(-4, -2, -3);
        scene3.add(f);
        const grid = new THREE.GridHelper(6, 24, 0x2a2d31, 0x17191b);
        grid.position.y = -0.9;
        scene3.add(grid);
        usingThree = true;
        resize();
        window.addEventListener('resize', resize);
        tick();
      } catch (e) {
        usingThree = false;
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
      } else {
        canvas.width = w;
        canvas.height = h;
        drawFallback2D();
      }
    }

    function tick() {
      if (disposed) return;
      raf = requestAnimationFrame(tick);
      const t = performance.now() / 1000;
      spinners.forEach((s) => { s.obj.rotation[s.axis || 'y'] = t * (s.rpm || 0) * Math.PI / 30; });
      if (controls) controls.update();
      if (renderer && scene3 && camera) renderer.render(scene3, camera);
    }

    function clearGroup() {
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
          o.material = o.material || new THREE.MeshStandardMaterial({ color: 0x9aa4ad, metalness: 0.25, roughness: 0.55 });
          if (o.material) o.material.side = THREE.DoubleSide;
          basePos.push({ obj: o.parent || o, pos: (o.parent || o).position.clone() });
          if (/桨|prop|rotor|blade/i.test(o.name)) {
            spinners.push({ obj: o, axis: 'y', rpm: (S.physics && S.physics.rotor && S.physics.rotor.rpm_hover) ? S.physics.rotor.rpm_hover / 60 : 1 });
          }
        });
        setSource('整机 · GLB');
        setLoading(false);
        applyExplode();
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
      const gname = a.meshes_global || 'TUZHU_MESHES';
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
      mode = 'B';
      setSource('案例 · 几何基元');
      setLoading(false);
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
    }

    function toggleExplode() {
      explode = !explode;
      applyExplode();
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

    return {
      init, resize, loadUnit, loadScene: loadScenePrimitives, reset, toggleExplode,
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
      if (!entries.length) { box.innerHTML = `<li class="rail__empty">无门禁数据</li>`; return; }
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
      if (!S.sessions.length) { box.innerHTML = `<li class="rail__empty">暂无会话</li>`; return; }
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
        $('boardNodes').innerHTML = `<div class="board-empty">${empty('没有门禁数据', 'daemon 的 gates.open 没有返回条目；确认交付包里已有 gates 索引（deliverables/*/gates）。')}</div>`;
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
      try { S.audit = ((await api.route('/audit?limit=30')) || {}).entries || []; } catch (e) { S.audit = []; }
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
        <li>
          <time class="mono-label">${clock(a.ts)}</time>
          <b>${esc(a.action || '')}</b>
          <span>${esc(summaryOf(a))}</span>
          <em class="state state--${a.ok === false ? 'fail' : 'ok'}">${a.ok === false ? 'fail' : 'ok'}</em>
        </li>`).join('');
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
      uploaded.push({ name: r.filename || file.name, size: r.bytes || file.size });
      updateChatSide();
      toast(`已上传 ${r.filename || file.name} → sandbox/uploads`, 'ok');
    } catch (e) { showError(e, '上传'); }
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
    $('btnCtxLocal').addEventListener('click', () => toast(S.config && S.config.base_url ? 'base_url：' + S.config.base_url : '未配置模型地址', 'ok'));
    $('btnCtxCloud').addEventListener('click', () => toast(S.config && S.config.routes ? `${S.config.routes.length} 条模型路由` : '没有云端路由；可在设置里填 base_url', 'ok'));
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
      localStorage.removeItem('tuzhu.asset');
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
      box.innerHTML = `<li class="rail__empty">还没有工作区：点左下「新建工作区」</li>`;
      return;
    }
    box.innerHTML = S.projects.map((p) => `
      <li><button class="ws-row${p.active ? ' is-on' : ''}" type="button" data-ws="${esc(p.slug)}">
        <span class="ws-row__ico"><svg class="ico ico--xs"><use href="#i-layers"></use></svg></span>
        <span class="ws-row__meta">
          <b>${esc(p.name || p.slug)}</b>
          <em>${esc(p.root || '')}</em>
        </span>
        <span class="ws-row__tag">${p.deliverable_count ? `${p.deliverable_pass || 0}/${p.deliverable_count} 交付` : (p.active ? '当前' : '切换')}</span>
      </button></li>`).join('');
    box.querySelectorAll('[data-ws]').forEach((b) => {
      b.addEventListener('click', () => {
        if (b.classList.contains('is-on')) { closeWorkspaceModal(); return; }
        switchWorkspace(b.dataset.ws);
      });
    });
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
      desc: '会建 deliverables / runs / output / docs / models / .tuzhu/sessions，并切换为当前工作区。',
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
      localStorage.removeItem('tuzhu.asset');
      await refreshAll();
    } catch (e) { showError(e, '新建工作区'); }
  }

  async function loadRoutes() {
    const box = $('msRoutes');
    if (!box) return;
    try {
      const d = await api.route('/models/routes');
      const list = (d && d.routes) || [];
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
      box.innerHTML = `<li class="rail__empty">${esc(e.message)}</li>`;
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
    } catch (e) { S.config = null; }
    const chip = $('modelChip');
    if (chip) {
      const label = S.config && S.config.configured
        ? (S.config.model || '未命名模型')
        : '模型未配置';
      chip.querySelector('span').textContent = label;
      chip.title = S.config ? (S.config.base_url || '') : '';
    }
    Chat.renderHead();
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
      add('内核', 'bad', '连不上 daemon', '双击 start.cmd / 图铸.exe 启动；端口被占用会提示换端口');
    } else {
      add('内核', 'ok', `${health.name || 'tuzhu'} ${health.version || ''} · ${health.tool_count} 工具`);
      const plugins = health.plugins || [];
      const drone = plugins.filter((p) => p.name === 'drone').length;
      add('插件', drone ? 'ok' : 'warn',
        plugins.map((p) => `${p.name} ${p.version}(${p.tools})`).join(' / ') || '没有领域插件',
        drone ? '' : '门禁 / 验证台 / 链路需要对应领域插件与 tuzhu.exe 同目录');
      add('SQLite', health.db ? 'ok' : 'warn', health.db ? '可用（会话与用量持久化）' : '不可用（会话/用量会退化）',
        health.db ? '' : '用 start.cmd 启动，或把 TUZHU_DB 指到可写目录');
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
        sel.innerHTML = `<option value="">没找到 llama-server.exe（可放进 PATH 或设置 TUZHU_LLAMA）</option>`;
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
    let cur = null;        // 当前技能定义（skill.get 结果）
    let inputs = {};       // 表单值
    let running = false;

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
          const card = e.target.closest('[data-skill]');
          if (card) select(card.dataset.skill).catch((err) => showError(err, '读取技能'));
        });
      }
      const form = $('skillForm');
      if (form) {
        form.addEventListener('click', (e) => {
          if (e.target.closest('#skillRunBtn')) run().catch((err) => showError(err, '运行技能'));
        });
        form.addEventListener('input', (e) => {
          const f = e.target.closest('[data-input]');
          if (f) inputs[f.dataset.input] = f.value;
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
        if (pill) pill.textContent = `${(r && r.total) || 0} 条技能`;
      } catch (e) {
        groups = []; broken = [];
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
      const total = groups.reduce((a, g) => a + ((g.skills || []).length), 0);
      if (cnt) cnt.textContent = total ? `${total} 条 · ${groups.length} 个领域` : '—';
      if (!total) {
        box.innerHTML = broken.length
          ? `<div class="empty"><b>技能文件有错</b><p>${esc(broken.join('；'))}</p></div>`
          : empty('还没有技能', '在工程根目录 skills/ 下放 *.json（schema: tuzhu/skill@1），点刷新即可看到。');
        return;
      }
      let html = '';
      groups.forEach((g) => {
        const items = g.skills || [];
        if (!items.length) return;
        html += `<div class="skill-group">
          <div class="skill-group__head"><span>${esc(g.domain || 'generic')}</span><span>${items.length}</span><i></i></div>
          <div class="skill-grid">${items.map(cardHtml).join('')}</div>
        </div>`;
      });
      if (broken.length) {
        html += `<div class="skill-group">
          <div class="skill-group__head"><span>broken</span><span>${broken.length}</span><i></i></div>
          <div class="skill-note is-warn">${esc(broken.join('；'))}</div>
        </div>`;
      }
      box.innerHTML = html;
    }

    function cardHtml(s) {
      const on = cur && cur.id === s.id;
      const bad = s.ok === false;
      const steps = s.steps_total != null ? s.steps_total : (s.steps || []).length;
      return `<button class="skill-card${on ? ' is-on' : ''}${bad ? ' is-bad' : ''}" type="button" data-skill="${esc(s.id)}">
        <span class="skill-card__top"><b>${esc(s.name || s.id)}</b><em>${esc(String(steps))} 步</em></span>
        <p>${esc(s.summary || s.when || s.id)}</p>
      </button>`;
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
      (cur.gates || []).forEach((g) => tags.push(`<span class="skill-tag">${esc(g)}</span>`));
      (cur.expects || []).forEach((p) => tags.push(`<span class="skill-tag">产物 ${esc(p)}</span>`));
      tags.push(cur.writes
        ? '<span class="skill-tag is-warn">写操作 · 需批准</span>'
        : '<span class="skill-tag is-ok">只读</span>');

      const problems = cur.problems || [];
      let html = '';
      if (cur.summary) html += `<p class="skill-summary">${esc(cur.summary)}</p>`;
      if (cur.when) html += `<p class="skill-summary" style="padding-top:0;color:var(--text-3)">触发：${esc(cur.when)}</p>`;
      html += `<div class="skill-tags">${tags.join('')}</div>`;
      if (problems.length) html += `<div class="skill-note is-bad">${esc(problems.join('；'))}</div>`;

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

    return { activate, reload, select };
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

    function activate() {
      if (!booted) { booted = true; bind(); }
      return reload();
    }

    function bind() {
      const rl = $('teamReload');
      if (rl) rl.addEventListener('click', () => reload().then(() => toast('团队已刷新', 'ok')).catch((e) => showError(e, '刷新团队')));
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
      const chBox = $('teamChannels');
      if (chBox) {
        chBox.addEventListener('click', (e) => {
          const t = e.target.closest('[data-test]');
          if (t) { testChannel(t.dataset.test).catch((err) => showError(err, '测试通道')); return; }
          const ed = e.target.closest('[data-chedit]');
          if (ed) { fillChannel(ed.dataset.chedit); return; }
          const tg = e.target.closest('[data-chtoggle]');
          if (tg) { toggleChannel(tg.dataset.chtoggle, tg.dataset.on === '1').catch((err) => showError(err, '启停通道')); return; }
          const del = e.target.closest('[data-chdel]');
          if (del) { deleteChannel(del.dataset.chdel).catch((err) => showError(err, '删除通道')); }
        });
      }
      const chForm = $('chForm');
      if (chForm) {
        chForm.addEventListener('submit', (e) => {
          e.preventDefault();
          saveChannel().catch((err) => showError(err, '保存通道'));
        });
      }
      const chReset = $('chReset');
      if (chReset) chReset.addEventListener('click', () => fillChannel(''));
    }

    function switchTab(name) {
      $$('#teamTabs [data-team-tab]').forEach((b) => b.classList.toggle('is-active', b.dataset.teamTab === name));
      $$('.team__pane[data-team-pane]').forEach((p) => { p.hidden = p.dataset.teamPane !== name; });
      if (name === 'mail') loadMail().catch((e) => showError(e, '读取信箱'));
      if (name === 'decision') loadDecisions().catch((e) => showError(e, '读取决定池'));
      if (name === 'schedule') loadSchedules().catch((e) => showError(e, '读取定时任务'));
      if (name === 'stats') loadStats().catch((e) => showError(e, '读取统计'));
      if (name === 'channel') loadChannels().catch((e) => showError(e, '读取通道'));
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
          pill.textContent = `${(state.agents || []).length} 位成员 · ${rooms.length} 个房间 · 积压 ${backlog}`;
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
      const stPane = document.querySelector('.team__pane[data-team-pane="stats"]');
      if (stPane && !stPane.hidden) loadStats().catch(() => {});
      const chPane = document.querySelector('.team__pane[data-team-pane="channel"]');
      if (chPane && !chPane.hidden) loadChannels().catch(() => {});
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

    function bubble(m) {
      const s = m.sender || {};
      const mine = s.kind === 'owner';
      const refs = (m.refs || []).map((x) => `<span class="bub__ref">${esc((x && x.type) || 'ref')}:${esc((x && x.id) || '')}</span>`).join('');
      const rep = m.reply_to ? `<div class="bub__reply">↳ 回复 ${esc(m.reply_to)}</div>` : '';
      return `<div class="bub${mine ? ' is-me' : ''}" data-msg="${esc(m.msg_id)}">
        <div class="bub__av">${avatarOf(s.agent_id)}</div>
        <div class="bub__body">
          <div class="bub__who">
            <b>${esc(s.name || s.agent_id || '?')}</b>
            ${s.role ? `<span>${esc(s.role)}</span>` : ''}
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
        return `<div class="mcard">
          <div class="mcard__av">${avatarOf(a.agent_id)}</div>
          <div class="mcard__body">
            <b>${esc(a.name)}</b><em>${esc(a.role_title || a.slot || '')}</em>
            <div class="mcard__caps">${capHtml}${a.name_source === 'fallback' ? '<span class="mcard__cap">词表取名</span>' : ''}</div>
            ${hist ? `<div class="mcard__hist">${hist}</div>` : ''}
          </div>
        </div>`;
      }).join('');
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
        return `<span class="dp-card__opt${on}">${esc(o.id)}${label}</span>`;
      }).join('');
      const badge = it.auto_replay ? `<span class="dp-card__badge">沿用 · 第 ${Number((it.history && it.history.hits) || 0) + 1} 次</span>` : '';
      const ops = (it.opinions || []).map((o) => `<div>· ${esc(o.role || o.agent_id)}（${esc(o.stance)}，${esc(o.confidence)}）：${esc(o.text)}</div>`).join('');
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
        ${badge}
        <div class="dp-card__q">${esc(it.question)}</div>
        <div class="dp-card__opts">${chips}</div>
        <div class="dp-card__meta">${esc(it.kind || 'choice')}${due ? ' · 截止 ' + esc(due) : ''}${it.default ? ' · 默认 ' + esc(it.default) : ''}</div>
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

    async function loadChannels() {
      const box = $('teamChannels');
      if (!box) return;
      if (!ch) box.innerHTML = `<div class="team-empty">读取通道…</div>`;
      ch = await api.route('/team/channels');
      renderChannels();
    }

    function renderChannels() {
      const box = $('teamChannels');
      if (!box) return;
      const list = (ch && ch.channels) || [];
      if (!list.length) {
        box.innerHTML = `<div class="team-empty">还没有通道。加一个之后，决定卡会同步出一份摘要到它的 outbox；没有通道也能在决定池里照常裁决。</div>`;
        return;
      }
      box.innerHTML = list.map((c) => {
        const caps = c.caps || {};
        const cb = c.callback ? `${location.origin}${c.callback}` : '未生成（先保存）';
        const ob = (c.outbox || []).slice(0, 2).map((o) => `${esc(o.state)}#${num(o.id, 0)}`).join(' · ');
        return `<div class="ch__row${c.enabled ? '' : ' is-off'}">
          <div><b>${esc(c.label)}</b><em>${esc(c.kind)} · #${num(c.id, 0)} · ${esc(c.target || '未填目标')}</em></div>
          <div><em>${esc(cb)}</em><em>secret ${esc(c.secret || '未配置')} · ${caps.can_reply ? '可回执' : '只通知'}${caps.can_exec ? ' · 可执行' : ''}</em></div>
          <div><b>${c.enabled ? '启用' : '停用'}</b><em>失败 ${num(c.fail_count, 0)}</em></div>
          <div><em>${esc(ob || '无投递')}</em></div>
          <div class="ch__ops">
            <button type="button" class="is-primary" data-test="${num(c.id, 0)}">测试</button>
            <button type="button" data-chtoggle="${num(c.id, 0)}" data-on="${c.enabled ? '0' : '1'}">${c.enabled ? '停用' : '启用'}</button>
            <button type="button" data-chedit="${num(c.id, 0)}">编辑</button>
            <button type="button" data-chdel="${num(c.id, 0)}">删除</button>
          </div>
        </div>`;
      }).join('');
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

    async function testChannel(id) {
      const r = await api.post('/channel/test', { id });
      await loadChannels();
      toast(`已入队 · ${(r && r.state) || ''} · ${(r && r.path) || ''}`, 'ok');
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
      { label: '运行交付链', hint: 'chain.run', icon: 'i-play', action: () => { switchView('flow'); setTimeout(() => $('runFlow').click(), 200); } },
      { label: '设置', hint: '', icon: 'i-sliders', action: openSettings },
    ] },
    { group: '跳转', items: [
      { label: '对话', hint: 'G C', icon: 'i-chat', action: () => switchView('chat') },
      { label: '团队', hint: 'G M', icon: 'i-user', action: () => switchView('team') },
      { label: '验证台', hint: 'G B', icon: 'i-code', action: () => switchView('bench') },
      { label: '资产库', hint: 'G A', icon: 'i-db', action: () => switchView('assets') },
      { label: '切换工作区', hint: 'ws', icon: 'i-layers', action: () => openWorkspaceModal() },
      { label: '技能', hint: 'G K', icon: 'i-zap', action: () => switchView('skill') },
      { label: '源码', hint: 'G S', icon: 'i-terminal', action: () => switchView('code') },
      { label: '编排', hint: 'G F', icon: 'i-branch', action: () => switchView('flow') },
      { label: '运行观测', hint: 'G R', icon: 'i-activity', action: () => switchView('runs') },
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
    if (S.view === 'bench') Bench.reload().catch(() => {});
    if (S.view === 'assets') Assets.reload().catch(() => {});
    if (S.view === 'skill') Skill.reload().catch(() => {});
    if (S.view === 'flow') Flow.reload().catch(() => {});
    if (S.view === 'runs') Runs.reload().catch(() => {});
  }

  function bindChrome() {
    document.querySelectorAll('.nav__item[data-nav]').forEach((b) => {
      b.addEventListener('click', () => switchView(b.dataset.nav));
    });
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
    $('recentList').addEventListener('click', (e) => {
      const b = e.target.closest('[data-session]');
      if (b) Chat.selectSession(b.dataset.session);
    });
    $('projList').addEventListener('click', async (e) => {
      const b = e.target.closest('[data-project]');
      if (!b) return;
      await switchWorkspace(b.dataset.project);
    });
    $('wsChip').addEventListener('click', openWorkspaceModal);
    $('wsNew').addEventListener('click', () => { closeWorkspaceModal(); openProjectModal(); });
    $$('[data-close-ws]').forEach((b) => b.addEventListener('click', closeWorkspaceModal));
    $('btnSettings').addEventListener('click', openSettings);
    $('modelChip').addEventListener('click', openSettings);
    $('btnAudit').addEventListener('click', () => { switchView('runs'); setTimeout(() => $('auditList').scrollIntoView({ block: 'center' }), 200); });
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
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') {
        if (!$('mConfirm').hidden) closeConfirm(false);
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
    FX.bind();
    bindChrome();
    Chat.bind();
    bindChatSide();
    Bench.bind();
    Palette.bind();

    const v = localStorage.getItem(VIEW_KEY) || 'bench';
    switchView(CRUMB[v] ? v : 'bench', { load: false });

    refreshAll().then(async () => {
      S.booted = true;
      if (S.view === 'bench') Bench.activate();
      if (S.view === 'assets') Assets.activate();
      if (S.view === 'skill') Skill.activate();
      if (S.view === 'flow') Flow.activate();
      if (S.view === 'runs') Runs.activate();
      if (S.view === 'code') Code.activate();
      try {
        const l = await api.route('/agent/local');
        if (!(l && l.running && l.running.ok)) {
          toast('模型未就绪：打开「设置」可启动本机模型，或填云端 base_url', 'bad');
        }
      } catch (e) { /* 离线时已有状态提示 */ }
    });

    setInterval(() => {
      if (!S.health) loadHealth();
      if (S.view === 'flow' && !(S.chain && S.chain.running)) Flow.reload().catch(() => {});
      if (S.view === 'runs') Runs.reload().catch(() => {});
      if (S.view === 'chat') loadSessions().catch(() => {});
    }, 20000);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();
})();
