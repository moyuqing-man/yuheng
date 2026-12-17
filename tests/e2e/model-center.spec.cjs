// 模型中心 / 零模型只读 / 团队页可进入 / 新手引导与评委路径
const { test, expect } = require('@playwright/test');
const { startDaemon } = require('./support/start-daemon.cjs');

async function dismissOnboarding(page) {
  await page.waitForTimeout(1200);
  const onb = page.locator('#onboardingOverlay');
  if (await onb.isVisible().catch(() => false)) {
    await page.locator('[data-onb-skip]').click();
    await expect(onb).toBeHidden();
  }
}

test('零模型：只读横幅、团队可进入、模型中心可添加云端模型', async ({ page }) => {
  const daemon = await startDaemon({ seedModel: false });
  try {
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.goto(daemon.baseUrl + '/');
    await dismissOnboarding(page);

    await expect(page.locator('#readonlyBanner')).toBeVisible();
    await expect(page.locator('#readonlyTitle')).toContainText('未配置模型');
    await expect(page.locator('#readonlyConfig')).toBeVisible();
    await expect(page.locator('#runFlow')).toBeDisabled();

    // 团队导航始终显示，零模型也可进入浏览真实空状态
    const navTeam = page.locator('.nav__item[data-nav="team"]');
    await expect(navTeam).toBeVisible();
    await navTeam.click();
    await expect(page.locator('[data-view-panel="team"]')).toBeVisible();

    // 模型中心：本地/云端两个分组都在，空分组可进入添加流程
    await page.locator('#modelChip').click();
    const mc = page.locator('#mModelCenter');
    await expect(mc).toBeVisible();
    await expect(mc.locator('#mcLocalList')).toContainText('还没有本地模型');
    await expect(mc.locator('#mcCloudList')).toContainText('还没有云端 API');
    await mc.locator('[data-mc-action="add-cloud"]').click();
    await expect(mc.locator('#mcForm')).toBeVisible();
    await expect(mc.locator('#mcProvider')).toBeVisible();
    await expect(mc.locator('#mcKey')).toHaveAttribute('type', 'password');

    // 用 mock OpenAI 服务添加云端模型（不访问真实服务商）
    await mc.locator('#mcBase').fill(daemon.mock.baseUrl);
    await mc.locator('#mcModel').fill('e2e-model');
    await mc.locator('#mcLabel').fill('E2E Mock');
    await mc.locator('#mcSaveCloud').click();
    // mock 服务在 127.0.0.1，后端会按本地服务归类；只要列表出现新模型即可
    await expect(mc).toContainText('E2E Mock');
    await expect(mc.locator('#mcForm')).toBeHidden();
    await mc.locator('#mcDone').click();
    await expect(mc).toBeHidden();

    expect(errors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('评委只读演示模式与新手引导/3 分钟路径', async ({ page }) => {
  const daemon = await startDaemon({ seedModel: true });
  try {
    // 首启自动弹引导；可跳过且刷新后不重复
    await page.goto(daemon.baseUrl + '/');
    const onb = page.locator('#onboardingOverlay');
    await expect(onb).toBeVisible();
    await page.locator('[data-onb-skip]').click();
    await expect(onb).toBeHidden();
    await page.reload();
    await expect(onb).toBeHidden();

    // ?tour=judge 可重复进入评委路径，不自动执行写操作
    await page.goto(daemon.baseUrl + '/?tour=judge');
    const judge = page.locator('#judgePath');
    await expect(judge).toBeVisible();
    await expect(judge.locator('.judge-step')).toHaveCount(4);
    await judge.locator('[data-judge-close]').click();
    await expect(judge).toBeHidden();

    // ?demo=readonly 启用只读演示：横幅可见、写按钮禁用
    await page.goto(daemon.baseUrl + '/?demo=readonly');
    await expect(page.locator('#readonlyBanner')).toBeVisible();
    await expect(page.locator('#readonlyBanner')).toHaveClass(/is-demo/);
    await expect(page.locator('#readonlyTitle')).toContainText('评委只读演示模式');
    await page.locator('[data-nav="flow"]').click();
    await expect(page.locator('#runFlow')).toBeDisabled();
  } finally {
    await daemon.stop();
  }
});
