/* 统一 API 客户端：Cookie 会话、错误码、一次性审批令牌；所有视图复用同一实例。 */

const HOST_KEY = 'yuheng.host';

export function errCode(j) {
  return (j && j.error && j.error.code) || (j && j.code) || 'error';
}

export function errMsg(j) {
  return (j && j.error && j.error.message) || (j && j.message) || '未知错误';
}

export class ApiError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

export function createApi() {
  return {
    host() {
      return (localStorage.getItem(HOST_KEY) || location.origin || 'http://127.0.0.1:7420').replace(/\/+$/, '');
    },
    setHost(h) {
      if (h) localStorage.setItem(HOST_KEY, h.replace(/\/+$/, ''));
      else localStorage.removeItem(HOST_KEY);
    },
    url(path) { return this.host() + path; },
    async get(path) {
      const r = await fetch(this.url(path), { cache: 'no-store' });
      const text = await r.text();
      let data;
      try { data = JSON.parse(text); } catch (e) { throw new ApiError('bad_json', '返回不是 JSON（HTTP ' + r.status + '）'); }
      return data;
    },
    /* 只读工具：GET /exec?tool=… */
    async tool(name, params) {
      const q = new URLSearchParams({ tool: name });
      Object.keys(params || {}).forEach((k) => {
        if (params[k] != null && params[k] !== '') q.set(k, params[k]);
      });
      const j = await this.get('/exec?' + q.toString());
      if (!j || j.ok !== true) throw new ApiError(errCode(j), errMsg(j));
      return j.data;
    },
    /* 固定只读路由，如 /health /sessions /gates */
    async route(path) {
      const j = await this.get(path);
      if (j && j.ok === false) throw new ApiError(errCode(j), errMsg(j));
      return j && j.data !== undefined ? j.data : j;
    },
    /* 控制面请求：同源 Cookie 自动带（会话令牌），不需要一次性审批 */
    async control(path, body) {
      const r = await fetch(this.url(path), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: body ? JSON.stringify(body) : '',
      });
      const text = await r.text();
      let j;
      try { j = JSON.parse(text); } catch (e) { throw new ApiError('bad_json', '返回不是 JSON（HTTP ' + r.status + '）'); }
      if (!j || j.ok === false) throw new ApiError(errCode(j), errMsg(j));
      return j.data !== undefined ? j.data : j;
    },
    /* 申请服务端一次性审批令牌：绑定 工具+参数摘要，120s 过期，核销即失效；命中自动规则返回 {auto:true} */
    async issueApproval(payload) {
      try {
        const r = await fetch(this.url('/approval/issue'), {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(payload || {}),
        });
        const j = await r.json();
        return j && j.ok ? j : null;
      } catch (e) { return null; }
    },
    /* 写/执行：先拿一次性审批令牌（或命中规则自动放行），再提交；调用前一律先经确认弹窗 */
    async post(path, body) {
      const iss = await this.issueApproval({ path, params: body || {} });
      const sep = path.includes('?') ? '&' : '?';
      const useAppr = !!(iss && iss.approval_id && !iss.auto && !iss.read_only);
      const suffix = useAppr ? 'approval=' + encodeURIComponent(iss.approval_id) : 'confirm=1';
      const r = await fetch(this.url(path + sep + suffix), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: body ? JSON.stringify(body) : '',
      });
      const text = await r.text();
      let j;
      try { j = JSON.parse(text); } catch (e) { throw new ApiError('bad_json', '返回不是 JSON（HTTP ' + r.status + '）'); }
      if (!j || j.ok === false) throw new ApiError(errCode(j), errMsg(j));
      return j.data !== undefined ? j.data : j;
    },
  };
}

export const api = createApi();
