/* =========================================================================
   玉衡 · 固件实验台（fwlab）
   工业维修台 / 串口示波器。经典脚本，无框架、无 CDN。
   纯函数位于文件前部，可直接由 Node vm 加载测试；DOM 仅在 activate 后使用。
   ========================================================================= */
(function (global) {
  'use strict';

  var TERMINAL_STATES = {
    succeeded: true, failed: true, cancelled: true, canceled: true, timed_out: true,
  };
  var ACTIVE_STATES = {
    queued: true, preparing: true, running: true, verifying: true, collecting: true,
  };
  var STAGE_LABELS = {
    prepare: '预检中', image: '镜像校验中', images: '镜像校验中',
    start: '启动后端中', connect: '连接探针中', execute: '执行中', write: '写入中',
    verify: '读回校验中', collect: '收集证据中', logs: '收集日志中',
  };
  var MODE_LABELS = { visual: '可视化演练', simulate: '指令仿真', flash: '真实烧录' };

  function isObject(v) { return !!v && typeof v === 'object' && !Array.isArray(v); }
  function text(v, fallback) {
    if (v == null) return fallback == null ? '' : fallback;
    return String(v);
  }
  function escapeHtml(value) {
    return text(value).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
    });
  }
  function sanitizeLog(value) {
    // 保留换行与制表；去掉 CSI/OSC 和可能破坏终端显示的控制字符。
    return text(value)
      .replace(/\x1b(?:\[[0-?]*[ -\/]*[@-~]|\][^\x07]*(?:\x07|\x1b\\))/g, '')
      .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g, '');
  }
  function formatHash(value) {
    var raw = text(value).trim();
    if (!raw) return '—';
    if (raw.length <= 24) return raw;
    return raw.slice(0, 12) + '…' + raw.slice(-4);
  }
  function formatError(error) {
    if (!error) return '';
    var code = '', message = '';
    if (isObject(error)) {
      code = text(error.code || error.error_code);
      message = text(error.message || error.detail || error.reason);
    } else {
      message = text(error);
    }
    if (!message && error instanceof Error) message = error.message;
    var out = code ? code + ' · ' + message : message;
    out = out.replace(/\s+/g, ' ').trim();
    if (out.length > 1400) out = out.slice(0, 1400) + '…（完整错误已截断）';
    return out || '未知错误';
  }
  function textClass() { return 'fw-text-wrap'; }

  function g7Eligible(report) {
    if (!isObject(report)) return false;
    if (report.mode !== 'simulate') return false; // visual / flash 永远不能替代 G7 仿真。
    if (report.verdict !== 'pass' || report.executed !== true) return false;
    if (report.evidence_level !== 'instruction_simulation') return false;
    if (report.g7_eligible !== true || report.error != null) return false;
    if (Array.isArray(report.checks)) {
      if (!report.checks.length || report.checks.some(function (c) { return !c || c.pass !== true; })) return false;
    }
    if (isObject(report.markers) && Array.isArray(report.markers.missing) && report.markers.missing.length) return false;
    return true;
  }

  function evidenceLabel(report) {
    var none = { code: 'none', text: '尚无报告', tone: 'none', g7: false, flash: false, boot: false };
    if (!isObject(report)) return none;
    var verdict = text(report.verdict, 'unknown');
    var mode = text(report.mode);
    var real = isObject(report.real_flash) ? report.real_flash : {};
    var bootDoc = isObject(report.hardware_boot) ? report.hardware_boot : {};
    var flash = report.executed === true && real.write_pass === true && real.verify_pass === true;
    var boot = flash && bootDoc.pass === true;
    if (mode === 'visual') {
      return {
        code: 'visual', tone: 'visual', g7: false, flash: false, boot: false,
        text: '可视化演练 · 未执行目标指令 / 未操作硬件；不具备 G7 仿真资格',
      };
    }
    if (mode === 'simulate') {
      if (verdict === 'pass' && report.executed === true && report.evidence_level === 'instruction_simulation') {
        return {
          code: 'simulate_pass', tone: 'pass', g7: g7Eligible(report), flash: false, boot: false,
          text: '指令仿真通过 · 真实镜像在声明模型内执行；不代表外设、电气或实物正常',
        };
      }
      if (verdict === 'blocked') {
        return { code: 'simulate_blocked', tone: 'blocked', g7: false, flash: false, boot: false, text: '指令仿真阻断 · 缺少执行条件，未形成通过结论' };
      }
      if (verdict === 'fail') {
        return { code: 'simulate_fail', tone: 'bad', g7: false, flash: false, boot: false, text: '指令仿真失败 · 已尝试执行但验收未通过' };
      }
      if (verdict === 'cancelled' || verdict === 'timed_out') {
        return { code: 'simulate_stopped', tone: 'blocked', g7: false, flash: false, boot: false, text: '指令仿真已停止 / 超时 · 无通过结论' };
      }
      return { code: 'simulate_not_run', tone: 'blocked', g7: false, flash: false, boot: false, text: '指令仿真未运行或未通过 · 不代表实物状态' };
    }
    if (mode === 'flash') {
      if (boot) {
        return { code: 'hardware_boot', tone: 'pass', g7: false, flash: flash, boot: true, text: '有真实启动日志证据 · 不覆盖全部外设、供电、执行器或试飞' };
      }
      if (flash) {
        return { code: 'real_flash', tone: 'warn', g7: false, flash: true, boot: false, text: '真实写入与读回校验已通过 · 不证明启动；实物启动尚未验证' };
      }
      return { code: 'flash_not_run', tone: 'blocked', g7: false, flash: false, boot: false, text: '真实烧录未执行或未通过 · 写入、校验与实物启动均不能宣称成功' };
    }
    return none;
  }

  function flashBlockReason(input) {
    var v = isObject(input) ? input : {};
    if (!text(v.target)) return '请选择目标';
    if (!text(v.port).trim()) return '必须显式填写/选择 port，禁止自动选口';
    if (!text(v.probe).trim()) return '必须显式填写 probe（调试器类型或序列号）';
    if (v.physicalConfirm !== true) return '必须确认 physical_confirm=true（允许真实写入）';
    if (v.checked !== true) return '请先勾选“已核对电源与接线”';
    if (v.eraseAll === true && v.eraseSupported !== true) return '当前后端不支持 erase_all；请关闭独立危险开关后再执行';
    if (v.approved !== true) return '尚未完成一次性审批确认';
    return '';
  }

  function canStartFlash(input) { return !flashBlockReason(input); }

  function appendLog(log, chunk) {
    var current = isObject(log) ? log : { task_id: '', text: '', offset: 0, eof: false };
    if (!isObject(chunk)) return current;
    var taskId = text(chunk.task_id, current.task_id);
    if (current.task_id && taskId && current.task_id !== taskId) return current;
    var offset = Number(chunk.offset);
    var next = Number(chunk.next_offset);
    if (!Number.isFinite(offset)) offset = current.offset || 0;
    if (!Number.isFinite(next)) next = offset;
    var base = {
      task_id: taskId,
      text: text(current.text),
      offset: Number.isFinite(Number(current.offset)) ? Number(current.offset) : 0,
      eof: chunk.eof === true,
      size_bytes: Number(chunk.size_bytes) || 0,
      gap: false,
    };
    // 相同 offset、旧请求或重叠旧分片都不能再次追加。
    if (next <= base.offset) {
      base.eof = chunk.eof === true;
      return base;
    }
    if (offset < base.offset) return base;
    if (offset > base.offset) {
      // 日志被截断或本地 offset 丢失：明确标记缺口并从本次 chunk 继续，
      // 不重复旧内容，也不让后续轮询永久卡在同一个 offset。
      base.gap = true;
      base.offset = offset;
    }
    base.text += sanitizeLog(chunk.text);
    base.offset = next;
    if (base.text.length > 262144) {
      base.text = base.text.slice(-262144);
      base.truncated = true;
    }
    return base;
  }

  function isTerminal(state) { return !!TERMINAL_STATES[text(state)]; }

  function reduceTask(state, action) {
    var previous = isObject(state) ? state : { task: null, log: null };
    var next = {
      task: previous.task || null,
      log: previous.log || null,
      terminalHandled: !!previous.terminalHandled,
      lastError: previous.lastError || '',
    };
    if (!isObject(action)) return next;
    if (action.type === 'status') {
      var incoming = isObject(action.task) ? action.task : null;
      if (!incoming) return next;
      var old = next.task;
      var oldTerminal = old && isTerminal(old.state);
      if (oldTerminal && (!old.id || old.id === incoming.id)) {
        // 已观察到的终态是单调的；迟到的 running/succeeded 不得改写它。
        next.staleIgnored = true;
        return next;
      }
      if (old && old.id && incoming.id && old.id !== incoming.id) {
        next.log = null;
        next.terminalHandled = false;
      }
      next.task = incoming;
      if (!next.log || (incoming.id && next.log.task_id && next.log.task_id !== incoming.id)) {
        next.log = { task_id: text(incoming.id), text: '', offset: 0, eof: false, gap: false };
      }
      if (isTerminal(incoming.state)) next.terminalHandled = false;
      return next;
    }
    if (action.type === 'log') {
      next.log = appendLog(next.log, action.chunk);
      return next;
    }
    if (action.type === 'reset') {
      return { task: action.task || null, log: null, terminalHandled: false, lastError: '' };
    }
    if (action.type === 'error') {
      next.lastError = formatError(action.error);
      return next;
    }
    return next;
  }

  function progressLabel(task) {
    var t = isObject(task) ? task : {};
    var state = text(t.state, 'queued');
    var stage = STAGE_LABELS[text(t.stage)] || text(t.stage, '任务');
    var percent = null;
    if (typeof t.progress === 'number' && Number.isFinite(t.progress)) {
      percent = Math.max(0, Math.min(100, Math.round(t.progress)));
    }
    if (isTerminal(state)) {
      var verdict = text(t.verdict || state);
      return { percent: percent, text: '终态 · ' + verdict + (percent == null ? ' · 未提供百分比' : '') };
    }
    return { percent: percent, text: stage + (percent == null ? ' · 进行中' : ' · ' + percent + '%') };
  }

  function reduceConnection(state, action) {
    var prev = isObject(state) ? state : { offlineStreak: 0, showWarning: false, message: '' };
    if (action && action.ok) {
      return { offlineStreak: 0, showWarning: false, message: '' };
    }
    var streak = (Number(prev.offlineStreak) || 0) + 1;
    return {
      offlineStreak: streak,
      showWarning: streak >= 2,
      message: streak >= 2 ? '与内核连接中断，任务可能仍在运行；请稍后刷新，不要重复启动。' : '',
    };
  }

  var api = {
    escapeHtml: escapeHtml, esc: escapeHtml, sanitizeLog: sanitizeLog,
    formatHash: formatHash, formatError: formatError, textClass: textClass,
    g7Eligible: g7Eligible, evidenceLabel: evidenceLabel,
    canStartFlash: canStartFlash, flashBlockReason: flashBlockReason,
    appendLog: appendLog, reduceTask: reduceTask, isTerminal: isTerminal,
    progressLabel: progressLabel, reduceConnection: reduceConnection,
    MODE_LABELS: MODE_LABELS,
  };
  if (typeof document === 'undefined' || typeof window === 'undefined') {
    global.YuhengFirmwareUI = Object.freeze(api);
    return;
  }

  var bridge = null;
  var activated = false;
  var pollTimer = 0;
  var polling = false;
  var state = {
    targets: [],
    selectedId: '',
    work: '',
    scan: null,
    reportData: null,
    board: null,
    boardError: '',
    mode: 'simulate',
    taskState: { task: null, log: null, terminalHandled: false },
    connection: { offlineStreak: 0, showWarning: false, message: '' },
    followLog: true,
    wrapLog: true,
    selectedNet: '',
    busy: false,
    restoring: false,
    lastError: '',
  };

  function $(id) { return document.getElementById(id); }
  function rootEl() { return $('fwApp'); }
  function icon(name, cls) {
    return '<svg class="ico ' + (cls || 'ico--sm') + '" aria-hidden="true"><use href="#' + escapeHtml(name) + '"></use></svg>';
  }
  function targetById(id) {
    for (var i = 0; i < state.targets.length; i++) if (state.targets[i].id === id) return state.targets[i];
    return null;
  }
  function derivedWork(target) {
    var manifest = text(target && target.images_manifest).replace(/\\/g, '/');
    var marker = '/firmware/';
    var at = manifest.indexOf(marker);
    if (at > 0) {
      var prefix = manifest.slice(0, at);
      if (prefix.indexOf('work/') === 0) return prefix;
    }
    var work = text(target && target.work);
    return work;
  }
  function params(extra) {
    var t = targetById(state.selectedId);
    var p = {};
    if (state.selectedId) p.target = state.selectedId;
    var work = state.work || derivedWork(t);
    if (work) p.work = work;
    if (extra) Object.keys(extra).forEach(function (k) {
      if (extra[k] != null && extra[k] !== '') p[k] = extra[k];
    });
    return p;
  }
  function announce(message) {
    var live = $('fwLive');
    if (live) live.textContent = text(message);
  }
  function toast(message, kind) {
    if (bridge && bridge.toast) bridge.toast(message, kind);
  }
  function errorText(e) {
    if (e && e.code) return formatError({ code: e.code, message: e.message });
    return formatError(e);
  }
  function isMissingReport(e) {
    return e && (e.code === 'FW_INPUT_MISSING' || e.code === 'FW_REPORT_INVALID');
  }

  function shell() {
    var el = rootEl();
    if (!el || el.dataset.ready === '1') return;
    el.dataset.ready = '1';
    el.innerHTML =
      '<div class="fw-scroll">' +
        '<header class="fw-head">' +
          '<div class="fw-head__title"><span class="fw-kicker">FWLAB / BENCH 07</span><h2>固件实验台 <em>UART · SWD · EVIDENCE</em></h2><p>镜像、指令仿真、真实烧录与实物启动分别取证；演练不会冒充实物。</p></div>' +
          '<div class="fw-head__actions"><span class="fw-conn" id="fwConn" role="status"><i></i>等待内核</span><button class="ghost-btn ghost-btn--sm" id="fwRefresh" type="button">' + icon('i-refresh') + '刷新证据</button></div>' +
        '</header>' +
        '<div class="fw-offline" id="fwOffline" hidden role="alert"></div>' +
        '<div class="fw-grid">' +
          '<section class="fw-card fw-card--target" aria-labelledby="fwTargetTitle">' +
            '<div class="fw-card__head"><span class="fw-kicker">01 / TARGET & IMAGE</span><h3 id="fwTargetTitle">目标与镜像</h3></div>' +
            '<div class="fw-card__body">' +
              '<label class="fw-field"><span>目标板</span><select id="fwTarget" aria-label="固件目标"><option value="">正在读取 targets…</option></select></label>' +
              '<div id="fwTargetMeta" class="fw-meta"><p class="fw-empty">尚未读取目标。</p></div>' +
              '<div class="fw-hashgrid" id="fwHashes"></div>' +
              '<div class="fw-actions"><button class="ghost-btn btn--sm" id="fwPrepare" type="button">预检 / prepare</button><span class="fw-hint">仅显式点击才写 prepare.json；不会自动构建。</span></div>' +
              '<div class="fw-subhead"><span>硬件枚举</span><button class="ghost-btn ghost-btn--sm" id="fwScanBtn" type="button">' + icon('i-refresh') + '重新扫描</button></div>' +
              '<div id="fwScan" class="fw-scan" aria-live="polite"><p class="fw-empty">首次进入只枚举，不识别、不连接。</p></div>' +
            '</div>' +
          '</section>' +
          '<section class="fw-card fw-card--exec" aria-labelledby="fwExecTitle">' +
            '<div class="fw-card__head"><span class="fw-kicker">02 / HARDWARE & EXECUTE</span><h3 id="fwExecTitle">硬件与执行</h3></div>' +
            '<div class="fw-card__body">' +
              '<fieldset class="fw-modes"><legend>执行模式</legend>' +
                '<label class="fw-mode fw-mode--sim"><input type="radio" name="fwMode" value="simulate" checked><span class="fw-mode__body"><b>指令仿真</b><small>真实镜像在 QEMU / Renode 执行；不代表外设或实物。</small></span><i>SIM</i></label>' +
                '<label class="fw-mode fw-mode--visual"><input type="radio" name="fwMode" value="visual"><span class="fw-mode__body"><b>可视化演练</b><small>未执行目标指令、未操作硬件；所有进度均为演示。</small></span><i>演示</i></label>' +
                '<label class="fw-mode fw-mode--flash"><input type="radio" name="fwMode" value="flash"><span class="fw-mode__body"><b>真实烧录</b><small>真实写入与校验；不证明启动，更不证明飞行正常。</small></span><i>RISK</i></label>' +
              '</fieldset>' +
              '<div id="fwFlashFields" class="fw-flash" hidden>' +
                '<div class="fw-fieldrow"><label class="fw-field"><span>port（显式）</span><input id="fwPort" list="fwPorts" autocomplete="off" placeholder="COMx / 已选端口"><datalist id="fwPorts"></datalist></label>' +
                '<label class="fw-field"><span>probe（显式）</span><input id="fwProbe" autocomplete="off" placeholder="stlink / esp-probe / 序列号"></label></div>' +
                '<label class="fw-check"><input type="checkbox" id="fwPhysical"><span>确认 physical_confirm=true：允许对选定目标执行真实写入。</span></label>' +
                '<label class="fw-check"><input type="checkbox" id="fwWired"><span>已核对电源与接线，目标型号、电压、SWD/UART 与端口无误。</span></label>' +
                '<label class="fw-check fw-check--danger"><input type="checkbox" id="fwErase"><span>erase_all 全片擦除（独立危险开关，默认关闭）</span></label>' +
                '<p class="fw-warning" id="fwEraseNote">当前 OpenOCD / esptool 后端均未实现 erase_all；开启后会阻止执行，不会假称已擦除。</p>' +
                '<button class="ghost-btn ghost-btn--sm" id="fwIdentify" type="button">识别芯片（需确认，可能复位）</button>' +
              '</div>' +
              '<div class="fw-runbox">' +
                '<button class="fw-run" id="fwRun" type="button">' + icon('i-terminal') + '<span>启动指令仿真</span></button>' +
                '<button class="ghost-btn ghost-btn--sm" id="fwCancel" type="button" hidden>取消任务</button>' +
              '</div>' +
              '<div class="fw-progress" id="fwProgress"><div class="fw-progress__track"><i id="fwProgressBar"></i></div><div class="fw-progress__label" id="fwProgressText">尚未运行</div></div>' +
              '<div class="fw-visual" id="fwVisual" hidden aria-hidden="true"><span></span><b>流程示意动画 · 非真实进度</b></div>' +
              '<p class="fw-error" id="fwActionError" hidden role="alert"></p>' +
            '</div>' +
          '</section>' +
          '<section class="fw-card fw-card--evidence" aria-labelledby="fwEvidenceTitle">' +
            '<div class="fw-card__head"><span class="fw-kicker">03 / EVIDENCE & LOG</span><h3 id="fwEvidenceTitle">证据与日志</h3></div>' +
            '<div class="fw-card__body">' +
              '<div id="fwEvidence" class="fw-evidence"><p class="fw-empty">选择目标后读取 latest 完整报告；不会自动 prepare。</p></div>' +
              '<div class="fw-boardblock"><div class="fw-subhead"><span>真实板级坐标 / 接线表</span><small>U1 · J7 · J8</small></div><div id="fwBoard" class="fw-board"><p class="fw-empty">正在读取板级数据…</p></div><div id="fwWiring" class="fw-wiring"></div></div>' +
              '<div class="fw-loghead"><span class="fw-kicker">TASK LOG / BYTE OFFSET</span><div class="fw-logtools"><button class="ghost-btn ghost-btn--sm" id="fwFollow" type="button" aria-pressed="true">暂停滚动</button><button class="ghost-btn ghost-btn--sm" id="fwWrap" type="button" aria-pressed="true">横向滚动</button></div></div>' +
              '<pre class="fw-log" id="fwLog" tabindex="0" aria-label="任务日志"><span class="fw-log__empty">尚无任务日志。刷新页面后会恢复最近任务，但不会重复启动。</span></pre>' +
            '</div>' +
          '</section>' +
        '</div>' +
        '<footer class="fw-foot">只读扫描不连接芯片 · identify / prepare / run / cancel 均走现有审批 · 无自动 build / 无自动 erase_all</footer>' +
      '</div>' +
      '<div class="sr-only" id="fwLive" aria-live="polite" aria-atomic="true"></div>';
    bind();
  }

  function bind() {
    $('fwTarget').addEventListener('change', function (e) {
      state.selectedId = e.target.value;
      var t = targetById(state.selectedId);
      state.work = derivedWork(t);
      state.reportData = null;
      state.board = null;
      state.selectedNet = '';
      state.taskState = { task: null, log: null, terminalHandled: false };
      renderAll();
      loadTargetContext(true);
    });
    document.querySelectorAll('input[name="fwMode"]').forEach(function (input) {
      input.addEventListener('change', function () {
        state.mode = input.value;
        renderMode();
      });
    });
    $('fwScan').addEventListener('click', function (e) {
      var b = e.target.closest('[data-fw-port]');
      if (!b) return;
      $('fwPort').value = b.dataset.fwPort || '';
      toast('已填入 port；仍需显式填写 probe、勾选确认并二次批准', 'warn');
    });
    ['fwPort', 'fwProbe'].forEach(function (id) {
      $(id).addEventListener('input', renderMode);
    });
    ['fwPhysical', 'fwWired', 'fwErase'].forEach(function (id) {
      $(id).addEventListener('change', renderMode);
    });
    $('fwFollow').addEventListener('click', function () {
      state.followLog = !state.followLog;
      renderLog();
    });
    $('fwWrap').addEventListener('click', function () {
      state.wrapLog = !state.wrapLog;
      renderLog();
    });
    $('fwRefresh').addEventListener('click', function () { refreshAll(true); });
    $('fwScanBtn').addEventListener('click', loadScan);
    $('fwPrepare').addEventListener('click', prepare);
    $('fwIdentify').addEventListener('click', identify);
    $('fwRun').addEventListener('click', run);
    $('fwCancel').addEventListener('click', cancelTask);
    $('fwBoard').addEventListener('click', boardActivate);
    $('fwBoard').addEventListener('keydown', function (e) {
      if (e.key !== 'Enter' && e.key !== ' ') return;
      boardActivate(e);
    });
    $('fwWiring').addEventListener('click', function (e) {
      var b = e.target.closest('[data-fw-net]');
      if (!b) return;
      selectNet(b.dataset.fwNet || '');
    });
  }

  function renderTargets() {
    var sel = $('fwTarget');
    if (!sel) return;
    if (!state.targets.length) {
      sel.innerHTML = '<option value="">未发现 target / 内核离线</option>';
      return;
    }
    sel.innerHTML = state.targets.map(function (t) {
      return '<option value="' + escapeHtml(t.id) + '">' + escapeHtml(t.label || t.id) + '</option>';
    }).join('');
    sel.value = state.selectedId;
    var t = targetById(state.selectedId);
    $('fwTargetMeta').innerHTML = t ? (
      '<dl class="fw-kv"><div><dt>角色</dt><dd>' + escapeHtml(t.role === 'required' ? 'G7 必需' : 'bring-up') + '</dd></div>' +
      '<div><dt>MCU</dt><dd>' + escapeHtml(t.mcu || '—') + '</dd></div>' +
      '<div><dt>仿真后端</dt><dd>' + escapeHtml(t.backend || '—') + '</dd></div>' +
      '<div><dt>work</dt><dd class="' + textClass(state.work) + '">' + escapeHtml(state.work || '未从清单路径发现') + '</dd></div></dl>'
    ) : '<p class="fw-empty">没有可用目标。</p>';
  }

  function renderHashes() {
    var box = $('fwHashes');
    if (!box) return;
    var report = state.reportData && state.reportData.report;
    var image = report && isObject(report.image) ? report.image : {};
    var rows = [
      ['image_set', image.image_set_sha256, '当前报告镜像集'],
      ['source_set', image.source_set_sha256, '当前报告源码集'],
      ['manifest', image.manifest_sha256, '镜像清单文件'],
    ];
    box.innerHTML = rows.map(function (r) {
      return '<div class="fw-hash" title="' + escapeHtml(r[1] || '') + '"><span>' + r[0] + '</span><b class="' + textClass(r[1]) + '">' + escapeHtml(formatHash(r[1])) + '</b><small>' + r[2] + '</small></div>';
    }).join('');
  }

  function renderScan() {
    var box = $('fwScan');
    if (!box) return;
    if (!state.scan) {
      box.innerHTML = '<p class="fw-empty">扫描未完成；不会猜测端口。</p>';
      return;
    }
    var candidates = Array.isArray(state.scan.candidates) ? state.scan.candidates : [];
    var warnings = Array.isArray(state.scan.warnings) ? state.scan.warnings : [];
    var html = candidates.length ? candidates.map(function (c, i) {
      var port = c.port || c.device || '';
      var probe = c.probe || c.kind || '';
      return '<div class="fw-device"><div><b>' + escapeHtml(port || probe || ('候选 ' + (i + 1))) + '</b><span>' + escapeHtml(c.description || c.kind || '未知设备') + '</span></div>' +
        '<small>' + escapeHtml([c.vid, c.pid, c.probe, c.confidence].filter(Boolean).join(' · ') || '无 VID/PID') + '</small>' +
        (port ? '<button class="ghost-btn ghost-btn--sm" type="button" data-fw-port="' + escapeHtml(port) + '">选用 port</button>' : '') + '</div>';
    }).join('') : '<p class="fw-empty">未枚举到 COM / USB / 调试器候选；这不代表以后没有硬件。</p>';
    if (warnings.length) html += '<p class="fw-inline-warning ' + textClass(warnings.join(' ')) + '">' + escapeHtml(warnings.join('；')) + '</p>';
    box.innerHTML = html;
  }

  function renderMode() {
    document.querySelectorAll('input[name="fwMode"]').forEach(function (input) {
      input.closest('.fw-mode').classList.toggle('is-on', input.value === state.mode);
    });
    var flash = state.mode === 'flash';
    $('fwFlashFields').hidden = !flash;
    var run = $('fwRun');
    var label = { visual: '启动可视化演练', simulate: '启动指令仿真', flash: '检查并请求真实烧录' }[state.mode];
    run.querySelector('span').textContent = label;
    run.classList.toggle('is-flash', flash);
    var erase = $('fwErase');
    var reason = flashBlockReason({
      target: state.selectedId, port: $('fwPort').value, probe: $('fwProbe').value,
      physicalConfirm: $('fwPhysical').checked, checked: $('fwWired').checked,
      eraseAll: erase.checked, eraseSupported: false, approved: true,
    });
    run.disabled = state.busy || (flash && !!reason);
    run.title = flash ? reason : '';
    $('fwEraseNote').classList.toggle('is-bad', erase.checked);
    $('fwEraseNote').textContent = erase.checked
      ? '后端明确不支持 erase_all：本次已阻止，未执行擦除或写入。请关闭此开关。'
      : '当前 OpenOCD / esptool 后端均未实现 erase_all；开启后会阻止执行，不会假称已擦除。';
    $('fwCancel').hidden = !(state.taskState.task && ACTIVE_STATES[state.taskState.task.state]);
    $('fwCancel').disabled = state.busy;
  }

  function renderProgress() {
    var task = state.taskState.task;
    var p = progressLabel(task || { state: 'idle' });
    var bar = $('fwProgressBar');
    bar.style.width = p.percent == null ? '0%' : p.percent + '%';
    $('fwProgressText').textContent = task
      ? (text(task.id, '—') + ' · ' + p.text + (task.cancel_requested ? ' · 取消请求已写入' : ''))
      : '尚未运行；不自动估算百分比';
    var visual = $('fwVisual');
    var showVisual = !!task && (task.mode || state.mode) === 'visual' && !isTerminal(task.state);
    visual.hidden = !showVisual;
    renderMode();
  }

  function renderLog() {
    var pre = $('fwLog');
    if (!pre) return;
    var log = state.taskState.log;
    pre.classList.toggle('is-nowrap', !state.wrapLog);
    var follow = $('fwFollow');
    follow.textContent = state.followLog ? '暂停滚动' : '继续滚动';
    follow.setAttribute('aria-pressed', state.followLog ? 'true' : 'false');
    $('fwWrap').textContent = state.wrapLog ? '横向滚动' : '自动换行';
    $('fwWrap').setAttribute('aria-pressed', state.wrapLog ? 'false' : 'true');
    if (!log || !log.text) {
      pre.innerHTML = '<span class="fw-log__empty">' + escapeHtml(log && log.offset ? '等待新日志… offset=' + log.offset : '尚无任务日志。刷新页面后会恢复最近任务，但不会重复启动。') + '</span>';
      return;
    }
    // 使用 textContent 文本节点，而不是把日志拼进 innerHTML。
    pre.textContent = log.text;
    if (state.followLog) pre.scrollTop = pre.scrollHeight;
  }

  function renderEvidence() {
    var box = $('fwEvidence');
    if (!box) return;
    var data = state.reportData;
    if (!data) {
      box.innerHTML = '<p class="fw-empty">' + escapeHtml(state.lastError || '暂无最新报告。未运行、未烧录与未验证启动必须保持明确，不能用演练替代。') + '</p>';
      return;
    }
    var r = data.report || {};
    var label = evidenceLabel(r);
    var latest = isObject(data.latest_summary) ? data.latest_summary : null;
    var hashMismatch = latest && latest.report_sha256 && data.report_sha256 && latest.report_sha256 !== data.report_sha256;
    var g7 = g7Eligible(r) && !hashMismatch;
    var err = r.error ? formatError(r.error) : '';
    var checks = Array.isArray(r.checks) ? r.checks.slice(0, 12) : [];
    var markers = isObject(r.markers) ? r.markers : {};
    var scope = isObject(r.scope) ? r.scope : {};
    var notCovered = Array.isArray(scope.not_covered) ? scope.not_covered : [];
    var real = isObject(r.real_flash) ? r.real_flash : {};
    var boot = isObject(r.hardware_boot) ? r.hardware_boot : {};
    var html = '<div class="fw-verdict fw-tone--' + escapeHtml(label.tone) + '"><span class="fw-verdict__lamp"></span><div><b>' + escapeHtml(label.text) + '</b><small>' + escapeHtml([r.mode, r.verdict, r.evidence_level].filter(Boolean).join(' / ') || '报告字段缺失') + '</small></div><span class="fw-g7 ' + (g7 ? 'is-ok' : '') + '">' + (g7 ? '报告级 G7 条件；源码需另行复验' : '非当前 G7 合格') + '</span></div>';
    if (hashMismatch) html += '<p class="fw-warning is-bad">latest 摘要的 report_sha256 与本次回读不一致；不得据此认定通过。</p>';
    html += '<dl class="fw-kv"><div><dt>target</dt><dd>' + escapeHtml((r.target && r.target.id) || state.selectedId || '—') + '</dd></div>' +
      '<div><dt>generated_at</dt><dd class="' + textClass(r.generated_at) + '">' + escapeHtml(r.generated_at || '—') + '</dd></div>' +
      '<div><dt>report</dt><dd class="' + textClass(data.report_path) + '">' + escapeHtml(data.report_path || '—') + '</dd></div>' +
      '<div><dt>report sha256</dt><dd title="' + escapeHtml(data.report_sha256 || '') + '">' + escapeHtml(formatHash(data.report_sha256)) + '</dd></div></dl>';
    if (err) html += '<details class="fw-errorbox" open><summary>错误码与信息</summary><pre class="' + textClass(err) + '">' + escapeHtml(err) + '</pre></details>';
    if (checks.length) {
      html += '<ul class="fw-checks">' + checks.map(function (c) {
        return '<li class="' + (c.pass === true ? 'is-pass' : 'is-fail') + '"><span>' + (c.pass === true ? 'PASS' : 'FAIL') + '</span><div><b>' + escapeHtml(c.name || c.id || '检查') + '</b><small class="' + textClass(c.detail) + '">' + escapeHtml(c.detail || '') + '</small></div></li>';
      }).join('') + '</ul>';
    }
    if (isObject(markers) && (Array.isArray(markers.expected) || Array.isArray(markers.missing))) {
      html += '<div class="fw-markers"><span>UART 标记</span><p>缺失：' + escapeHtml((markers.missing || []).join(', ') || '无') + '</p></div>';
    }
    html += '<div class="fw-scope"><span>未覆盖 / 不能推断</span><p>' + escapeHtml(notCovered.join(' · ') || '报告未列出未覆盖项；不得外推。') + '</p>' +
      '<p>physical_flash=' + escapeHtml(scope.physical_flash === true || label.flash ? 'true' : 'false') + ' · physical_power_on=' + escapeHtml(scope.physical_power_on === true || label.boot ? 'true' : 'false') + '</p>';
    if (r.mode === 'flash') {
      html += '<p>write_pass=' + escapeHtml(real.write_pass === true) + ' · verify_pass=' + escapeHtml(real.verify_pass === true) + ' · reset_pass=' + escapeHtml(real.reset_pass === true) + '</p>';
      html += '<p>hardware_boot.pass=' + escapeHtml(boot.pass === true) + (boot.reason ? ' · ' + escapeHtml(boot.reason) : '') + '</p>';
    }
    html += '</div>';
    box.innerHTML = html;
  }

  function boardData() {
    if (state.board && isObject(state.board.board)) return state.board.board;
    if (state.board && isObject(state.board.board_result) && isObject(state.board.board_result.board)) return state.board.board_result.board;
    var r = state.reportData && state.reportData.report;
    if (r && isObject(r.pcb) && isObject(r.pcb.board)) return r.pcb.board;
    return null;
  }

  function netRows() {
    var source = state.board || {};
    var rows = [];
    ['swd', 'uart'].forEach(function (kind) {
      var group = source[kind];
      if (!group || !isObject(group.nets)) return;
      Object.keys(group.nets).forEach(function (net) {
        var p = group.nets[net] || {};
        rows.push({ kind: kind.toUpperCase(), net: net, ref: p.ref || '', pin: p.pin || p.num || '', name: p.name || '', pass: group.pass });
      });
    });
    if (!rows.length) {
      var b = boardData();
      var pads = b && Array.isArray(b.pads) ? b.pads : [];
      pads.filter(function (p) { return p && ['U1', 'J7', 'J8'].indexOf(p.ref) >= 0 && p.net; })
        .forEach(function (p) { rows.push({ kind: 'PAD', net: p.net, ref: p.ref, pin: p.pin || p.num || '', name: p.name || '', pass: null }); });
    }
    var seen = {};
    return rows.filter(function (r) {
      var key = r.kind + '|' + r.net + '|' + r.ref + '|' + r.pin;
      if (seen[key]) return false;
      seen[key] = true;
      return true;
    });
  }

  function renderBoard() {
    var box = $('fwBoard');
    if (!box) return;
    var b = boardData();
    var mm = b && Array.isArray(b.board_mm) ? b.board_mm : null;
    var pads = b && Array.isArray(b.pads) ? b.pads : [];
    if (!mm || !Number.isFinite(Number(mm[0])) || !Number.isFinite(Number(mm[1]))) {
      box.innerHTML = '<p class="fw-empty">未提供真实 board_mm / 坐标，只显示网络表；不虚构 PCB 位置。</p>';
    } else {
      var w = Number(mm[0]), h = Number(mm[1]);
      var drawable = pads.filter(function (p) {
        return p && ['U1', 'J7', 'J8'].indexOf(p.ref) >= 0 && p.net &&
          Number.isFinite(Number(p.x)) && Number.isFinite(Number(p.y));
      });
      if (!drawable.length) {
        box.innerHTML = '<p class="fw-empty">board_mm=' + escapeHtml(w) + '×' + escapeHtml(h) + ' mm，但 U1/J7/J8 缺少真实焊盘坐标；只显示网络表。</p>';
      } else {
        var shapes = drawable.map(function (p, i) {
          var pw = Number(p.w) > 0 ? Number(p.w) : 0.45;
          var ph = Number(p.h) > 0 ? Number(p.h) : 0.45;
          var net = text(p.net);
          var x = Number(p.x) - pw / 2, y = Number(p.y) - ph / 2;
          var selected = state.selectedNet === net ? ' is-selected' : '';
          return '<rect class="fw-pad' + selected + '" data-fw-net="' + escapeHtml(net) + '" tabindex="0" role="button" aria-label="' + escapeHtml(p.ref + '.' + (p.pin || p.num || '') + ' ' + net) + '" x="' + x.toFixed(3) + '" y="' + y.toFixed(3) + '" width="' + pw.toFixed(3) + '" height="' + ph.toFixed(3) + '" rx=".12"><title>' + escapeHtml(p.ref + '.' + (p.pin || p.num || '') + ' · ' + (p.name || '') + ' · ' + net) + '</title></rect>';
        }).join('');
        box.innerHTML = '<svg class="fw-boardsvg" viewBox="0 0 ' + w + ' ' + h + '" role="group" aria-label="真实 PCB 焊盘示意图，单位毫米">' +
          '<defs><pattern id="fwGrid" width="5" height="5" patternUnits="userSpaceOnUse"><path d="M 5 0 L 0 0 0 5" fill="none" stroke="rgba(89,215,232,.09)" stroke-width=".12"/></pattern></defs>' +
          '<rect class="fw-boardoutline" x=".3" y=".3" width="' + (w - .6) + '" height="' + (h - .6) + '" rx="1.2"></rect>' +
          '<rect x=".3" y=".3" width="' + (w - .6) + '" height="' + (h - .6) + '" rx="1.2" fill="url(#fwGrid)" pointer-events="none"></rect>' +
          '<text x="1.4" y="3.1" class="fw-svglabel">' + w + '×' + h + ' mm / TOP</text>' + shapes + '</svg>' +
          '<p class="fw-boardnote">仅绘制有真实 x/y 的 U1/J7/J8 网络焊盘；点击焊盘或网络行高亮。封装脚号未核对时，不得据此放行烧录。</p>';
      }
    }
    var rows = netRows();
    var wiring = $('fwWiring');
    wiring.innerHTML = rows.length ? '<div class="fw-nettable" role="group" aria-label="SWD/UART 接线表，选择网络高亮焊盘">' +
      '<div class="fw-netrow fw-nethead" aria-hidden="true"><span>接口</span><span>网络</span><span>器件 / 脚</span><span>状态</span></div>' +
      rows.map(function (r) {
        return '<button type="button" class="fw-netrow' + (state.selectedNet === r.net ? ' is-selected' : '') + '" data-fw-net="' + escapeHtml(r.net) + '" aria-pressed="' + (state.selectedNet === r.net) + '"><span>' + escapeHtml(r.kind) + '</span><b class="' + textClass(r.net) + '">' + escapeHtml(r.net) + '</b><span class="' + textClass(r.ref + '.' + r.pin + ' ' + r.name) + '">' + escapeHtml(r.ref + '.' + r.pin + ' ' + r.name) + '</span><span>' + (r.pass === false ? 'FAIL' : r.pass === true ? 'OK' : 'PAD') + '</span></button>';
      }).join('') + '</div>' : '<p class="fw-empty">没有可显示的 SWD/UART 网络；未提供坐标时不猜接线。</p>';
  }

  function selectNet(net) {
    state.selectedNet = state.selectedNet === net ? '' : net;
    renderBoard();
    if (state.selectedNet) {
      var buttons = document.querySelectorAll('#fwWiring [data-fw-net]');
      for (var i = 0; i < buttons.length; i++) {
        if (buttons[i].dataset.fwNet === state.selectedNet) {
          buttons[i].focus({ preventScroll: true });
          break;
        }
      }
    }
  }
  function boardActivate(e) {
    var t = e.target.closest && e.target.closest('[data-fw-net]');
    if (!t) return;
    if (e.type === 'keydown') e.preventDefault();
    selectNet(t.dataset.fwNet || '');
  }

  function renderAll() {
    if (!rootEl() || !rootEl().dataset.ready) return;
    renderTargets();
    renderScan();
    renderHashes();
    renderEvidence();
    renderBoard();
    renderProgress();
    renderLog();
    renderConnection();
    var err = $('fwActionError');
    if (state.lastError) {
      err.hidden = false;
      err.textContent = state.lastError;
    } else err.hidden = true;
  }

  function renderConnection() {
    var c = state.connection;
    var el = $('fwConn');
    el.classList.toggle('is-bad', c.offlineStreak > 0);
    el.classList.toggle('is-ok', c.offlineStreak === 0 && state.targets.length > 0);
    el.lastChild.textContent = c.offlineStreak > 0 ? (c.showWarning ? '连接中断' : '重试连接') : '只读通道就绪';
    var banner = $('fwOffline');
    banner.hidden = !c.showWarning;
    banner.textContent = c.message;
  }

  function setBusy(busy) {
    state.busy = !!busy;
    renderMode();
  }

  async function loadScan() {
    try {
      var data = await bridge.tool('fwlab.scan', {});
      state.scan = data || {};
      state.connection = { offlineStreak: 0, showWarning: false, message: '' };
    } catch (e) {
      state.scan = { candidates: [], warnings: [errorText(e)] };
      toast('硬件扫描失败：' + errorText(e), 'bad');
    }
    renderScan();
    renderConnection();
  }

  function applyReport(data) {
    state.reportData = data || null;
    if (data && data.report) state.lastError = '';
    renderHashes();
    renderEvidence();
    renderBoard();
  }

  async function loadReport() {
    if (!state.selectedId) return;
    try {
      var data = await bridge.tool('fwlab.report', params());
      applyReport(data);
      return data;
    } catch (e) {
      state.reportData = null;
      if (isMissingReport(e)) state.lastError = '该 target 暂无有效 latest 报告（' + errorText(e) + '）。可先做只读预检；运行失败/阻断也会留下真实报告。';
      else state.lastError = '读取报告失败：' + errorText(e);
      applyReport(null);
      return null;
    }
  }

  async function loadBoard() {
    if (!state.selectedId) return;
    try {
      var data = await bridge.tool('fwlab.board', params());
      state.board = data || {};
      state.boardError = '';
    } catch (e) {
      state.board = null;
      state.boardError = errorText(e);
    }
    renderBoard();
  }

  async function restoreTask() {
    if (!state.selectedId || state.restoring) return;
    state.restoring = true;
    try {
      var task = await bridge.tool('fwlab.status', params({ target: state.selectedId }));
      if (task && task.id) {
        state.taskState = reduceTask(state.taskState, { type: 'status', task: task });
        state.connection = { offlineStreak: 0, showWarning: false, message: '' };
        renderProgress();
        if (!isTerminal(task.state)) schedulePoll(0);
      }
    } catch (e) {
      // 没有历史任务是正常空态；其他错误留给报告/连接提示，不重复启动。
      if (e && e.code !== 'FW_INPUT_MISSING') state.lastError = '恢复最近任务失败：' + errorText(e);
    } finally {
      state.restoring = false;
    }
  }

  async function loadTargetContext(restore) {
    renderHashes();
    await Promise.all([loadReport(), loadBoard()]);
    if (restore) await restoreTask();
    renderAll();
  }

  async function refreshTargets(selectPreferred) {
    var data = await bridge.tool('fwlab.targets', {});
    state.targets = (data && Array.isArray(data.targets)) ? data.targets : [];
    if (!targetById(state.selectedId)) {
      var required = state.targets.filter(function (t) { return t.role === 'required'; })[0];
      state.selectedId = (required || state.targets[0] || {}).id || '';
      state.work = derivedWork(targetById(state.selectedId));
    }
    renderTargets();
    if (selectPreferred !== false) await loadTargetContext(true);
  }

  async function refreshAll(showToast) {
    if (!bridge) return;
    setBusy(true);
    try {
      await Promise.all([loadScan(), refreshTargets(true)]);
      state.connection = { offlineStreak: 0, showWarning: false, message: '' };
      if (showToast) toast('已重新读取硬件、targets 与最新报告');
    } catch (e) {
      state.lastError = '刷新失败：' + errorText(e);
      toast(state.lastError, 'bad');
      renderAll();
    } finally {
      setBusy(false);
      renderConnection();
    }
  }

  async function prepare() {
    if (!state.selectedId || state.busy) return;
    var ok = await bridge.confirm({
      title: '执行只读校验并写 prepare.json？',
      desc: '将校验网表、源码集、已有镜像清单和实际哈希；只写该 work 下 firmware/fwlab/prepare.json，不构建、不烧录。',
      detail: JSON.stringify(params(), null, 2), okText: '预检并写入', danger: false,
    });
    if (!ok) return;
    setBusy(true);
    try {
      var data = await bridge.post('/fwlab/prepare', params());
      state.lastError = '';
      toast('prepare 已写入；镜像仍需与当前源码匹配', 'ok');
      if (data && data.ready === false) state.lastError = 'prepare 未就绪：' + formatError(data.error);
      await loadReport();
    } catch (e) {
      state.lastError = 'prepare 失败：' + errorText(e);
      toast(state.lastError, 'bad');
    } finally {
      setBusy(false);
      renderAll();
    }
  }

  function hardwareParams() {
    return params({
      port: $('fwPort').value.trim(),
      probe: $('fwProbe').value.trim(),
    });
  }

  async function identify() {
    if (!state.selectedId || state.busy) return;
    var hp = hardwareParams();
    if (!hp.port && !hp.probe) { toast('识别前请显式填写 port 或 probe', 'bad'); return; }
    var ok = await bridge.confirm({
      title: '连接并识别芯片？',
      desc: 'identify 可能复位目标，但不会写 Flash。只连接你明确填写的 port/probe。',
      detail: JSON.stringify(hp, null, 2), okText: '识别芯片', danger: true,
    });
    if (!ok) return;
    setBusy(true);
    try {
      var data = await bridge.post('/fwlab/identify', hp);
      state.lastError = '';
      toast('识别完成；请核对返回的芯片与 target，不等于允许烧录', 'ok');
      state.scan = state.scan || { candidates: [], warnings: [] };
      state.scan.identification = data;
    } catch (e) {
      state.lastError = 'identify 失败：' + errorText(e);
      toast(state.lastError, 'bad');
    } finally {
      setBusy(false);
      renderAll();
    }
  }

  async function run() {
    if (!state.selectedId || state.busy) return;
    var mode = state.mode;
    var base = params({ mode: mode, wait: false });
    if (mode === 'flash') {
      var input = {
        target: state.selectedId,
        port: $('fwPort').value, probe: $('fwProbe').value,
        physicalConfirm: $('fwPhysical').checked, checked: $('fwWired').checked,
        eraseAll: $('fwErase').checked, eraseSupported: false, approved: false,
      };
      var reason = flashBlockReason(Object.assign({}, input, { approved: true }));
      if (reason) { toast(reason, 'bad'); return; }
      base.port = input.port.trim();
      base.probe = input.probe.trim();
      base.physical_confirm = true;
      base.erase_all = false;
      var approved = await bridge.confirm({
        title: '真实烧录 · 一次性审批确认',
        desc: '将对已选目标执行真实写入与读回校验。成功只证明写入/校验，不证明启动、外设或飞行正常。此操作需要一次性审批，禁止自动规则。',
        detail: JSON.stringify(base, null, 2), okText: '批准真实写入', danger: true,
      });
      input.approved = !!approved;
      if (!canStartFlash(input)) {
        if (approved) toast(flashBlockReason(input), 'bad');
        return;
      }
    } else {
      var label = mode === 'visual' ? '可视化演练' : '真实指令仿真';
      var ok = await bridge.confirm({
        title: '启动' + label + '任务？',
        desc: mode === 'visual'
          ? '只执行明确标注的演示流程，不运行目标指令、不操作硬件，也不产生 G7 通过资格。'
          : '执行已有镜像与 target 绑定的仿真器；不会自动 prepare 或 build。缺清单/工具时会如实阻断。',
        detail: JSON.stringify(base, null, 2), okText: '启动任务', danger: mode !== 'visual',
      });
      if (!ok) return;
    }
    setBusy(true);
    state.lastError = '';
    try {
      var started = await bridge.post('/fwlab/run', base);
      if (!started || !started.id && !started.task_id) throw new Error('后端未返回 task id，不能假定任务已启动');
      var id = started.id || started.task_id;
      state.taskState = reduceTask(undefined, { type: 'reset', task: Object.assign({}, started, { id: id }) });
      state.followLog = true;
      announce('任务已启动：' + id);
      renderAll();
      schedulePoll(0);
    } catch (e) {
      state.lastError = '启动失败：' + errorText(e) + '。不会自动 build 或退化为 visual。';
      toast(state.lastError, 'bad');
    } finally {
      setBusy(false);
      renderAll();
    }
  }

  async function cancelTask() {
    var task = state.taskState.task;
    if (!task || !task.id || state.busy) return;
    var p = { task_id: task.id };
    var work = state.work || derivedWork(targetById(state.selectedId));
    if (work) p.work = work;
    var ok = await bridge.confirm({
      title: '请求取消当前任务？',
      desc: '先写 cancel_requested；超时后仅终止本任务保存的进程树。取消不是通过，也不会把断连当成失败。',
      detail: JSON.stringify(p, null, 2), okText: '取消任务', danger: true,
    });
    if (!ok) return;
    setBusy(true);
    try {
      await bridge.post('/fwlab/cancel', p);
      toast('取消请求已写入，等待任务进入终态', 'warn');
      schedulePoll(0);
    } catch (e) {
      toast('取消请求失败：' + errorText(e), 'bad');
    } finally {
      setBusy(false);
    }
  }

  function schedulePoll(delay) {
    if (pollTimer) clearTimeout(pollTimer);
    pollTimer = setTimeout(pollOnce, delay == null ? 800 : delay);
  }

  async function pollOnce() {
    pollTimer = 0;
    if (polling) return;
    var task = state.taskState.task;
    if (!task || !task.id) return;
    if (isTerminal(task.state)) {
      await pollLog(task.id);
      await finishTerminal();
      return;
    }
    polling = true;
    var hadNetworkError = false;
    try {
      var status = await bridge.tool('fwlab.status', params({ task_id: task.id }));
      state.taskState = reduceTask(state.taskState, { type: 'status', task: status });
      if (status && status.id && status.state && isTerminal(status.state)) {
        // 再读一次日志；下一轮进入终态收尾。
        await pollLog(status.id);
      } else {
        await pollLog(task.id);
      }
      state.connection = reduceConnection(state.connection, { ok: true });
    } catch (e) {
      hadNetworkError = !e || !e.code || e.code === 'FW_BACKEND_UNAVAILABLE' || e.code === 'FW_BACKEND_ERROR' || e.name === 'TypeError';
      if (hadNetworkError) {
        state.connection = reduceConnection(state.connection, { ok: false });
      } else {
        state.lastError = '轮询状态失败：' + errorText(e);
      }
    } finally {
      polling = false;
      renderProgress();
      renderLog();
      renderConnection();
      var current = state.taskState.task;
      if (current && current.id && !isTerminal(current.state)) schedulePoll(800);
      else if (current && isTerminal(current.state)) schedulePoll(0);
    }
  }

  async function pollLog(taskId) {
    var log = state.taskState.log || { offset: 0 };
    try {
      var logParams = { task_id: taskId, offset: log.offset || 0, limit: 65536 };
      var work = state.work || derivedWork(targetById(state.selectedId));
      if (work) logParams.work = work;
      var chunk = await bridge.tool('fwlab.log', logParams);
      state.taskState = reduceTask(state.taskState, { type: 'log', chunk: chunk });
    } catch (e) {
      // 状态仍可单独推进；日志暂时失败不伪造空日志或终态。
      state.taskState.lastError = formatError(e);
    }
  }

  async function finishTerminal() {
    var current = state.taskState.task;
    if (!current || state.taskState.terminalHandled) return;
    state.taskState.terminalHandled = true;
    announce('任务进入终态：' + text(current.state) + ' ' + text(current.verdict));
    try {
      await Promise.all([loadReport(), refreshTargets(false)]);
    } catch (e) {
      state.lastError = '终态刷新报告失败：' + errorText(e);
    }
    renderAll();
  }

  async function activate() {
    if (!bridge) bridge = global.YuhengFirmwareBridge;
    shell();
    if (!bridge) {
      state.lastError = '主控制台桥接未就绪；固件实验台不能直接访问 API。';
      renderAll();
      return;
    }
    if (activated) {
      renderAll();
      if (state.taskState.task && !isTerminal(state.taskState.task.state) && !pollTimer) schedulePoll(800);
      return;
    }
    activated = true;
    await refreshAll(false);
  }

  global.YuhengFirmware = { activate: activate, _state: function () { return state; } };
  global.YuhengFirmwareUI = Object.freeze(api);
})(globalThis);
