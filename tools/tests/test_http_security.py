from __future__ import annotations

import http.server
import importlib.util
import json
import os
import socket
import sys
import threading
from pathlib import Path

import pytest

TOOL_PATH = Path(__file__).resolve().parents[1] / "http_security_smoke.py"
SPEC = importlib.util.spec_from_file_location("http_security_smoke", TOOL_PATH)
assert SPEC and SPEC.loader
security = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = security
SPEC.loader.exec_module(security)


REQUIRED_SESSION = [
    "/exec?tool=fs.read",
    "/exec?tool=fs.list",
    "/exec?tool=fs.search",
    "/audit",
    "/audit/detail?line=1",
    "/sessions",
    "/agent/config",
    "/rag/search?q=x",
    "/mailbox",
    "/msg.list",
    "/team/state",
    "/team/msg",
    "/project",
    "/projects",
    "/backup/list",
    "/approvals",
    "/doctor",
    "/model/routes",
    "/models/routes",
    "/assets",
    "/gates",
    "/bench",
    "/scene",
    "/chain/state",
    "/setup",
    "/skills",
    "/plugin/list",
    "/connectors",
    "/pricing/providers",
    "/m/api",
    "/m/api/cards",
    "/m/api/ping",
]


def test_public_table_is_exact_and_default_denies_workspace_data():
    """只验证 Python 分类镜像；它不能证明 Rust 路由表或真实 exe 行为。"""
    for path in security.PUBLIC_EXACT:
        assert security.classify_get(path) == "public", path
    for path in (
        "/ui/app/index.html",
        "/ui/vendor/three/three.module.min.js",
        "/m/index.html",
        "/m/sw.js",
    ):
        assert security.classify_get(path) == "public", path
    for path in REQUIRED_SESSION + [
        "/healthcare",
        "/tools/extra",
        "/deliverables/demo/asset.json",
        "/output/demo/report.json",
        "/fixtures/demo/bench.json",
    ]:
        assert security.classify_get(path) != "public", path


class _StubHandler(http.server.BaseHTTPRequestHandler):
    server_version = "http-security-test"

    def log_message(self, _format: str, *_args: object) -> None:
        return

    def _send(self, status: int, set_cookie: bool = False) -> None:
        body = b'{"ok":true}' if status == 200 else b'{"ok":false}'
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if set_cookie:
            self.send_header(
                "Set-Cookie",
                "yh_session=offline-test-cookie; HttpOnly; SameSite=Strict; Path=/",
            )
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:  # noqa: N802 - stdlib handler API
        path = self.path.split("?", 1)[0]
        origin = self.headers.get("Origin", "")
        site = self.headers.get("Sec-Fetch-Site", "")
        if origin == "http://evil.example" or site == "cross-site":
            self._send(403)
            return
        if self.path == "/" or path == "/":
            self._send(200, set_cookie=True)
            return
        if security.classify_get(self.path) == "public":
            self._send(200)
            return
        cookie = self.headers.get("Cookie", "")
        if "yh_session=offline-test-cookie" not in cookie:
            self._send(403)
            return
        # 离线桩只需要让冒烟脚本的 Cookie 放行矩阵通过；其他会话路由也返回 200。
        self._send(200)


@pytest.fixture()
def stub_base_url():
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _StubHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        host, port = server.server_address[:2]
        yield f"http://{host}:{port}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=3)


def test_smoke_requests_against_offline_cookie_stub(stub_base_url, monkeypatch):
    """Python 桩只验证 CookieJar/请求流程；畸形 HTTP 断言仅用于真实玉衡 exe。"""
    monkeypatch.setattr(security, "run_malformed_http_checks", lambda _base, _timeout, _cookie="": [])
    monkeypatch.setattr(security, "run_connector_json_checks", lambda _opener, _base, _timeout: [])
    checks = security.run_checks(stub_base_url, timeout=2.0, owned_isolated=True)
    failures = [check for check in checks if not check.passed]
    assert not failures, "\n".join(f"{check.name}: {check.detail}" for check in failures)
    # 默认拒绝矩阵 + 已知路由匿名/Cookie 双向检查 + 首页和跨源负例。
    assert len(checks) >= len(security.SENSITIVE_PATHS) + len(security.KNOWN_ROUTE_PATHS) + 3


