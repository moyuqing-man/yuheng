#!/usr/bin/env python3
"""SEC-02 授权 + SEC-03 畸形 HTTP 健壮性冒烟（仅使用 Python 标准库）。

两种用法：

1. 对已有实例做**默认只读/非拥有**检查（匿名 GET、Cookie GET、无状态畸形解析；
   跳过可能刷新/写状态的业务 GET 与所有 POST 负例）：
   python tools/http_security_smoke.py --base-url http://127.0.0.1:7420
   只有已确认目标是临时隔离实例时，才可显式加 --allow-nonisolated-writes 运行完整检查。

2. 启动临时隔离实例（推荐；临时 root / DB / 配置 / 用户目录，结束清理）：
   python tools/http_security_smoke.py --exe yuheng-daemon/target/debug/yuheng.exe

脚本不接受长期 token，也不会打印 Cookie；会话 Cookie 只保存在进程内 CookieJar。
不要对正在使用的真实玉衡实例运行：检查会请求工程/会话接口（只检查 HTTP 状态，
不打印响应正文），并且跨源请求是有意构造的负例。
"""
from __future__ import annotations

import argparse
import http.cookiejar
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from dataclasses import dataclass
from typing import Iterable
from urllib.parse import urlsplit

# 与 server.rs::get_access 对应的公开清单。路径必须是已 decode/normalize 的精确路径；
# /ui/ 与 /m/ 是静态 UI 目录边界，不是 /assets 等工程数据 API。
PUBLIC_EXACT = {
    "/",
    "/favicon.ico",
    "/manifest.webmanifest",
    "/sw.js",
    "/icon.svg",
    "/health",
    "/tools",
    "/m",
    "/m/",
}
PUBLIC_PREFIXES = ("/ui/", "/m/")

# 默认拒绝矩阵：覆盖任务点名接口及可能读取当前工作区的相邻路由。
SENSITIVE_PATHS = [
    "/exec?tool=fs.list&path=.",
    "/exec?tool=fs.read&path=.security-smoke-does-not-read-real-files",
    "/exec?tool=fs.search&query=security-smoke",
    "/audit",
    "/audit/detail?line=1",
    "/audit/export?format=jsonl",
    "/sessions",
    "/agent/config",
    "/rag/search?q=security-smoke",
    "/rag/stats",
    "/mailbox",
    "/mailbox/list",
    "/msg.list",
    "/team/state",
    "/team/agents",
    "/team/identity?agent=security-smoke",
    "/team/mail",
    "/team/events",
    "/team/msg",
    "/team/rooms",
    "/team/plan",
    "/team/opinions",
    "/team/decisions",
    "/team/schedules",
    "/team/channels",
    "/team/stats",
    "/team/thread?msg_id=security-smoke",
    "/team/threads",
    "/project",
    "/projects",
    "/backup/list",
    "/backup/diff?id=security-smoke",
    "/approvals",
    "/approval/rules",
    "/doctor",
    "/model/routes",
    "/models/routes",
    "/setup",
    "/skills",
    "/skill?id=security-smoke",
    "/plugin/list",
    "/plugin/logs?id=security-smoke",
    "/assets",
    "/asset?name=security-smoke",
    "/gates",
    "/bench",
    "/scene",
    "/chain/state",
    "/events?tool=fs.list",
    "/agent/stream",
    "/agent/stream?approve=1",
    "/notifications/stream",
    "/notifications",
    "/assistant/state",
    "/device/list",
    "/mobile/cards",
    "/m/api/cards",
    "/m/api/ping",
    "/voice/list",
    "/mcp/servers",
    "/mcp/tools",
    "/agent/local",
    "/agent/questions",
    "/agent/usage",
    "/connectors",
    "/connectors/security-smoke",
    "/pricing/providers",
    "/pricing/boms",
    # 前缀边界：不能把 /health、/tools 当目录前缀误放行。
    "/healthcare",
    "/tools/extra",
    # 未公开的工程数据静态树也必须先过会话。
    "/deliverables/security-smoke.json",
]

