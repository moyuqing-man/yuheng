const { chromium } = require('playwright');
const fs = require('fs');

(async () => {
  const dir = 'vibemotion/_raw_long';
  fs.mkdirSync(dir, { recursive: true });
  const browser = await chromium.launch({ channel: 'msedge' });
  const ctx = await browser.newContext({
    viewport: { width: 1920, height: 1080 },
    deviceScaleFactor: 1,
    recordVideo: { dir, size: { width: 1920, height: 1080 } },
  });
  const page = await ctx.newPage();
  await page.goto('file:///C:/Users/29427/Desktop/参赛作品/vibemotion/index-long.html', { waitUntil: 'load' });
  await page.evaluate(() => {
    document.getElementById('stage').style.transform = 'scale(1)';
    document.body.style.background = '#070809';
  });
  await page.waitForTimeout(176000);
  const video = page.video();
  await ctx.close();
  await browser.close();
  console.log('VIDEO=' + (await video.path()));
})();
