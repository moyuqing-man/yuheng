// 会话 / 工作区管理回归：置顶、归档、删除、收束显示 5 个、已归档恢复；团队入口；输出时不抢滚动位置。
// 只读文件做静态断言，避免为测试起浏览器。
import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';
import url from 'node:url';

const here = path.dirname(url.fileURLToPath(import.meta.url));
const js = fs.readFileSync(path.join(here, 'main.js'), 'utf8');
const html = fs.readFileSync(path.join(here, 'index.html'), 'utf8');
const css = fs.readFileSync(path.join(here, 'styles', 'base.css'), 'utf8');

// 1) 侧栏结构：工作区不再 hidden；已归档容器 + 会话收束按钮
assert.ok(!/<section class="rail__section" hidden aria-hidden="true">/.test(html), '工作区区块应可见');
for (const id of ['projList', 'archivedProjWrap', 'archivedProjToggle', 'archivedProjList', 'recentList',
  'sessCollapseBtn', 'archivedSessWrap', 'archivedSessToggle', 'archivedSessList']) {
  assert.ok(html.includes(`id="${id}"`), `缺少 #${id}`);
}

// 2) 会话：日常只显示 5 个；置顶/归档/删除/恢复按钮与后端控制接口
assert.ok(js.includes('const SESS_VISIBLE = 5;'), '默认只显示 5 个会话');
assert.ok(js.includes("api.route('/sessions?limit=100')"), '会话列表应带 limit 请求');
assert.ok(js.includes('S.archivedSessions = (result && result.archived) || []'), '应读取已归档会话');
assert.ok(js.includes("api.control('/session/manage', { action, name })"), '会话管理应走 /session/manage');
for (const act of ['data-sess-pin', 'data-sess-arch', 'data-sess-del', 'data-sess-restore']) {
  assert.ok(js.includes(act), `缺少会话操作 ${act}`);
}
assert.ok(js.includes("S.chat.session === name) Chat.newChat()"), '删除/归档当前会话后应开新会话');
assert.ok(js.includes("localStorage.getItem(SESS_EXPANDED_KEY) === '1'"), '展开状态应记忆');
assert.ok(js.includes('`展开全部 ${total}`') && js.includes('`收起 ${SESS_VISIBLE}`'), '收束/展开按钮文案');

// 3) 工作区：置顶/归档/删除/恢复 + 当前工作区保护
assert.ok(js.includes("api.control('/project/manage', { action, slug })"), '工作区管理应走 /project/manage');
for (const act of ['data-proj-pin', 'data-proj-arch', 'data-proj-del', 'data-proj-restore']) {
  assert.ok(js.includes(act), `缺少工作区操作 ${act}`);
}
assert.ok(js.includes('当前工作区不能归档'), '前端应提示当前工作区不能归档');
assert.ok(js.includes('磁盘上的目录与文件不会被删除'), '删除工作区须说明不删磁盘文件');
assert.ok(js.includes('已归档工作区'), '缺少已归档工作区入口');

// 4) 团队模式入口回到玉衡：对话分组下 对话 / 团队 子导航 + 团队页模式设置按钮
assert.ok(/data-sub="chat"[\s\S]*?data-nav="chat">对话<\/button>[\s\S]*?data-nav="team">团队<\/button>/.test(html), '对话分组下缺少 对话/团队 子项');
assert.ok(html.includes('id="teamModeBtn"'), '团队页缺少模式设置按钮');
assert.ok(js.includes("switchView('assistant')") && js.includes("$('assistModeCard')"), '模式设置应跳转助手页模式卡');
assert.ok(js.includes("teamModeBtn.textContent ="), '团队页模式按钮应显示当前模式');

// 4.5) 静默卡死修复：流中断 onerror 必须能走到 finish（Chat 导出 finish，且不再调用不存在的 Chat.finish）
assert.ok(js.includes('Chat.finish(') === false, 'onerror 不应再调用未导出的 Chat.finish');
assert.ok(/return \{\s*activate, bind, send, selectSession, newChat, renderHead, showEmpty, finish,/.test(js), 'Chat 应导出 finish');
assert.ok(js.includes("finish('连接中断（模型流被中断或审批已失效）"), 'onerror 应调用闭包内的 finish 并给可操作提示');
assert.ok(js.includes("retry.dataset.retryContinue = '1'"), '报错后应提供「继续这一轮」按钮');
assert.ok(js.includes("send('继续')"), '「继续这一轮」应发送 继续');
assert.ok(js.includes('模型这一轮没有返回任何内容'), 'done 却空内容应有明确提示');

// 5) 会话输出保持滚动位置：仅在跟随底部时自动滚动，用户上翻后不抢滚动条
assert.ok(js.includes('let followBottom = true;'), '缺少跟随底部标记');
assert.ok(js.includes('if (!force && !followBottom) return;'), 'scrollEnd 应受 followBottom 约束');
assert.ok(js.includes("streamBox.addEventListener('scroll'"), '应监听对话滚动');
assert.ok(js.includes('followBottom = streamBox.scrollHeight - streamBox.scrollTop - streamBox.clientHeight <= 48'), '滚动判定阈值');
assert.ok(js.includes('followBottom = true; // 自己发起新一轮对话'), '发送新消息时恢复跟随底部');
assert.ok(css.includes('.row-act{') && css.includes('.proj-row:hover .row-acts'), '缺少行内操作按钮样式');

console.log('manage_sessions.test.mjs: all assertions passed');
