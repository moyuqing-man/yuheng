// E2E 隔离 daemon 启动器：独立临时 DB/配置/用户目录/项目根 + 仓库 UI 根；不碰真实 workspace 与配置。
const { spawn, spawnSync } = require('child_process');
const fs = require('fs');
const net = require('net');
const os = require('os');
const path = require('path');
const { startMockOpenAi } = require('./mock-openai.cjs');

const ROOT = path.resolve(__dirname, '..', '..', '..');
const FIXTURE_PROJECT = path.join(__dirname, '..', 'fixtures', 'project');

function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.on('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const port = s.address().port;
      s.close(() => resolve(port));
    });
  });
}

function findExe() {
  const cands = [
    process.env.YUHENG_E2E_EXE,
    path.join(ROOT, 'yuheng-daemon', 'target', 'debug', 'yuheng.exe'),
    path.join(ROOT, 'yuheng-daemon', 'target', 'release', 'yuheng.exe'),
  ].filter(Boolean);
  for (const c of cands) if (fs.existsSync(c)) return c;
  throw new Error('找不到 yuheng.exe（先 cargo build --locked，或设置 YUHENG_E2E_EXE）');
}

function copyDir(src, dst) {
  fs.mkdirSync(dst, { recursive: true });
  for (const ent of fs.readdirSync(src, { withFileTypes: true })) {
    const a = path.join(src, ent.name);
    const b = path.join(dst, ent.name);
    if (ent.isDirectory()) copyDir(a, b);
    else fs.copyFileSync(a, b);
  }
}

async function waitHealth(base, tmpRoot, timeoutMs = 25000) {
  const deadline = Date.now() + timeoutMs;
  let last = '';
  while (Date.now() < deadline) {
    try {
      const r = await fetch(base + '/health');
      if (r.ok) {
        const h = await r.json();
        if (h && h.ok === true && String(h.root || '').includes(tmpRoot)) return h;
        last = 'health.root 与本次临时项目不匹配';
      }
    } catch (e) { last = e.message; }
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`daemon 未就绪: ${last}`);
}

async function startDaemon({ seedModel = false, exe = findExe(), timeoutMs = 25000 } = {}) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'yh-e2e-'));
  const projectDir = path.join(tmp, 'project');
  copyDir(FIXTURE_PROJECT, projectDir);
  const port = await freePort();
  const mobilePort = await freePort();
  const env = { ...process.env };
  for (const k of ['LOCALAPPDATA', 'APPDATA', 'USERPROFILE', 'TEMP', 'TMP']) env[k] = tmp;
  env.YUHENG_DB = path.join(tmp, 'e2e.db');
  env.YUHENG_CONFIG_DIR = path.join(tmp, 'config');
  env.YUHENG_SECRETS_PATH = path.join(tmp, 'secrets.dat');
  env.YUHENG_MOBILE_PORT = String(mobilePort);
  const proc = spawn(exe, ['serve', '--port', String(port), '--root', projectDir, '--ui-root', ROOT], {
    cwd: ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let logs = '';
  proc.stdout.on('data', (d) => { logs += d.toString(); });
  proc.stderr.on('data', (d) => { logs += d.toString(); });
  const baseUrl = `http://127.0.0.1:${port}`;
  let mock = null;
  try {
    await waitHealth(baseUrl, tmp, timeoutMs);
    // 始终启动本地 mock OpenAI，便于测试“添加云端模型”；仅在 seedModel 时预置路由。
    mock = await startMockOpenAi();
    if (seedModel) {
      const r = spawnSync(exe, ['--json', '--root', projectDir, 'tool', 'model.route.set', '--action', 'add', '--label', 'e2e-mock', '--base_url', mock.baseUrl, '--model', 'e2e-model', '--enabled', '1', '--yes'], {
        cwd: ROOT, env, encoding: 'utf-8', timeout: 20000,
      });
      if (r.status !== 0) throw new Error(`创建 mock 路由失败: ${r.stdout || ''} ${r.stderr || ''}`);
    }
  } catch (e) {
    try { proc.kill(); } catch (_) {}
    if (mock) await mock.stop();
    throw e;
  }
  async function stop() {
    try { if (mock) await mock.stop(); } catch (_) {}
    try {
      if (proc.exitCode === null) {
        proc.kill();
        await new Promise((r) => setTimeout(r, 600));
        if (proc.exitCode === null) proc.kill('SIGKILL');
      }
    } catch (_) {}
    try { fs.rmSync(tmp, { recursive: true, force: true }); } catch (_) {}
  }
  return { baseUrl, port, exe, projectDir, tmp, proc, mock, logs: () => logs, stop };
}

module.exports = { startDaemon, ROOT };