# 这些是 server.rs 中确实存在的 GET 路由（不依赖领域插件）。
# 对每条执行“匿名拒绝 + Cookie 后 HTTP 200”双向验证；业务 ok=false 可接受并记录，
# 例如临时 root 中读取不存在的文件。不要把其他未知路径的 403 当作有效路由验证。
KNOWN_ROUTE_PATHS = [
    "/exec?tool=fs.list&path=.",
    "/exec?tool=fs.read&path=.security-smoke-does-not-read-real-files",
    "/agent/config",
    "/audit",
    "/sessions",
    "/models/routes",
    "/projects",
    "/project",
    "/team/state",
    "/team/msg",
    "/backup/list",
    "/approvals",
    "/approval/rules",
    "/doctor",
    "/setup",
    "/skills",
    "/plugin/list",
    "/assets",
    "/rag/stats",
    "/mcp/tools",
    "/notifications",
    "/assistant/state",
    "/device/list",
    "/mobile/cards",
    "/voice/list",
    "/connectors",
    "/pricing/providers",
]


@dataclass
class Check:
    name: str
    passed: bool
    detail: str


def validate_base_url(value: str) -> str:
    """精确校验本机 HTTP origin；拒绝 userinfo、非 HTTP 和伪装主机名。"""
    try:
        parsed = urlsplit(value)
        port = parsed.port
    except ValueError as error:
        raise ValueError("base-url 端口或 URL 非法") from error
    hostname = (parsed.hostname or "").lower()
    if (
        parsed.scheme != "http"
        or hostname not in {"127.0.0.1", "localhost", "::1"}
        or parsed.username is not None
        or parsed.password is not None
        or parsed.path not in {"", "/"}
        or parsed.query
        or parsed.fragment
    ):
        raise ValueError(
            "--base-url 只允许 http://127.0.0.1[:PORT]、http://localhost[:PORT] 或 http://[::1][:PORT]，且不得含用户信息/路径"
        )
    # 显式规范化，避免把伪装字符串交给 urllib；端口可省略（默认 80）。
    host = f"[{hostname}]" if ":" in hostname else hostname
    return f"http://{host}:{port}" if port is not None else f"http://{host}"


def path_only(target: str) -> str:
    return target.split("?", 1)[0]


def classify_get(path: str) -> str:
    """离线分类镜像：默认 session，仅精确公开项和 UI 前缀 public。"""
    path = path_only(path)
    lower = path.lower()
    mobile_api = lower == "/m/api" or lower.startswith("/m/api/")
    public_static = lower.startswith(PUBLIC_PREFIXES) and not mobile_api
    if lower in PUBLIC_EXACT or public_static:
        return "public"
    if path == "/agent/stream":
        # approve=1 的额外一次性审批由 Rust 下游检查；这里只标识它仍需会话。
        return "session+one-time-approval-if-approve=1"
    return "session"


def _request(
    opener: urllib.request.OpenerDirector,
    url: str,
    timeout: float,
    headers: dict[str, str] | None = None,
) -> tuple[int, str, str]:
    request = urllib.request.Request(url, headers=headers or {})
    try:
        with opener.open(request, timeout=timeout) as response:
            body = response.read(65536).decode("utf-8", "replace")
            return response.status, response.headers.get("Content-Type", ""), body
    except urllib.error.HTTPError as error:
        body = error.read(65536).decode("utf-8", "replace")
        return error.code, error.headers.get("Content-Type", ""), body
    except (OSError, urllib.error.URLError):
        # 由调用方记为 HTTP 0 失败；不回显可能包含 URL 的异常文本。
        return 0, "", ""


def business_status(body: str) -> str:
    """只记录 ok 布尔值，不记录响应正文，避免输出工程数据或掩码配置。"""
    try:
        value = json.loads(body)
    except (json.JSONDecodeError, ValueError):
        return "non-json"
    if value.get("ok") is True:
        return "ok=true"
    if value.get("ok") is False:
        return "ok=false"
    return "ok=unset"


