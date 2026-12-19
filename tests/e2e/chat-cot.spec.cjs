// 对话：可见思考过程（CoT）+ 每轮 token 用量 + 上下文用量百分比 + 历史上限滑杆
const { test, expect } = require('@playwright/test');
const { startDaemon } = require('./support/start-daemon.cjs');

test('对话显示思考过程、每轮用量与上下文百分比，滑杆可调并持久化', async ({ page }) => {
  const daemon = await startDaemon({ seedModel: true });
  try {
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.goto(daemon.baseUrl + '/');
    await page.waitForTimeout(1200);
    const onb = page.locator('#onboardingOverlay');
    if (await onb.isVisible().catch(() => false)) {
      await page.locator('[data-onb-skip]').click();
      await expect(onb).toBeHidden();
    }
    await page.locator('.nav__item[data-nav="chat"]').click();
    await expect(page.locator('[data-view-panel="chat"]')).toBeVisible();
    // 上下文用量百分比在顶栏与输入框右侧可见
    await expect(page.locator('#ctxChip')).toBeVisible();
    await expect(page.locator('#ctxChip')).toContainText('上下文');
    await expect(page.locator('#composerCap')).toContainText('上下文');

    // 发送一条消息：mock 流式返回 reasoning_content + 正文 + usage
    await page.locator('#composerInput').fill('你好');
    await page.locator('#sendBtn').click();
    const agentMsg = page.locator('.msg--agent').last();
    await expect(agentMsg.locator('.think')).toBeVisible();
    await expect(agentMsg.locator('.think')).toContainText('先想一想');
    await expect(agentMsg.locator('.answer')).toContainText('E2E thinking reply');
    await expect(agentMsg.locator('[data-pill]')).toHaveText('已完成');
    // 每轮 token 用量直接显示在回答下方
    const usage = agentMsg.locator('.msg__usage');
    await expect(usage).toBeVisible();
    await expect(usage).toContainText('本轮 366 tokens');
    await expect(usage).toContainText('输入 321');
    await expect(usage).toContainText('输出 45');
    await expect(usage).toContainText('API 计费口径');

    // 上下文面板：用量百分比与滑杆（最大 = 模型可用上限）
    await page.locator('.view[data-view-panel="chat"] .tab[data-tab="ctx"]').click();
    await expect(page.locator('#ctxMeterPct')).toContainText('%');
    const range = page.locator('#ctxRange');
    await expect(range).toBeVisible();
    const max = Number(await range.getAttribute('max'));
    expect(max).toBeGreaterThan(512);
    // 点 − 按钮：变为手动上限并持久化到 localStorage
    await page.locator('#ctxMinus').click();
    await expect(page.locator('#ctxLimitText')).toContainText('手动');
    const stored = await page.evaluate(() => Object.keys(localStorage)
      .filter((k) => k.startsWith('yuheng.ctxLimit'))
      .map((k) => localStorage.getItem(k)));
    expect(stored.length).toBe(1);
    expect(Number(stored[0])).toBeGreaterThan(0);
    // 刷新后仍读回手动上限
    await page.reload();
    await page.waitForTimeout(1200);
    const onb2 = page.locator('#onboardingOverlay');
    if (await onb2.isVisible().catch(() => false)) await page.locator('[data-onb-skip]').click();
    await page.locator('.nav__item[data-nav="chat"]').click();
    await page.locator('.view[data-view-panel="chat"] .tab[data-tab="ctx"]').click();
    await expect(page.locator('#ctxLimitText')).toContainText('手动');
    // 点「自动」恢复
    await page.locator('#ctxAutoBtn').click();
    await expect(page.locator('#ctxLimitText')).toContainText('自动');
    expect(errors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});
