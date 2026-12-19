/* WP3 模型中心：统一「模型」入口，本地/云端分组、两类添加表单与上下文配置。
   纯函数（groupRoutes/providerPreset/modelRowModel）可在 Node 中测试；DOM 只在 mount 后创建。 */
import { esc, num } from '../core/format.js';
import { modelRow } from '../templates/model-row.js';

export const PROVIDERS = [
  { id: 'volcengine', name: '火山方舟', base: 'https://ark.cn-beijing.volces.com/api/v3', keyUrl: 'https://console.volcengine.com/ark' },
  { id: 'deepseek', name: 'DeepSeek', base: 'https://api.deepseek.com/v1', keyUrl: 'https://platform.deepseek.com' },
  { id: 'openai', name: 'OpenAI', base: 'https://api.openai.com/v1', keyUrl: 'https://platform.openai.com' },
  { id: 'dashscope', name: '阿里百炼', base: 'https://dashscope.aliyuncs.com/compatible-mode/v1', keyUrl: 'https://bailian.console.aliyun.com' },
  { id: 'custom', name: '自定义 OpenAI 兼容', base: '', keyUrl: '' },
];

export function providerPreset(id) {
  return PROVIDERS.find((p) => p.id === id) || PROVIDERS[PROVIDERS.length - 1];
}

export function groupRoutes(routes) {
  const list = Array.isArray(routes) ? routes : [];
  const local = [];
  const cloud = [];
  for (const r of list) {
    if (!r) continue;
    if (r.local || r.is_local) local.push(r);
    else cloud.push(r);
  }
  return { local, cloud };
}

export function routeTone(r) {
  if (!r || !r.enabled) return 'idle';
  if (r.last_status === 'ok') return 'ok';
  if (r.last_status === 'fail') return 'bad';
  return 'idle';
}

export function modelRowModel(r, selectedId) {
  const status = !r.enabled ? '已停用' : (r.last_status === 'ok' ? '可用' : (r.last_status === 'fail' ? '连接失败' : '未测试'));
  const tags = [];
  if (r.id === selectedId) tags.push('当前');
  if (r.legacy) tags.push('旧配置');
  if (r.context_window) tags.push(`ctx ${r.context_window}`);
  if (r.max_output_tokens) tags.push(`out ${r.max_output_tokens}`);
  if (r.context_auto === false) tags.push('自动上下文关');
  return {
    id: r.id,
    kind: (r.local || r.is_local) ? 'local' : 'cloud',
    name: `${r.label || '未命名'} · ${r.model || '—'}`,
    meta: r.base_url || '',
    status,
    tone: routeTone(r),
    tags,
    error: r.enabled && r.last_status === 'fail' ? (r.last_error || '连接失败，请检查日志或重试') : '',
  };
}

/** WP4：把预算 plan 转成展示行；未知窗口必须显式标注“估算上限”，不冒充真实值。 */
export function budgetRows(p) {
  const plan = p || {};
  return [
    [
      '模型窗口',
      plan.window_known
        ? `${num(plan.context_window)} tokens`
        : `约 ${num(plan.context_window)} tokens（估算上限）`,
    ],
    ['输出预留', `${num(plan.output_reserve)} tokens`],
    ['系统 / 工具', `${num(plan.system_tools_tokens)} tokens`],
    ['历史可用', `${num(plan.history_limit)} tokens`],
    ['历史口径', plan.history_limit_source === 'manual' ? '手动上限' : '按窗口自动'],
    ['自动调节', plan.context_auto ? '开' : '关'],
  ];
}