def run_checks(
    base_url: str,
    timeout: float = 5.0,
    *,
    owned_isolated: bool = False,
    allow_nonisolated_writes: bool = False,
) -> list[Check]:
    base = base_url.rstrip("/")
    anonymous = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    jar = http.cookiejar.CookieJar()
    session = urllib.request.build_opener(
        urllib.request.ProxyHandler({}),
        urllib.request.HTTPCookieProcessor(jar),
    )
    checks: list[Check] = []

    code, _, _ = _request(anonymous, base + "/health", timeout)
    checks.append(Check("公开 /health", code == 200, f"HTTP {code}"))

    code, _, _ = _request(session, base + "/", timeout)
    cookie_names = {cookie.name for cookie in jar}
    checks.append(
        Check(
            "GET / 公开并建立会话 Cookie",
            code == 200 and "yh_session" in cookie_names,
            f"HTTP {code}, cookie={'yh_session' if 'yh_session' in cookie_names else 'missing'}",
        )
    )

    # 默认拒绝矩阵：其中包含不存在路径，只证明授权闸门先于路由分发。
    known = set(KNOWN_ROUTE_PATHS)
    for path in SENSITIVE_PATHS:
        if path in known:
            continue
        code, _, _ = _request(anonymous, base + path, timeout)
        checks.append(
            Check(
                f"默认拒绝矩阵（未验证业务存在性）{path_only(path)}",
                code in (401, 403),
                f"HTTP {code}",
            )
        )

    # 已知有效路由：先匿名，再带 Cookie；这才是真实 exe 的双向授权验证。
    # 非拥有实例默认只读：/mcp/servers 即使不带 refresh=1 也可能因 catalog stale 自动刷新。
    run_business_checks = owned_isolated or allow_nonisolated_writes
    readonly_skip_paths = {"/mcp/servers", "/doctor", "/connectors", "/pricing/providers"}
    for path in KNOWN_ROUTE_PATHS:
        if not run_business_checks and path_only(path) in readonly_skip_paths:
            checks.append(Check(f"只读模式跳过可能产生副作用的 GET {path_only(path)}", True, "skipped"))
            continue
        anon_code, _, _ = _request(anonymous, base + path, timeout)
        checks.append(
            Check(
                f"有效路由匿名拒绝 {path_only(path)}",
                anon_code in (401, 403),
                f"HTTP {anon_code}",
            )
        )
        code, _, body = _request(session, base + path, timeout)
        checks.append(
            Check(
                f"有效路由 Cookie 放行 {path_only(path)}",
                code == 200,
                f"HTTP {code}, {business_status(body)}",
            )
        )

    # 跨源负例：即使 CookieJar 有会话，也必须被 Origin / Sec-Fetch-Site 拒绝。
    code, _, _ = _request(
        session,
        base + "/sessions",
        timeout,
        headers={
            "Origin": "http://evil.example",
            "Sec-Fetch-Site": "cross-site",
        },
    )
    checks.append(Check("跨源只读 /sessions 拒绝", code == 403, f"HTTP {code}"))

    # 公开工具元信息仍可匿名访问；它不读取工程数据。
    code, _, _ = _request(anonymous, base + "/tools", timeout)
    checks.append(Check("公开 /tools 元信息", code == 200, f"HTTP {code}"))

    session_cookie = next((cookie.value for cookie in jar if cookie.name == "yh_session"), "")
    if run_business_checks:
        checks.extend(run_connector_json_checks(session, base, timeout))
    else:
        checks.append(Check("只读模式跳过连接器 POST 负例", True, "skipped; use --allow-nonisolated-writes only for isolated targets"))
    checks.extend(run_malformed_http_checks(base, timeout, session_cookie))
    return checks


