// Playwright e2e 配置（CommonJS，避免与前端 ESM 迁移互相影响）。
const { defineConfig } = require('@playwright/test');

module.exports = defineConfig({
  testDir: './tests/e2e',
  fullyParallel: false,
  workers: 1,
  timeout: 45000,
  expect: { timeout: 8000 },
  reporter: [['list'], ['html', { open: 'never' }]],
  use: {
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    headless: true,
    // 本机/CI Windows 可直接使用已安装的 Edge，无需额外下载 Chromium；设置 YUHENG_E2E_CHANNEL=chromium 可切回。
    channel: process.env.YUHENG_E2E_CHANNEL || 'msedge',
  },
});