export function mountModelCenter({ api, toast, confirmGate, onModelChanged }) {
  let modal = document.getElementById('mModelCenter');
  if (!modal) {
    modal = document.createElement('div');
    modal.className = 'tz-modal';
    modal.id = 'mModelCenter';
    modal.hidden = true;
    modal.innerHTML = `
      <div class="tz-modal__box mc-box" role="dialog" aria-modal="true" aria-label="模型中心">
        <div class="tz-modal__head">
          <h3>模型</h3>
          <button class="icon-btn icon-btn--xs" type="button" data-close-mc aria-label="关闭"><svg class="ico"><use href="#i-x"></use></svg></button>
        </div>
        <div class="tz-modal__body">
          <div class="mc-top">
            <input id="mcSearch" type="search" placeholder="搜索模型（可选）" aria-label="搜索模型">
            <button class="btn btn--primary btn--sm" type="button" id="mcDone">完成</button>
          </div>
          <label class="mc-auto"><input type="checkbox" id="mcAuto"> <span>自动选择</span>
            <span class="mono-label">按手动顺序 / 本地优先；云端兜底需单独授权（当前版本保存为偏好，不改变已保存路由顺序）</span></label>
          <div class="mc-group">
            <div class="mc-group__head"><b>本地模型</b><span class="mono-label" id="mcLocalSummary"></span></div>
            <div id="mcLocalList" class="mc-list"></div>
          </div>
          <div class="mc-group">
            <div class="mc-group__head"><b>云端模型</b><span class="mono-label" id="mcCloudSummary"></span></div>
            <div id="mcCloudList" class="mc-list"></div>
          </div>
          <div class="mc-actions">
            <button class="btn btn--sm" type="button" id="mcAddBtn">＋ 添加模型</button>
            <button class="ghost-btn btn--sm" type="button" id="mcRefreshBtn">刷新</button>
          </div>
          <div class="mc-budget" id="mcBudget">
            <div class="mc-budget__head"><b>上下文预算</b><span class="mono-label" id="mcBudgetSource">读取中…</span></div>
            <div class="mc-budget__grid" id="mcBudgetGrid"></div>
            <div class="mc-budget__ops">
              <label class="mc-budget__session">会话<input id="mcSession" value="main" aria-label="要压缩的会话名"></label>
              <button class="ghost-btn btn--sm" type="button" id="mcCompressBtn">立即压缩</button>
              <span class="mono-label" id="mcBudgetMsg"></span>
            </div>
          </div>
          <div id="mcForm" class="mc-form" hidden></div>
        </div>
      </div>`;
    document.body.appendChild(modal);
  }
  const $ = (id) => modal.querySelector('#' + id);
  let routes = [];
  let selectedRouteId = null;
  let search = '';

  function close() { modal.hidden = true; }
  function open() {
    modal.hidden = false;
    loadRoutes().catch((e) => toast('读取模型失败：' + (e.message || e), 'bad'));
    loadBudget();
    const input = $('mcSearch');
    if (input) { input.focus(); input.select && input.select(); }
  }

  async function loadRoutes() {
    const cfg = await api.route('/agent/config');
    routes = Array.isArray(cfg.routes) ? cfg.routes : [];
    selectedRouteId = cfg.selected_route_id;
    renderList();
  }

  // WP4：预算来自当前首选路由窗口，全部为估算口径，不冒充 API usage。
  async function loadBudget() {
    const grid = $('mcBudgetGrid');
    if (!grid) return;
    try {
      const d = await api.tool('agent.context', { action: 'plan' });
      const p = (d && d.plan) || {};
      grid.innerHTML = budgetRows(p)
        .map(
          ([k, v]) =>
            `<div><span class="mono-label">${esc(k)}</span><div class="mc-budget__v">${esc(v)}</div></div>`,
        )
        .join('');
      $('mcBudgetSource').textContent = p.window_estimated
        ? '窗口未知，按 12000 估算'
        : (d.model || '');
      $('mcBudgetMsg').textContent = '全部为估算值，非 API 计费口径';
    } catch (e) {
      grid.innerHTML = '';
      $('mcBudgetMsg').textContent = '读取预算失败：' + (e.message || e);
    }
  }

  function filtered(list) {
    const q = search.trim().toLowerCase();
    if (!q) return list;
    return list.filter((r) => [r.label, r.model, r.base_url].some((v) => String(v || '').toLowerCase().includes(q)));
  }

  function renderList() {
    const { local, cloud } = groupRoutes(routes);
    const localList = filtered(local);
    const cloudList = filtered(cloud);
    $('mcLocalSummary').textContent = local.length ? `${local.length} 个` : '';
    $('mcCloudSummary').textContent = cloud.length ? `${cloud.length} 个` : '';
    $('mcLocalList').innerHTML = localList.length
      ? localList.map((r) => modelRow(modelRowModel(r, selectedRouteId))).join('')
      : '<div class="mc-empty">还没有本地模型 <button class="ghost-btn btn--sm" type="button" data-mc-action="add-local">选择 GGUF 并启动</button></div>';
    $('mcCloudList').innerHTML = cloudList.length
      ? cloudList.map((r) => modelRow(modelRowModel(r, selectedRouteId))).join('')
      : '<div class="mc-empty">还没有云端 API <button class="ghost-btn btn--sm" type="button" data-mc-action="add-cloud">添加云端模型</button></div>';
  }

  async function afterChange(msg) {
    await loadRoutes();
    if (onModelChanged) { try { await onModelChanged(); } catch (e) { /* 视图刷新失败不阻塞模型中心 */ } }
    if (msg) toast(msg, 'ok');
  }

  async function routeAction(action, r) {
    if (action === 'select') {
      await api.post('/model/routes', { action: 'update', id: r.id, priority: -1, enabled: 1 });
      return afterChange('已设为当前模型');
    }
    if (action === 'toggle') {
      await api.post('/model/routes', { action: 'update', id: r.id, enabled: r.enabled ? 0 : 1 });
      return afterChange(r.enabled ? '已停用' : '已启用');
    }
    if (action === 'test') {
      const res = await api.post('/model/routes', { action: 'test', id: r.id });
      const item = (res && res.results || [])[0];
      if (item && item.ok) return afterChange('连接正常');
      throw new Error((item && item.error) || '测试失败');
    }
    if (action === 'delete') {
      const ok = await confirmGate({ title: '删除模型路由', desc: `确定删除「${r.label || r.model}」？已保存的 API Key 将一并删除。`, okText: '删除', danger: true });
      if (!ok) return;
      await api.post('/model/routes', { action: 'delete', id: r.id });
      return afterChange('已删除');
    }
  }

  function renderForm(kind, route) {
    const form = $('mcForm');
    form.hidden = false;
    if (kind === 'cloud') {
      const r = route || {};
      const isEdit = !!route;
      form.innerHTML = `
        <div class="mc-form__head"><b>${isEdit ? '编辑云端模型' : '添加云端模型'}</b><button class="ghost-btn btn--sm" type="button" data-mc-cancel>取消</button></div>
        <div class="mc-grid">
          <label>服务商<select id="mcProvider">${PROVIDERS.map((p) => `<option value="${p.id}">${esc(p.name)}</option>`).join('')}</select></label>
          <label>API Key<input id="mcKey" type="password" autocomplete="off" placeholder="${isEdit ? '留空不修改（已保存）' : '粘贴你的 API Key'}"></label>
          <label>Model ID / Endpoint ID<input id="mcModel" value="${esc(r.model || '')}" placeholder="如 deepseek-chat 或 ep-..."></label>
          <label>展示名称（可留空）<input id="mcLabel" value="${esc(r.label || '')}" placeholder="默认使用 Model ID"></label>
          <label>base_url<input id="mcBase" value="${esc(r.base_url || '')}" placeholder="选择服务商后自动填充"></label>
          <label>上下文窗口（tokens，0=未知）<input id="mcCtx" type="number" min="0" value="${esc(r.context_window || 0)}"></label>
          <label>最大输出 tokens（0=自动）<input id="mcOut" type="number" min="0" value="${esc(r.max_output_tokens || 0)}"></label>
          <label class="mc-check"><input id="mcCtxAuto" type="checkbox" ${r.context_auto === false ? '' : 'checked'}> 自动上下文调节</label>
        </div>
        <div class="mc-form__ops">
          <button class="ghost-btn btn--sm" type="button" id="mcFetchModels">获取模型列表</button>
          <button class="ghost-btn btn--sm" type="button" id="mcTestCloud">测试连接</button>
          <button class="btn btn--primary btn--sm" type="button" id="mcSaveCloud">${isEdit ? '保存修改' : '添加模型'}</button>
        </div>
        <div id="mcFormMsg" class="mc-msg" role="alert"></div>`;
      const sel = form.querySelector('#mcProvider');
      const baseInput = form.querySelector('#mcBase');
      if (isEdit) {
        const preset = PROVIDERS.find((p) => r.base_url && r.base_url.startsWith(p.base.replace(/\/$/, '')));
        if (preset) sel.value = preset.id;
      } else {
        sel.value = 'deepseek';
        baseInput.value = providerPreset('deepseek').base;
      }
      sel.addEventListener('change', () => {
        const p = providerPreset(sel.value);
        if (p.base) baseInput.value = p.base;
      });
      form.querySelector('#mcFetchModels').addEventListener('click', async () => {
        const msg = form.querySelector('#mcFormMsg');
        msg.textContent = '正在获取模型列表…';
        try {
          const d = await api.tool('agent.models', { base_url: baseInput.value.trim(), api_key: form.querySelector('#mcKey').value.trim() });
          const list = (d && d.models) || [];
          if (!list.length) { msg.textContent = '服务返回空模型列表；仍可手动填写 Model ID。'; return; }
          const dl = document.createElement('datalist');
          dl.id = 'mcModelList';
          dl.innerHTML = list.map((m) => `<option value="${esc(m.id || m)}"></option>`).join('');
          form.appendChild(dl);
          form.querySelector('#mcModel').setAttribute('list', 'mcModelList');
          msg.textContent = `已获取 ${list.length} 个模型，可从下拉选择或手动输入。`;
        } catch (e) { msg.textContent = '获取模型列表失败：' + (e.message || e) + '（可手动填写 Model ID）'; }
      });
      form.querySelector('#mcTestCloud').addEventListener('click', async () => {
        const msg = form.querySelector('#mcFormMsg');
        msg.textContent = '正在测试连接（会发出一次最小真实请求，可能产生费用）…';
        try {
          const d = await api.tool('agent.models', { base_url: baseInput.value.trim(), api_key: form.querySelector('#mcKey').value.trim() });
          msg.textContent = d && d.count ? `连接成功，发现 ${d.count} 个模型。` : '连接成功，但未返回模型列表。';
        } catch (e) { msg.textContent = '连接失败：' + (e.message || e); }
      });
      form.querySelector('#mcSaveCloud').addEventListener('click', async () => {
        const msg = form.querySelector('#mcFormMsg');
        const payload = {
          action: isEdit ? 'update' : 'add',
          id: isEdit ? route.id : undefined,
          provider: sel.value,
          base_url: baseInput.value.trim(),
          model: form.querySelector('#mcModel').value.trim(),
          label: form.querySelector('#mcLabel').value.trim(),
          context_window: Number(form.querySelector('#mcCtx').value) || 0,
          max_output_tokens: Number(form.querySelector('#mcOut').value) || 0,
          context_auto: form.querySelector('#mcCtxAuto').checked ? 1 : 0,
        };
        const key = form.querySelector('#mcKey').value.trim();
        if (key) payload.api_key = key;
        if (!payload.base_url || !payload.model) { msg.textContent = '请填写 base_url 与 Model ID。'; return; }
        msg.textContent = '正在保存…';
        try {
          await api.post('/model/routes', payload);
          form.hidden = true;
          await afterChange(isEdit ? '已保存模型' : '已添加模型');
        } catch (e) { msg.textContent = '保存失败：' + (e.message || e); }
      });
      return;
    }
    // 本地模型表单
    const r = route || {};
    form.innerHTML = `
      <div class="mc-form__head"><b>${route ? '编辑本地模型' : '添加本地模型'}</b><button class="ghost-btn btn--sm" type="button" data-mc-cancel>取消</button></div>
      <div class="mc-grid">
        <label>llama-server 路径<input id="mcLlama" value="${esc(r.llama_path || '')}" placeholder="留空自动发现"></label>
        <label>GGUF 模型<select id="mcGguf"><option value="">加载中…</option></select></label>
        <label>GPU 设备<select id="mcDevice"><option value="cpu">CPU</option></select></label>
        <label>端口<input id="mcPort" type="number" min="1" max="65535" value="${esc(r.port || 8090)}"></label>
        <label>上下文窗口<input id="mcLocalCtx" type="number" min="512" value="${esc(r.context_window || 8192)}"></label>
        <label>GPU 层数<input id="mcNgl" type="number" min="0" value="99"></label>
      </div>
      <div class="mc-form__ops">
        <button class="btn btn--primary btn--sm" type="button" id="mcStartLocal">启动并测试</button>
        <button class="ghost-btn btn--sm" type="button" id="mcFetchDeps">找不到依赖？自动获取</button>
      </div>
      <div id="mcDeps" class="mc-msg" role="alert"></div>
      <div id="mcFormMsg" class="mc-msg" role="alert"></div>`;
    const msg = form.querySelector('#mcFormMsg');
    const fillModels = async () => {
      const d = await api.tool('agent.local', { probe_devices: '1' });
      const models = (d && d.models) || [];
      const g = form.querySelector('#mcGguf');
      g.innerHTML = models.length
        ? models.map((m) => `<option value="${esc(m.path)}">${esc(m.name || m.file || m.path)}${m.group ? ' · ' + esc(m.group) : ''}</option>`).join('')
        : '<option value="">未发现 .gguf：点上面「自动获取」，或设置 MODELS_DIR</option>';
      if (models.length && r.model_path) g.value = r.model_path;
      const dev = form.querySelector('#mcDevice');
      const devices = (d && d.devices) || [];
      dev.innerHTML = '<option value="cpu">CPU</option>' + devices.map((x) => `<option value="${esc(x.id)}"${x.recommended ? ' selected' : ''}>${esc(x.id)} · ${esc(x.name)}</option>`).join('');
      if (r.gpu_device) dev.value = r.gpu_device;
      if (d && d.recommended_device && !r.gpu_device) dev.value = d.recommended_device;
      if (d && d.warning) msg.textContent = '设备提示：' + d.warning;
      return { llama: (d && d.llama) || {}, models };
    };
    (async () => {
      try {
        const st = await fillModels();
        if (!st.llama.found) {
          msg.textContent = '没找到 llama-server：本机已有可跳过，否则点「找不到依赖？自动获取」。';
        }
      } catch (e) { msg.textContent = '读取本地模型失败：' + (e.message || e); }
    })();
    /* 依赖自动获取：deps.catalog 只读列清单，deps.fetch 走审批后多源下载 */
    form.querySelector('#mcFetchDeps').addEventListener('click', async () => {
      const box = form.querySelector('#mcDeps');
      if (box.dataset.open === '1') { box.dataset.open = ''; box.innerHTML = ''; return; }
      box.dataset.open = '1';
      box.textContent = '正在读取依赖清单…';
      let entries = [];
      try {
        const c = await api.tool('deps.catalog', {});
        entries = (c && c.entries) || [];
      } catch (e) { box.textContent = '读取依赖清单失败：' + (e.message || e); return; }
      if (!entries.length) { box.textContent = '依赖清单为空。'; return; }
      box.innerHTML = entries.map((x) => `
        <label class="mc-dep">
          <input type="radio" name="mcDepPick" value="${esc(x.id)}"${x.id === 'llama-win-vulkan' ? ' checked' : ''}>
          <span><b>${esc(x.title)}</b><em>${esc(x.note || '')}</em>
          <em>约 ${esc(String(x.approx_mb || 0))} MB → ${esc(x.dest || '')}</em></span>
        </label>`).join('') +
        '<div class="mc-form__ops"><button class="btn btn--primary btn--sm" type="button" id="mcDepGo">下载并安装</button></div>' +
        '<div id="mcDepMsg" class="mc-msg" role="alert"></div>';
      box.querySelector('#mcDepGo').addEventListener('click', async () => {
        const pick = box.querySelector('input[name="mcDepPick"]:checked');
        const m = box.querySelector('#mcDepMsg');
        if (!pick) { m.textContent = '先选一项。'; return; }
        m.textContent = '正在下载（多源自动兜底，大模型可能几分钟）…';
        try {
          const r = await api.post('/deps/fetch', { id: pick.value });
          const mb = Math.round(((r && r.bytes) || 0) / 1048576);
          m.textContent = `已就位：${(r && (r.path || r.llama_path)) || (r && r.dest) || ''}（源 ${(r && r.source_used) || '-'}，${mb} MB）`;
          toast('依赖已获取', 'ok');
          await fillModels();
        } catch (e) { m.textContent = '获取失败：' + (e.message || e); }
      });
    });
    form.querySelector('#mcStartLocal').addEventListener('click', async () => {
      const payload = {
        llama_path: form.querySelector('#mcLlama').value.trim(),
        model_path: form.querySelector('#mcGguf').value,
        device: form.querySelector('#mcDevice').value,
        port: Number(form.querySelector('#mcPort').value) || 8090,
        context_window: Number(form.querySelector('#mcLocalCtx').value) || 8192,
        gpu_layers: Number(form.querySelector('#mcNgl').value) || 0,
      };
      if (!payload.model_path) { msg.textContent = '请选择 .gguf 模型文件。'; return; }
      msg.textContent = '正在启动并检查模型（发现程序 → 加载模型 → 健康检查 → 拉取模型信息）…';
      try {
        await api.post('/agent/local/start', payload);
        form.hidden = true;
        await afterChange('本地模型已启动');
      } catch (e) { msg.textContent = '启动失败：' + (e.message || e); }
    });
  }

  async function routeForm(kind) {
    const form = $('mcForm');
    if (!form.hidden && form.dataset.kind === kind) { form.hidden = true; return; }
    form.dataset.kind = kind;
    renderForm(kind, null);
  }

  function bindOnce() {
    if (modal.dataset.bound === '1') return;
    modal.dataset.bound = '1';
    modal.addEventListener('click', async (e) => {
      const t = e.target;
      if (t === modal || t.closest('[data-close-mc]') || t.closest('#mcDone') || t.closest('[data-mc-cancel]')) { close(); return; }
      const act = t.closest('[data-mc-action]');
      if (act) {
        const a = act.dataset.mcAction;
        if (a === 'add-local') routeForm('local');
        if (a === 'add-cloud') routeForm('cloud');
        return;
      }
      const rowBtn = t.closest('[data-action="more"]');
      if (rowBtn) {
        const row = rowBtn.closest('[data-model-id]');
        const id = row && row.dataset.modelId;
        const r = routes.find((x) => String(x.id) === String(id));
        if (!r) return;
        const action = await chooseRouteAction(r);
        if (!action) return;
        try { await routeAction(action, r); } catch (err) { toast('操作失败：' + (err.message || err), 'bad'); }
      }
    });
    modal.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') { close(); e.stopPropagation(); }
    });
    $('mcSearch').addEventListener('input', (e) => { search = e.target.value || ''; renderList(); });
    $('mcAddBtn').addEventListener('click', () => {
      const form = $('mcForm');
      form.hidden = false;
      form.dataset.kind = 'cloud';
      renderForm('cloud', null);
    });
    $('mcRefreshBtn').addEventListener('click', () => loadRoutes().then(() => toast('已刷新模型列表', 'ok')).catch((e) => toast(e.message || '刷新失败', 'bad')));
    $('mcCompressBtn').addEventListener('click', async () => {
      const msg = $('mcBudgetMsg');
      const session = ($('mcSession').value || 'main').trim() || 'main';
      const ok = await confirmGate({
        title: '立即压缩会话历史',
        desc: `会把会话「${session}」较早的消息折叠成摘要（原文归档到 compressed_archive，可恢复）。`,
        detail: `POST /agent/context/compress · session=${session}`,
        okText: '压缩',
      });
      if (!ok) return;
      msg.textContent = '正在压缩…';
      try {
        const d = await api.post('/agent/context/compress', { session });
        if (d && d.compressed) {
          const n = (d.before_messages || 0) - (d.after_messages || 0);
          msg.textContent = `已压缩 ${n} 条旧消息，原文已归档可恢复`;
        } else {
          msg.textContent = (d && d.note) || '无需压缩';
        }
        await loadBudget();
      } catch (e) {
        msg.textContent = '压缩失败：' + (e.message || e);
      }
    });
    const auto = $('mcAuto');
    auto.checked = localStorage.getItem('yuheng.autoSelect') === '1';
    auto.addEventListener('change', () => localStorage.setItem('yuheng.autoSelect', auto.checked ? '1' : '0'));
  }

  function chooseRouteAction(r) {
    // 轻量操作面板：避免长列表每行铺 4 个按钮
    return new Promise((resolve) => {
      let box = document.getElementById('mcActionSheet');
      if (box) box.remove();
      box = document.createElement('div');
      box.id = 'mcActionSheet';
      box.className = 'mc-sheet';
      box.setAttribute('role', 'dialog');
      box.innerHTML = `<div class="mc-sheet__box">
        <b>${esc(r.label || r.model || '模型操作')}</b>
        <button type="button" data-pick="select">设为当前（置顶优先）</button>
        <button type="button" data-pick="test">测试连接</button>
        <button type="button" data-pick="toggle">${r.enabled ? '停用' : '启用'}</button>
        <button type="button" data-pick="edit">编辑配置 / 上下文</button>
        <button type="button" data-pick="delete" class="is-danger">删除</button>
        <button type="button" data-pick="">取消</button>
      </div>`;
      document.body.appendChild(box);
      box.addEventListener('click', async (ev) => {
        if (ev.target === box) { box.remove(); resolve(null); return; }
        const b = ev.target.closest('[data-pick]');
        if (!b) return;
        const pick = b.dataset.pick;
        box.remove();
        if (pick === 'edit') {
          const form = $('mcForm');
          form.hidden = false;
          form.dataset.kind = (r.local || r.is_local) ? 'local' : 'cloud';
          renderForm(form.dataset.kind, r);
          resolve(null);
          return;
        }
        resolve(pick || null);
      });
    });
  }

  bindOnce();
  return { open, close, reload: loadRoutes };
}