def test_malformed_cases_cover_required_framing_and_json_inputs():
    cases = security.malformed_http_cases()
    names = "\n".join(name for name, _request, _expected in cases)
    for required in ["超长请求行", "UTF-8", "负数", "超大", "chunked", "声明长度不足", "截断 JSON"]:
        assert required in names
    assert len(cases) >= 8
    for _name, request, expected in cases:
        assert request.startswith((b"GET ", b"POST "))
        assert expected in (400, 413, 431)


def test_base_url_validation_rejects_userinfo_and_lookalike_hosts():
    assert security.validate_base_url("http://127.0.0.1:7420") == "http://127.0.0.1:7420"
    assert security.validate_base_url("http://localhost:7420/") == "http://localhost:7420"
    assert security.validate_base_url("http://[::1]:7420") == "http://[::1]:7420"
    assert security.validate_base_url("http://127.0.0.1") == "http://127.0.0.1"
    for bad in [
        "http://127.0.0.1:7420@evil.example",
        "http://user:pass@127.0.0.1:7420",
        "https://127.0.0.1:7420",
        "http://evil.example:7420",
        "http://127.0.0.1:7420/path",
        "http://127.0.0.1:bad",
    ]:
        with pytest.raises(ValueError):
            security.validate_base_url(bad)


def test_run_checks_readonly_skips_stateful_connector_negative(monkeypatch):
    calls = []
    monkeypatch.setattr(security, "run_connector_json_checks", lambda *_args: calls.append("connector"))
    monkeypatch.setattr(security, "run_malformed_http_checks", lambda *_args: calls.append("malformed") or [])
    monkeypatch.setattr(security, "KNOWN_ROUTE_PATHS", ["/mcp/servers", "/mcp/tools"])

    def fake_request(_opener, url, _timeout, headers=None):
        if url.endswith("/health"):
            return 200, "", "{}"
        return 403 if "/mcp/" in url else 200, "", "{\"ok\":true}"

    monkeypatch.setattr(security, "_request", fake_request)
    checks = security.run_checks("http://127.0.0.1:1", timeout=1.0, owned_isolated=False)
    assert "connector" not in calls
    assert "malformed" in calls
    assert not any("/mcp/servers" in check.name and "Cookie 放行" in check.name for check in checks)
    assert any("只读模式跳过" in check.name and "/mcp/servers" in check.name for check in checks)


def test_occupied_port_precheck_rejects_existing_listener():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        port = listener.getsockname()[1]
        with pytest.raises(RuntimeError, match="占用"):
            security.ensure_port_available(port)


def test_health_identity_matches_only_expected_isolated_root():
    body = json.dumps({
        "root": r"C:\tmp\workspace",
        "project_root": r"C:\tmp\workspace",
        "server_root": r"C:\tmp\ui",
        "ui_root": r"C:\tmp\ui",
    })
    assert security.health_identity_matches(body, r"C:\tmp\workspace", r"C:\tmp\ui")
    assert not security.health_identity_matches(body, r"C:\tmp\other", r"C:\tmp\ui")
    assert not security.health_identity_matches(body, r"C:\tmp\workspace", r"C:\tmp\other")


def test_explicit_real_instance_integration_is_opt_in():
    """显式启用后才对真实/隔离 exe 做已知有效路由双向 HTTP 验证。"""
    base_url = os.environ.get("YUHENG_HTTP_SECURITY_BASE_URL", "").strip()
    if not base_url:
        pytest.skip("设置 YUHENG_HTTP_SECURITY_BASE_URL 且确认目标为隔离实例后才运行")
    base_url = security.validate_base_url(base_url)
    failures = [check for check in security.run_checks(base_url, owned_isolated=False) if not check.passed]
    assert not failures, "\n".join(f"{check.name}: {check.detail}" for check in failures)
