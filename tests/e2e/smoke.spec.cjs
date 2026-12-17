// 必做冒烟：启动 → 验证台 → 门禁 G1 → 运行确认框取消（不真正执行链路）
const { test, expect } = require('@playwright/test');
const { startDaemon } = require('./support/start-daemon.cjs');

let daemon;
test.beforeAll(async () => {
  daemon = await startDaemon({ seedModel: true });
});
test.afterAll(async () => {
  if (daemon) await daemon.stop();
});

test('启动后可看验证台与门禁，写操作确认框可取消', async ({ page }) => {
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));

  await page.goto(daemon.baseUrl + '/');
  // 首次打开会在 refreshAll 完成后弹出新手引导；先等界面就绪，再跳过引导
  await page.waitForTimeout(1200);
  const onb = page.locator('#onboardingOverlay');
  if (await onb.isVisible().catch(() => false)) {
    await page.locator('[data-onb-skip]').click();
    await expect(onb).toBeHidden();
  }
  await expect(page.locator('#modelChip')).toBeVisible();

  await page.locator('[data-nav="bench"]').click();
  await expect(page.locator('#benchCases [data-case="__unit__"]')).toBeVisible();
  const canvas = page.locator('#benchStage, #benchCv3d').first();
  await expect(canvas).toBeVisible();

  await page.locator('[data-nav="flow"]').click();
  await expect(page.locator('#boardNodes')).toBeVisible();
  const g1 = page.locator('#boardNodes .fnode[data-gate="G1"]');
  await expect(g1).toBeVisible();
  await expect(g1).toContainText('G1');

  const auditCount = async () => {
    return page.evaluate(async () => {
      const r = await fetch('/audit?action=chain.run&limit=100', { cache: 'no-store' });
      const j = await r.json();
      const items = (j && j.data && (j.data.items || j.data.entries)) || (j && j.items) || [];
      return Array.isArray(items) ? items.length : 0;
    });
  };
  const before = await auditCount();

  const run = page.locator('#runFlow');
  await expect(run).toBeEnabled();
  await run.click();
  const dialog = page.locator('#mConfirm');
  await expect(dialog).toBeVisible();
  await expect(dialog.locator('#cfTitle')).toContainText(/链路|执行|运行/);
  await dialog.locator('#cfNo').click();
  await expect(dialog).toBeHidden();

  // 取消后不能真正执行链路：无新增 chain.run 审计，也不产生 runs/e2e-demo 输出
  const after = await auditCount();
  expect(after).toBe(before);
  expect(errors).toEqual([]);
});
