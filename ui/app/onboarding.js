/* WP6 新手引导与评委 3 分钟路径（纯 DOM，无依赖；可跳过、可重看）。
   localStorage["yuheng.onboarding.v1"] 只记录本机偏好，不写 Key/令牌。 */

export const ONBOARDING_KEY = 'yuheng.onboarding.v1';

export const ONBOARDING_STEPS = [
  {
    id: 'welcome',
    title: '欢迎使用玉衡 YUHENG',
    body: '玉衡不属于任何组织或平台，它属于你自己：数据默认留在本机，模型可选本地或云端，写文件/执行命令需要你批准，不知道的事才联网去查。你可以先随便看看，之后在「设置」里重新打开本引导。',
    primary: '先随便看看',
  },
  {
    id: 'model',
    title: '连接模型',
    body: '在模型中心添加本地 GGUF 或云端 API。零模型时门禁、验证台和报告仍可浏览；模型配置入口始终可用。',
    primary: '打开模型中心',
  },
  {
    id: 'workspace',
    title: '认识工作区',
    body: '左上角切换工作区；验证台看真实算例，门禁查看结论与来源，对话区向模型提问，审批中心处理写/执行确认。',
    primary: '下一步',
  },
  {
    id: 'first',
    title: '第一个任务',
    body: '可以先去门禁页查看当前工作区的未关闭门禁；没有数据时先切换或新建一个工作区。',
    primary: '开始使用',
  },
];

export function judgeSteps() {
  return [
    { id: 'bench', label: '① 验证台看真实算例', hint: '打开验证台（没有数据时显示空状态）' },
    { id: 'flow', label: '② 门禁点一条结论查看来源', hint: '进入编排/门禁页，点击 G1 等节点查看详情' },
    { id: 'health', label: '③ 报告与健康区分估算/实测', hint: '健康自检与报告中标注估算/API 已报告' },
    { id: 'run', label: '④ 可选：触发一次写操作并取消确认框', hint: '点击“运行链路”弹出确认框后点取消，不会真正执行' },
  ];
}

export function shouldShowOnboarding(storage, search) {
  try {
    const params = new URLSearchParams(search || '');
    if (params.get('tour') === 'judge') return false;
    return !storage.getItem(ONBOARDING_KEY);
  } catch (e) { return true; }
}