def raw_http_exchange(
    base_url: str,
    request: bytes,
    timeout: float,
    shutdown_write: bool = True,
) -> tuple[int, bool]:
    """发送原始字节并只读响应头；不记录请求/响应内容。"""
    parsed = urlsplit(base_url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or 80
    with socket.create_connection((host, port), timeout=timeout) as sock:
        sock.settimeout(timeout)
        sock.sendall(request)
        if shutdown_write:
            try:
                sock.shutdown(socket.SHUT_WR)
            except OSError:
                pass
        data = bytearray()
        while b"\r\n\r\n" not in data and len(data) < 16384:
            chunk = sock.recv(4096)
            if not chunk:
                break
            data.extend(chunk)
    head = bytes(data).split(b"\r\n\r\n", 1)[0]
    status = 0
    if head.startswith(b"HTTP/1."):
        parts = head.split(b" ", 2)
        if len(parts) >= 2 and parts[1].isdigit():
            status = int(parts[1])
    return status, b"connection: close" in head.lower()


def malformed_http_cases() -> list[tuple[str, bytes, int]]:
    long_target = b"/health?x=" + b"a" * (70 * 1024)
    truncated = b'{"message":"truncated'
    return [
        (
            "超长请求行 70KiB -> 431",
            b"GET " + long_target + b" HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            431,
        ),
        (
            "非法 UTF-8 请求目标 -> 400",
            b"GET /\xff HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            400,
        ),
        (
            "非法 UTF-8 header -> 400",
            b"GET /health HTTP/1.1\r\nX-Bad: \xff\r\n\r\n",
            400,
        ),
        (
            "非法 UTF-8 query 转义 -> 400",
            b"GET /health?q=%FF HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            400,
        ),
        (
            "负数 Content-Length -> 400",
            b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: -1\r\n\r\n",
            400,
        ),
        (
            "超大 Content-Length -> 413",
            b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 999999999999999999999999999\r\n\r\n",
            413,
        ),
        (
            "chunked 请求拒绝 -> 400",
            b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            400,
        ),
        (
            "CL+TE 同时出现拒绝 -> 400",
            b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n{}",
            400,
        ),
        (
            "声明长度不足的 body -> 400",
            b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 20\r\n\r\n{}",
            400,
        ),
        (
            "截断 JSON -> 400",
            b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=COOKIE_PLACEHOLDER\r\nContent-Length: "
            + str(len(truncated)).encode("ascii")
            + b"\r\n\r\n"
            + truncated,
            400,
        ),
    ]


def json_audit_count(body: str, action: str) -> int | None:
    try:
        value = json.loads(body)
        entries = value.get("entries", [])
        if not isinstance(entries, list):
            return None
        return sum(1 for entry in entries if isinstance(entry, dict) and entry.get("action") == action)
    except (json.JSONDecodeError, ValueError, AttributeError):
        return None


def run_connector_json_checks(opener: urllib.request.OpenerDirector, base_url: str, timeout: float) -> list[Check]:
    """截断的管理 JSON 必须在业务前拒绝，且不能留下 revoke 审计。"""
    before_code, _, before_body = _request(opener, base_url + "/audit?action=connector.revoke&limit=100", timeout)
    before = json_audit_count(before_body, "connector.revoke") if before_code == 200 else None
    body = b'{"reason":"truncated'
    request = urllib.request.Request(
        base_url + "/connectors/__security_smoke_nonexistent__/revoke",
        data=body,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with opener.open(request, timeout=timeout) as response:
            code = response.status
            response_body = response.read(65536).decode("utf-8", "replace")
    except urllib.error.HTTPError as error:
        code = error.code
        response_body = error.read(65536).decode("utf-8", "replace")
    except (OSError, urllib.error.URLError):
        code, response_body = 0, ""
    invalid_json = '"code":"invalid_json"' in response_body.replace(" ", "")
    check = Check(
        "不存在连接器的截断 JSON revoke -> 400 invalid_json",
        code == 400 and invalid_json,
        f"HTTP {code}, invalid_json={str(invalid_json).lower()}",
    )
    if before is None:
        return [check, Check("revoke 审计基线可读", False, f"HTTP {before_code}")]
    after_code, _, after_body = _request(opener, base_url + "/audit?action=connector.revoke&limit=100", timeout)
    after = json_audit_count(after_body, "connector.revoke") if after_code == 200 else None
    unchanged = after == before
    return [
        check,
        Check(
            "截断 JSON revoke 未写审计",
            after_code == 200 and unchanged,
            f"before={before}, after={after if after is not None else 'unreadable'}",
        ),
    ]


def run_malformed_http_checks(base_url: str, timeout: float, session_cookie: str = "") -> list[Check]:
    checks: list[Check] = []
    for name, request, expected in malformed_http_cases():
        if b"COOKIE_PLACEHOLDER" in request:
            request = request.replace(b"COOKIE_PLACEHOLDER", session_cookie.encode("ascii", "ignore"))
        try:
            code, close = raw_http_exchange(base_url, request, min(timeout, 5.0))
            ok = code == expected and close
            checks.append(Check(name, ok, f"HTTP {code}, close={str(close).lower()}"))
        except OSError:
            checks.append(Check(name, False, "socket error"))

    # 慢 header 只占一个连接；其他连接上的 /health 必须立即保持可用。
    slow: socket.socket | None = None
    try:
        parsed = urlsplit(base_url)
        slow = socket.create_connection(
            (parsed.hostname or "127.0.0.1", parsed.port or 80), timeout=timeout
        )
        slow.settimeout(min(20.0, max(18.0, timeout)))
        slow.sendall(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        code, _, _ = _request(
            urllib.request.build_opener(urllib.request.ProxyHandler({})),
            base_url + "/health",
            min(timeout, 3.0),
        )
        checks.append(Check("缓慢 header 期间另一连接 /health 200", code == 200, f"HTTP {code}"))

        data = bytearray()
        while b"\r\n\r\n" not in data and len(data) < 16384:
            chunk = slow.recv(4096)
            if not chunk:
                break
            data.extend(chunk)
        head = bytes(data).split(b"\r\n\r\n", 1)[0].lower()
        slow_code = 0
        if head.startswith(b"http/1."):
            parts = head.split(b" ", 2)
            if len(parts) >= 2 and parts[1].isdigit():
                slow_code = int(parts[1])
        slow_close = b"connection: close" in head
        checks.append(
            Check(
                "缓慢 header 15s 后真实返回 408 并关闭",
                slow_code == 408 and slow_close,
                f"HTTP {slow_code}, close={str(slow_close).lower()}",
            )
        )
        slow.close()
        slow = None
        time.sleep(0.1)
        code, _, _ = _request(
            urllib.request.build_opener(urllib.request.ProxyHandler({})),
            base_url + "/health",
            timeout,
        )
        checks.append(Check("畸形请求后同一实例 /health 200", code == 200, f"HTTP {code}"))
    except OSError:
        checks.append(Check("缓慢 header 与恢复检查", False, "socket error"))
    finally:
        if slow is not None:
            try:
                slow.close()
            except OSError:
                pass
    return checks


def find_exe(value: str) -> str:
    if value:
        candidate = value if os.path.isabs(value) else os.path.abspath(value)
        if os.path.isfile(candidate):
            return candidate
        raise SystemExit(f"[http-security] exe 不存在: {candidate}")
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    for profile in ("debug", "release"):
        candidate = os.path.join(root, "yuheng-daemon", "target", profile, "yuheng.exe")
        if os.path.isfile(candidate):
            return candidate
    raise SystemExit("[http-security] 未找到 yuheng.exe；请用 --exe 指定，或改用 --base-url")


def free_port(preferred: int = 0) -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(("127.0.0.1", preferred))
        return int(sock.getsockname()[1])


def ensure_port_available(port: int) -> None:
    """显式端口已有监听者时直接拒绝；port=0 不需要预检。"""
    if port <= 0:
        return
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.settimeout(0.25)
        if sock.connect_ex(("127.0.0.1", port)) == 0:
            raise RuntimeError(f"端口 {port} 已被占用；为避免测试到已有实例，未启动/继续任何检查")


def normalized_path(value: object) -> str:
    if not isinstance(value, str) or not value:
        return ""
    return os.path.normcase(os.path.normpath(os.path.abspath(value)))


def health_identity_matches(body: str, expected_root: str, expected_ui_root: str) -> bool:
    try:
        health = json.loads(body)
    except (json.JSONDecodeError, ValueError):
        return False
    if not isinstance(health, dict):
        return False
    roots = [normalized_path(health.get(key)) for key in ("root", "project_root")]
    ui_roots = [normalized_path(health.get(key)) for key in ("server_root", "ui_root")]
    expected = normalized_path(expected_root)
    expected_ui = normalized_path(expected_ui_root)
    return (
        bool(expected)
        and all(root == expected for root in roots)
        and bool(expected_ui)
        and all(root == expected_ui for root in ui_roots)
    )


def _write_isolated_ui(root: str) -> None:
    app_dir = os.path.join(root, "ui", "app")
    os.makedirs(app_dir, exist_ok=True)
    with open(os.path.join(app_dir, "index.html"), "w", encoding="utf-8") as handle:
        handle.write("<!doctype html><html lang=\"zh-CN\"><title>security-smoke</title></html>\n")
    os.makedirs(os.path.join(root, "deliverables"), exist_ok=True)
    os.makedirs(os.path.join(root, "config"), exist_ok=True)
    os.makedirs(os.path.join(root, "runs"), exist_ok=True)


class IsolatedServer:
    def __init__(self, exe: str, port: int, timeout: float):
        self.exe = find_exe(exe)
        self.port = port or free_port()
        self.timeout = timeout
        self.temp = tempfile.mkdtemp(prefix="yuheng-http-security-")
        self.root = os.path.join(self.temp, "workspace")
        self.proc: subprocess.Popen[bytes] | None = None

    def __enter__(self) -> str:
        try:
            ensure_port_available(self.port)
            _write_isolated_ui(self.root)
            local = os.path.join(self.temp, "localappdata")
            roaming = os.path.join(self.temp, "appdata")
            profile = os.path.join(self.temp, "userprofile")
            temp_dir = os.path.join(self.temp, "temp")
            for directory in (local, roaming, profile, temp_dir):
                os.makedirs(directory, exist_ok=True)
            env = os.environ.copy()
            env.update(
                {
                    "LOCALAPPDATA": local,
                    "APPDATA": roaming,
                    "USERPROFILE": profile,
                    "TEMP": temp_dir,
                    "TMP": temp_dir,
                    "YUHENG_DB": os.path.join(self.temp, "db", "security-smoke.db"),
                    "YUHENG_CONFIG_DIR": os.path.join(self.temp, "config"),
                    "YUHENG_USER_DIR": os.path.join(self.temp, "config"),
                    "YUHENG_SECRETS_PATH": os.path.join(self.temp, "secrets.dat"),
                    "YUHENG_MOBILE_PORT": str(free_port()),
                    "PYTHONIOENCODING": "utf-8",
                }
            )
            self.proc = subprocess.Popen(
                [self.exe, "serve", "--port", str(self.port), "--root", self.root],
                cwd=self.root,
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            base = f"http://127.0.0.1:{self.port}"
            deadline = time.monotonic() + max(5.0, self.timeout * 4)
            mismatched_health = False
            while time.monotonic() < deadline:
                if self.proc.poll() is not None:
                    raise RuntimeError(
                        f"隔离实例提前退出（code={self.proc.returncode}）；指定端口可能已被占用"
                    )
                code, _, health_body = _request(
                    urllib.request.build_opener(urllib.request.ProxyHandler({})),
                    base + "/health",
                    1.0,
                )
                if code == 200:
                    if health_identity_matches(health_body, self.root, self.root):
                        return base
                    mismatched_health = True
                time.sleep(0.2)
            if mismatched_health:
                raise RuntimeError(
                    f"端口 {self.port} 上的 /health 不属于本次临时 root/ui；"
                    "端口被其他实例占用或启动了错误工作区，已终止本次子进程，不继续测试"
                )
            raise RuntimeError("隔离实例 /health 未在超时内就绪")
        except Exception:
            self._cleanup()
            raise

    def _cleanup(self) -> None:
        if self.proc is not None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3)
        shutil.rmtree(self.temp, ignore_errors=True)

    def __exit__(self, exc_type, exc, tb) -> None:
        self._cleanup()


def print_checks(checks: Iterable[Check]) -> bool:
    items = list(checks)
    for check in items:
        print(f"[http-security] {'PASS' if check.passed else 'FAIL'}  {check.name}  ({check.detail})")
    passed = sum(1 for check in items if check.passed)
    failed = len(items) - passed
    print(f"[http-security] {passed} passed, {failed} failed, {len(items)} total")
    return failed == 0


def main(argv: list[str] | None = None) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser(description="玉衡主端口 GET 授权冒烟（仅用于隔离实例）")
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--base-url", default="", help="已确认隔离的实例，例如 http://127.0.0.1:7420")
    target.add_argument("--exe", default="", help="启动临时隔离实例的 yuheng.exe；不传 base-url 时自动查找 debug/release")
    parser.add_argument("--port", type=int, default=0, help="临时实例端口；0=自动选择空闲端口")
    parser.add_argument("--timeout", type=float, default=5.0)
    parser.add_argument(
        "--allow-nonisolated-writes",
        action="store_true",
        help="仅用于已确认隔离的 --base-url：允许可能刷新/写状态的 GET 与不存在连接器的 POST 负例；默认全部跳过",
    )
    args = parser.parse_args(argv)

    try:
        if args.base_url:
            base_url = validate_base_url(args.base_url)
            checks = run_checks(
                base_url,
                args.timeout,
                owned_isolated=False,
                allow_nonisolated_writes=args.allow_nonisolated_writes,
            )
        else:
            if args.allow_nonisolated_writes:
                raise ValueError("--allow-nonisolated-writes 只适用于 --base-url；自有 --exe 实例默认已按隔离完整模式运行")
            with IsolatedServer(args.exe, args.port, args.timeout) as base_url:
                checks = run_checks(base_url, args.timeout, owned_isolated=True)
    except (OSError, RuntimeError, ValueError, urllib.error.URLError) as error:
        print(f"[http-security] ERROR: {error}")
        return 1
    return 0 if print_checks(checks) else 1


if __name__ == "__main__":
    raise SystemExit(main())
