// 本地 mock OpenAI 兼容服务：仅监听 127.0.0.1，不访问任何真实服务商。
const http = require('http');

function startMockOpenAi({ reply = 'E2E mock reply' } = {}) {
  const requests = [];
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (c) => { body += c; });
    req.on('end', () => {
      requests.push({ method: req.method, url: req.url, body: body.slice(0, 2000) });
      const send = (code, obj) => {
        const data = JSON.stringify(obj);
        res.writeHead(code, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(data) });
        res.end(data);
      };
      if (req.url === '/v1/models') {
        return send(200, { object: 'list', data: [{ id: 'e2e-model', object: 'model' }] });
      }
      if (req.url === '/v1/chat/completions') {
        let parsed = {};
        try { parsed = JSON.parse(body); } catch (_) { parsed = {}; }
        if (parsed.stream) {
          // 流式对话：先推思考过程（reasoning_content），再推正文，最后一帧 usage
          const frames = [
            { choices: [{ index: 0, delta: { role: 'assistant', reasoning_content: '先想一想' } }] },
            { choices: [{ index: 0, delta: { reasoning_content: '，再回答。' } }] },
            { choices: [{ index: 0, delta: { content: 'E2E ' } }] },
            { choices: [{ index: 0, delta: { content: 'thinking reply' } }] },
            { choices: [], usage: { prompt_tokens: 321, completion_tokens: 45, total_tokens: 366 } },
          ];
          res.writeHead(200, {
            'Content-Type': 'text/event-stream; charset=utf-8',
            'Cache-Control': 'no-cache',
            Connection: 'close',
          });
          for (const f of frames) res.write(`data: ${JSON.stringify(f)}\n\n`);
          res.write('data: [DONE]\n\n');
          res.end();
          return;
        }
        return send(200, {
          id: 'chatcmpl-e2e',
          object: 'chat.completion',
          model: 'e2e-model',
          choices: [{ index: 0, message: { role: 'assistant', content: reply }, finish_reason: 'stop' }],
          usage: { prompt_tokens: 8, completion_tokens: 4, total_tokens: 12 },
        });
      }
      if (req.url === '/health') return send(200, { status: 'ok' });
      return send(404, { error: { message: 'not found' } });
    });
  });
  return new Promise((resolve, reject) => {
    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const port = server.address().port;
      resolve({
        baseUrl: `http://127.0.0.1:${port}/v1`,
        port,
        requests,
        stop: () => new Promise((r) => {
          try { if (typeof server.closeAllConnections === 'function') server.closeAllConnections(); } catch (_) {}
          server.close(() => r());
          setTimeout(r, 1500);
        }),
      });
    });
  });
}

module.exports = { startMockOpenAi };