export function initOnboarding({ switchView, onOpenModelCenter, toast }) {
  let overlay = document.getElementById('onboardingOverlay');
  if (!overlay) {
    overlay = document.createElement('div');
    overlay.id = 'onboardingOverlay';
    overlay.className = 'onboarding-overlay';
    overlay.hidden = true;
    overlay.innerHTML = `
      <div class="onboarding-card" role="dialog" aria-modal="true" aria-labelledby="onbTitle">
        <div class="onboarding-card__step" id="onbStep"></div>
        <h3 id="onbTitle"></h3>
        <p id="onbBody"></p>
        <div class="onboarding-card__ops">
          <button class="ghost-btn btn--sm" type="button" data-onb-skip>跳过</button>
          <span class="onboarding-card__grow"></span>
          <button class="ghost-btn btn--sm" type="button" data-onb-prev>上一步</button>
          <button class="btn btn--primary btn--sm" type="button" data-onb-next>下一步</button>
        </div>
      </div>`;
    document.body.appendChild(overlay);
  }
  let judge = document.getElementById('judgePath');
  if (!judge) {
    judge = document.createElement('div');
    judge.id = 'judgePath';
    judge.className = 'onboarding-overlay';
    judge.hidden = true;
    judge.innerHTML = `
      <div class="onboarding-card onboarding-card--judge" role="dialog" aria-modal="true" aria-labelledby="judgeTitle">
        <div class="onboarding-card__step">3 分钟上手路径</div>
        <h3 id="judgeTitle">从真实数据开始，不自动执行写操作</h3>
        <div id="judgeList" class="judge-list"></div>
        <div class="onboarding-card__ops">
          <button class="ghost-btn btn--sm" type="button" data-judge-close>关闭</button>
          <span class="onboarding-card__grow"></span>
          <span class="mono-label">每一步只跳转页面，写操作仍需你在确认框批准</span>
        </div>
      </div>`;
    document.body.appendChild(judge);
  }
  let index = 0;
  let lastFocus = null;

  function finish(status) {
    try { localStorage.setItem(ONBOARDING_KEY, status || 'done'); } catch (e) { /* 隐私模式忽略 */ }
    overlay.hidden = true;
    if (lastFocus && lastFocus.focus) { try { lastFocus.focus(); } catch (e) {} }
  }

  function renderStep() {
    const step = ONBOARDING_STEPS[index] || ONBOARDING_STEPS[0];
    const el = overlay.querySelector('#onbStep');
    if (el) el.textContent = `第 ${index + 1} / ${ONBOARDING_STEPS.length} 步`;
    overlay.querySelector('#onbTitle').textContent = step.title;
    overlay.querySelector('#onbBody').textContent = step.body;
    const prev = overlay.querySelector('[data-onb-prev]');
    if (prev) prev.disabled = index === 0;
    const next = overlay.querySelector('[data-onb-next]');
    if (next) next.textContent = index === ONBOARDING_STEPS.length - 1 ? '完成' : (step.primary || '下一步');
  }

  function start(stepIndex) {
    index = Number(stepIndex) || 0;
    if (index < 0 || index >= ONBOARDING_STEPS.length) index = 0;
    lastFocus = document.activeElement;
    overlay.hidden = false;
    renderStep();
    const next = overlay.querySelector('[data-onb-next]');
    if (next) next.focus();
  }

  function startJudge() {
    const list = judge.querySelector('#judgeList');
    list.innerHTML = judgeSteps().map((s) => `
      <div class="judge-step" data-judge-id="${s.id}">
        <div><b>${s.label}</b><div class="mono-label">${s.hint}</div></div>
        <button class="ghost-btn btn--sm" type="button" data-judge-go="${s.id}">去这里</button>
      </div>`).join('');
    judge.hidden = false;
    const first = judge.querySelector('[data-judge-go]');
    if (first) first.focus();
  }

  function closeJudge() { judge.hidden = true; }

  overlay.addEventListener('click', (e) => {
    if (e.target === overlay) { finish('skipped'); return; }
    if (e.target.closest('[data-onb-skip]')) { finish('skipped'); return; }
    if (e.target.closest('[data-onb-prev]')) { if (index > 0) { index -= 1; renderStep(); } return; }
    if (e.target.closest('[data-onb-next]')) {
      const step = ONBOARDING_STEPS[index];
      if (step && step.id === 'model' && typeof onOpenModelCenter === 'function') {
        // 只在用户点击“打开模型中心”时跳转，不自动配置/启动模型
        finish('done');
        onOpenModelCenter();
        return;
      }
      if (index >= ONBOARDING_STEPS.length - 1) { finish('done'); return; }
      index += 1;
      renderStep();
    }
  });

  judge.addEventListener('click', (e) => {
    if (e.target === judge || e.target.closest('[data-judge-close]')) { closeJudge(); return; }
    const go = e.target.closest('[data-judge-go]');
    if (!go) return;
    const id = go.dataset.judgeGo;
    closeJudge();
    if (id === 'bench') switchView('bench');
    else if (id === 'flow') switchView('flow');
    else if (id === 'health') switchView('health');
    else if (id === 'run') {
      switchView('flow');
      setTimeout(() => {
        const b = document.getElementById('runFlow');
        if (b && !b.disabled) b.focus();
        if (toast) toast('点击“运行链路”可看到确认框；点取消不会执行', 'ok');
      }, 250);
    }
  });

  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    if (!overlay.hidden) { finish('skipped'); e.preventDefault(); }
    else if (!judge.hidden) { closeJudge(); e.preventDefault(); }
  });

  return {
    start,
    startJudge,
    closeJudge,
    maybeShow() {
      if (shouldShowOnboarding(localStorage, location.search)) start(0);
    },
  };
}
