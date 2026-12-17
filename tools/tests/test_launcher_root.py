import http.server
import json
import os
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
LAUNCHER = REPO / "tools" / "launcher" / "Launcher.cs"
START_CMD = REPO / "start.cmd"
CSC = Path(r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe")


def norm(path):
    return os.path.normcase(os.path.normpath(str(path)))


class LauncherRootTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.name != "nt":
            raise unittest.SkipTest("Launcher.exe is Windows-only")
        if not CSC.is_file():
            raise unittest.SkipTest("Windows .NET Framework csc.exe is unavailable")
        cls.temp = tempfile.TemporaryDirectory(prefix="yuheng-launcher-root-test-")
        cls.temp_path = Path(cls.temp.name)
        cls.probe = cls.temp_path / "LauncherRootProbe.exe"
        source = cls.temp_path / "LauncherRootProbe.cs"
        source.write_text(
            "using System;\n"
            "using System.Reflection;\n"
            "internal static class LauncherRootProbe\n"
            "{\n"
            "    private static int Main(string[] args)\n"
            "    {\n"
            "        // Force UTF-8 output so non-ASCII paths are stable regardless of console code page\n"
            "        try { Console.OutputEncoding = new System.Text.UTF8Encoding(false); } catch { }\n"
            "        bool dbMode = args.Length > 1 && args[1] == \"db\";\n"
            "        bool healthMode = args.Length > 1 && args[1] == \"health\";\n"
            "        MethodInfo method = healthMode\n"
            "            ? typeof(Program).GetMethod(\"IsYuhengHealthJson\",\n"
            "                BindingFlags.Static | BindingFlags.NonPublic)\n"
            "            : dbMode\n"
            "            ? typeof(Program).GetMethod(\"SelectDatabasePath\",\n"
            "                BindingFlags.Static | BindingFlags.NonPublic, null,\n"
            "                new Type[] { typeof(string), typeof(string), typeof(string) }, null)\n"
            "            : typeof(Program).GetMethod(\n"
            "                \"FindRootFrom\", BindingFlags.Static | BindingFlags.NonPublic);\n"
            "        if (method == null)\n"
            "        {\n"
            "            Console.Error.WriteLine(dbMode ? \"MISSING SelectDatabasePath\" : \"MISSING FindRootFrom\");\n"
            "            return 3;\n"
            "        }\n"
            "        try\n"
            "        {\n"
            "            if (healthMode)\n"
            "            {\n"
            "                object healthy = method.Invoke(null, new object[] { args[2] });\n"
            "                Console.WriteLine((bool)healthy ? \"True\" : \"False\");\n"
            "                return 0;\n"
            "            }\n"
            "            if (!dbMode)\n"
            "            {\n"
            "                object root = method.Invoke(null, new object[] { args[0] });\n"
            "                Console.WriteLine((string)root ?? \"\");\n"
            "                return 0;\n"
            "            }\n"
            "            object db = method.Invoke(null, new object[] { args[2], args[3], args[4] });\n"
            "            Console.WriteLine((string)db ?? \"\");\n"
            "            FieldInfo fallback = typeof(Program).GetField(\n"
            "                \"_dbFallback\", BindingFlags.Static | BindingFlags.NonPublic);\n"
            "            FieldInfo notice = typeof(Program).GetField(\n"
            "                \"_dbNotice\", BindingFlags.Static | BindingFlags.NonPublic);\n"
            "            Console.WriteLine(fallback.GetValue(null));\n"
            "            Console.WriteLine((string)notice.GetValue(null) ?? \"\");\n"
            "            return 0;\n"
            "        }\n"
            "        catch (TargetInvocationException ex)\n"
            "        {\n"
            "            Console.Error.WriteLine(ex.InnerException);\n"
            "            return 2;\n"
            "        }\n"
            "    }\n"
            "}\n",
            encoding="ascii",
        )
        result = subprocess.run(
            [
                str(CSC),
                "/nologo",
                "/target:exe",
                "/codepage:65001",
                "/main:LauncherRootProbe",
                "/out:" + str(cls.probe),
                "/r:System.Windows.Forms.dll",
                "/r:System.Drawing.dll",
                "/r:System.Web.Extensions.dll",
                str(LAUNCHER),
                str(source),
            ],
            capture_output=True,
            text=True,
            encoding="mbcs",
            errors="replace",
            timeout=60,
        )
        if result.returncode != 0:
            raise AssertionError(
                "Launcher probe compilation failed:\n"
                + result.stdout
                + result.stderr
            )

    @classmethod
    def tearDownClass(cls):
        if hasattr(cls, "temp"):
            cls.temp.cleanup()

    def make_root(self, path, markers=(), start_cmd=False):
        app = path / "ui" / "app"
        app.mkdir(parents=True, exist_ok=True)
        (app / "index.html").write_text("<!doctype html>\n", encoding="ascii")
        for marker in markers:
            (path / marker).mkdir(parents=True, exist_ok=True)
        if start_cmd:
            (path / "start.cmd").write_bytes(b"@echo off\r\n")
        return path

    def find_root(self, base):
        result = subprocess.run(
            [str(self.probe), str(base)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=10,
        )
        self.assertEqual(
            result.returncode,
            0,
            "probe failed: " + result.stdout + result.stderr,
        )
        return result.stdout.strip()

    def assert_selected(self, base, expected):
        selected = self.find_root(base)
        self.assertEqual(norm(selected), norm(expected))

    def test_development_repository_beats_nearest_target_candidate(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            repo = Path(tmp) / "dev-repo"
            release = repo / "yuheng-daemon" / "target" / "release"
            # A UI copy and output/ in the intermediate directory must not win
            # merely because it is nearer and has one data marker.
            self.make_root(release, ["output"])
            self.make_root(
                repo, [".git", "deliverables", "output", "yuheng-daemon"]
            )
            self.assert_selected(release, repo)

    def test_target_demotion_prefers_nearest_nested_source_project(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            work = Path(tmp) / "work"
            nested = work / "nested-source"
            release = nested / "yuheng-daemon" / "target" / "release"
            self.make_root(release, ["output"])
            self.make_root(nested, ["yuheng-daemon", "deliverables"])
            # Outer work has a higher aggregate score (.git + deliverables
            # + output), but must not cross the nested repository boundary.
            self.make_root(work, [".git", "deliverables", "output"])
            self.assert_selected(release, nested)

    def test_start_cmd_inside_target_release_is_not_a_package_boundary(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            repo = Path(tmp) / "dev-repo"
            release = repo / "yuheng-daemon" / "target" / "release"
            self.make_root(release, ["output"], start_cmd=True)
            self.make_root(repo, [".git", "deliverables", "yuheng-daemon"])
            self.assert_selected(release, repo)

    def test_dist_stage_without_project_markers_does_not_jump_to_repo(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            repo = Path(tmp) / "repo"
            stage = repo / "dist" / "stage"
            self.make_root(stage)
            # A repo-root start.cmd is only two levels above stage. It must
            # not override the stage boundary when stage has no start.cmd.
            self.make_root(
                repo, [".git", "deliverables", "yuheng-daemon"], start_cmd=True
            )
            self.assert_selected(stage, stage)

    def test_dist_stage_with_data_markers_stays_in_stage(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            repo = Path(tmp) / "repo"
            stage = repo / "dist" / "stage"
            self.make_root(stage, ["deliverables", "output"])
            self.make_root(repo, [".git", "deliverables", "yuheng-daemon"])
            self.assert_selected(stage, stage)

    def test_portable_start_cmd_is_an_explicit_launch_boundary(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            outer = Path(tmp) / "outer"
            package = outer / "package"
            self.make_root(package, start_cmd=True)
            self.make_root(outer, [".git", "deliverables"])
            self.assert_selected(package, package)

    def test_nearest_marked_ordinary_project_beats_higher_outer_score(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            outer = Path(tmp) / "work"
            near = outer / "near"
            self.make_root(near, ["output"])
            self.make_root(outer, [".git", "deliverables"])
            self.assert_selected(near, near)

    def test_unmarked_nearest_ui_uses_only_marked_outer_project(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            outer = Path(tmp) / "work"
            near = outer / "near"
            self.make_root(near)
            self.make_root(outer, [".git", "deliverables"])
            self.assert_selected(near, outer)

    def test_unmarked_nearest_ui_still_uses_nearest_marked_ancestor(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            outer = Path(tmp) / "work"
            marked = outer / "marked"
            near = marked / "web"
            self.make_root(near)
            self.make_root(marked, ["output"])
            self.make_root(outer, [".git", "deliverables"])
            self.assert_selected(near, marked)

    def test_equal_marker_score_uses_nearest_candidate(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            outer = Path(tmp) / "work"
            near = outer / "near"
            self.make_root(near, ["deliverables"])
            self.make_root(outer, ["deliverables", "output"])
            # Outer has a higher score because output is an additional marker.
            # Use identical marker sets to exercise the distance tie-break.
            (outer / "output").rmdir()
            self.assert_selected(near, near)

    def test_pack_csc_references_system_web_extensions(self):
        pack = (REPO / "pack.ps1").read_text(encoding="utf-8-sig")
        self.assertIn("/r:System.Web.Extensions.dll", pack)

    def test_real_repository_stage_layout_when_present(self):
        stage = REPO / "dist" / "stage"
        if not (stage / "ui" / "app" / "index.html").is_file():
            self.skipTest("real dist/stage UI is not present")
        self.assert_selected(stage, stage)

    def test_unmarked_candidates_fall_back_to_nearest_original_root(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            outer = Path(tmp) / "work"
            near = outer / "near"
            self.make_root(near)
            self.make_root(outer)
            self.assert_selected(near, near)

    def select_db(self, root, local, temp):
        result = subprocess.run(
            [str(self.probe), str(root), "db", str(root), str(local), str(temp)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        lines = result.stdout.splitlines()
        self.assertEqual(len(lines), 3, result.stdout)
        return lines[0], lines[1] == "True", lines[2]

    def health_json(self, body):
        result = subprocess.run(
            [str(self.probe), "", "health", body],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result.stdout.strip() == "True"

    def test_health_identity_requires_strict_top_level_fields(self):
        valid = [
            '{"ok":true,"name":"yuheng-daemon","root":"x"}',
            ' { "ok" : true, "name" : "yuheng-daemon", "n": 1 } \r\n',
            '{"root":"x","name":"yuheng-daemon","ok":true}',
            '{"ok":true,"name":"yuheng-daemon","nested":{"ok":false}}',
        ]
        for body in valid:
            with self.subTest(body=body):
                self.assertTrue(self.health_json(body))

        invalid = [
            "",
            "not json",
            "<html>error</html>",
            '{"ok":true}',
            '{"name":"yuheng-daemon"}',
            '{"ok":false,"name":"yuheng-daemon"}',
            '{"ok":"true","name":"yuheng-daemon"}',
            '{"ok":1,"name":"yuheng-daemon"}',
            '{"ok":true,"name":"Yuheng-Daemon"}',
            '{"ok":true,"name":"yuheng-daemon-extra"}',
            '{"ok":true,"name":"x-yuheng-daemon"}',
            '{"ok":true,"name":"prefix-yuheng-daemon"}',
            '{"ok":true,"name":"yuheng-daemon","extra":}',
            '{"ok":true,"name":"yuheng-daemon"} trailing',
            '{"ok":true,"name":"yuheng-daemon"}{"ok":true,"name":"other"}',
            '{"outer":{"ok":true,"name":"yuheng-daemon"}}',
            '{"ok":false,"outer":{"ok":true,"name":"yuheng-daemon"}}',
            '{"ok":true,"name":"other","nested":{"name":"yuheng-daemon"}}',
            '[{"ok":true,"name":"yuheng-daemon"}]',
            'null',
        ]
        for body in invalid:
            with self.subTest(body=body):
                self.assertFalse(self.health_json(body))

    def test_database_prefers_project_runs(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            base = Path(tmp)
            root = base / "root"
            root.mkdir()
            selected, fallback, notice = self.select_db(
                root, base / "local", base / "temp"
            )
            self.assertEqual(norm(selected), norm(root / "runs" / "yuheng.db"))
            self.assertFalse(fallback)
            self.assertEqual(notice, "")

    def test_database_falls_back_to_localappdata_when_runs_is_a_file(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            base = Path(tmp)
            root = base / "root"
            root.mkdir()
            (root / "runs").write_text("not a directory", encoding="ascii")
            local = base / "local"
            selected, fallback, notice = self.select_db(
                root, local, base / "temp"
            )
            expected = local / "yuheng" / "yuheng.db"
            self.assertEqual(norm(selected), norm(expected))
            self.assertTrue(fallback)
            self.assertIn(str(expected), notice)
            self.assertTrue((root / "runs").is_file())

    def test_database_falls_back_to_temp_after_localappdata_failure(self):
        with tempfile.TemporaryDirectory(dir=self.temp_path) as tmp:
            base = Path(tmp)
            root = base / "root"
            root.mkdir()
            (root / "runs").write_text("not a directory", encoding="ascii")
            local = base / "local"
            local.mkdir()
            (local / "yuheng").write_text("not a directory", encoding="ascii")
            temp = base / "temp"
            selected, fallback, notice = self.select_db(root, local, temp)
            expected = temp / "yuheng" / "yuheng.db"
            self.assertEqual(norm(selected), norm(expected))
            self.assertTrue(fallback)
            self.assertIn(str(expected), notice)


class ReadmeContractTests(unittest.TestCase):
    def test_database_response_paths_and_direct_kernel_retry_wording(self):
        readme = (REPO / "README.md").read_text(encoding="utf-8")
        self.assertIn("`project.list`（HTTP `/projects`）的 `data.db_path`", readme)
        self.assertIn("`setup.state`（HTTP `/setup`）的 `data.db.path`", readme)
        self.assertIn("当前 `/health` 尚未提供 `db_path`", readme)
        self.assertIn("不是“先尝试打开 LOCALAPPDATA，失败后自动重试 TEMP”", readme)
        self.assertIn("主要来自 `fixtures/demo/`", readme)
        self.assertIn("`fixtures/graph/`、`fixtures/intake/`、`fixtures/whole_first/`", readme)


class StartCmdTests(unittest.TestCase):
    def test_ascii_crlf_and_existing_uncommitted_escapes_are_preserved(self):
        raw = START_CMD.read_bytes()
        self.assertTrue(all(byte < 128 for byte in raw), "start.cmd must be ASCII-only")
        self.assertEqual(raw.count(b"\n"), raw.count(b"\r\n"), "start.cmd must use CRLF")
        self.assertNotIn(b"\r\r\n", raw)
        text = raw.decode("ascii")
        self.assertIn(
            "rem Keep SQLite inside the project: if %LOCALAPPDATA%\\yuheng is not writable",
            text,
        )
        self.assertIn(
            "echo           build yuheng-daemon ^(it produces yuheng.exe + yuheng-drone.exe together^).",
            text,
        )
        self.assertIn('set "PORT=7420"', text)
        self.assertIn('serve --port %PORT% --root "%ROOT%"', text)

    def test_health_checks_use_powershell_not_curl(self):
        text = START_CMD.read_bytes().decode("ascii")
        self.assertIn("Invoke-WebRequest", text)
        self.assertIn("-UseBasicParsing", text)
        self.assertIn("-TimeoutSec 2", text)
        self.assertNotIn("curl -s -o nul", text)
        self.assertIn("call :probe_health", text)
        self.assertIn(":no_powershell", text)

    def test_project_database_and_explicit_fallbacks_are_documented_in_script(self):
        text = START_CMD.read_bytes().decode("ascii")
        self.assertIn('set "YUHENG_DB=%DB_DIR%\\yuheng.db"', text)
        self.assertIn("%LOCALAPPDATA%\\yuheng", text)
        self.assertIn("%TEMP%\\yuheng", text)
        self.assertIn("not writable", text.lower())


class _HealthHandler(http.server.BaseHTTPRequestHandler):
    mode = "yuheng"

    def do_GET(self):
        if self.path.split("?", 1)[0] != "/health":
            self.send_response(404)
            self.end_headers()
            return
        if self.mode == "down":
            self.send_response(503)
            self.end_headers()
            return
        if self.mode == "other":
            body = b'{"ok":true,"name":"not-yuheng"}'
        else:
            body = b'{"ok":true,"name":"yuheng-daemon"}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, fmt, *args):
        return


class FakeKernel:
    def __init__(self, root: Path, port: int, csc: Path, temp: Path):
        self.root = root
        self.port = port
        self.info = temp / ("kernel-" + str(port) + ".json")
        source = temp / ("fake-kernel-" + str(port) + ".cs")
        source.write_text(
            "using System;\n"
            "using System.IO;\n"
            "using System.Net;\n"
            "using System.Net.Sockets;\n"
            "using System.Text;\n"
            "using System.Threading;\n"
            "internal static class FakeKernel\n"
            "{\n"
            "    private static int Main(string[] args)\n"
            "    {\n"
            "        string info = Environment.GetEnvironmentVariable(\"FAKE_KERNEL_INFO\");\n"
            "        File.WriteAllText(info, \"{\\\"pid\\\":\" + System.Diagnostics.Process.GetCurrentProcess().Id +\n"
            "            \",\\\"db\\\":\" + Json(Environment.GetEnvironmentVariable(\"YUHENG_DB\")) +\n"
            "            \",\\\"args\\\":\" + Json(string.Join(\" \", args)) + \"}\");\n"
            "        int port = int.Parse(Environment.GetEnvironmentVariable(\"FAKE_KERNEL_PORT\"));\n"
            "        var listener = new TcpListener(IPAddress.Loopback, port);\n"
            "        listener.Start();\n"
            "        while (true)\n"
            "        {\n"
            "            using (var client = listener.AcceptTcpClient())\n"
            "            using (var stream = client.GetStream())\n"
            "            {\n"
            "                var request = new byte[4096];\n"
            "                stream.Read(request, 0, request.Length);\n"
            "                bool health = Encoding.ASCII.GetString(request).StartsWith(\"GET /health \");\n"
            "                string json = health ? \"{\\\"ok\\\":true,\\\"name\\\":\\\"yuheng-daemon\\\"}\" : \"not found\";\n"
            "                byte[] body = Encoding.UTF8.GetBytes(json);\n"
            "                string head = \"HTTP/1.1 \" + (health ? \"200 OK\" : \"404 Not Found\") +\n"
            "                    \"\\r\\nContent-Type: application/json\\r\\nContent-Length: \" + body.Length +\n"
            "                    \"\\r\\nConnection: close\\r\\n\\r\\n\";\n"
            "                byte[] headBytes = Encoding.ASCII.GetBytes(head);\n"
            "                stream.Write(headBytes, 0, headBytes.Length);\n"
            "                stream.Write(body, 0, body.Length);\n"
            "            }\n"
            "        }\n"
            "    }\n"
            "    private static string Json(string s)\n"
            "    {\n"
            "        if (s == null) return \"null\";\n"
            "        return \"\\\"\" + s.Replace(\"\\\\\", \"\\\\\\\\\").Replace(\"\\\"\", \"\\\\\\\"\") + \"\\\"\";\n"
            "    }\n"
            "}\n",
            encoding="ascii",
        )
        self.exe = root / "yuheng.exe"
        result = subprocess.run(
            [
                str(csc), "/nologo", "/target:exe", "/out:" + str(self.exe),
                str(source),
            ],
            capture_output=True,
            text=True,
            encoding="mbcs",
            errors="replace",
            timeout=60,
        )
        if result.returncode != 0:
            raise AssertionError(result.stdout + result.stderr)

    def stop(self):
        try:
            data = json.loads(self.info.read_text(encoding="ascii"))
            subprocess.run(
                ["taskkill.exe", "/PID", str(data["pid"]), "/T", "/F"],
                capture_output=True,
                timeout=10,
            )
        except (FileNotFoundError, json.JSONDecodeError, KeyError, OSError):
            pass

    def record(self):
        return json.loads(self.info.read_text(encoding="ascii"))


class StartCmdFullFlowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.name != "nt" or not CSC.is_file():
            raise unittest.SkipTest("Windows csc.exe is unavailable")
        cls.powershell = Path(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        )
        if not cls.powershell.is_file():
            raise unittest.SkipTest("Windows PowerShell is unavailable")
        cls.temp = tempfile.TemporaryDirectory(prefix="yuheng-full-cmd-")
        cls.temp_path = Path(cls.temp.name)

    @classmethod
    def tearDownClass(cls):
        if hasattr(cls, "temp"):
            cls.temp.cleanup()

    def free_port(self):
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            sock.bind(("127.0.0.1", 0))
            return sock.getsockname()[1]
        finally:
            sock.close()

    def make_package(self, name, with_curl_path):
        root = self.temp_path / name
        (root / "ui" / "app").mkdir(parents=True)
        (root / "ui" / "app" / "index.html").write_text("ok", encoding="ascii")
        port = self.free_port()
        kernel = FakeKernel(root, port, CSC, self.temp_path)
        self.addCleanup(kernel.stop)
        raw = START_CMD.read_bytes().decode("ascii").replace("\r\n", "\n")
        raw = raw.replace('set "PORT=7420"', 'set "PORT=%d"' % port)
        raw = raw.replace(
            'start "yuheng-daemon" /min "%EXE%" serve --port %PORT% --root "%ROOT%"',
            'start "yuheng-daemon" /min "%EXE%" serve --port %PORT% --root "%ROOT%" > "%ROOT%\\fake-kernel.log" 2>&1',
        )
        raw = raw.replace("start \"\" \"http://127.0.0.1:%PORT%/\"", "echo TEST_BROWSER_OPEN %PORT%")
        raw = raw.replace("ping -n 7 127.0.0.1 >nul", "rem test: skip final wait")
        raw = raw.replace("pause\n", "rem test: skip pause\n")
        if name == "fallback-db":
            (root / "runs").write_text("runs is intentionally a file", encoding="ascii")
        cmd = root / "start.cmd"
        cmd.write_bytes(raw.replace("\n", "\r\n").encode("ascii"))
        bin_dir = self.temp_path / (name + "-bin")
        bin_dir.mkdir()
        # Keep the standard batch/PATH helpers available without exposing
        # System32\curl.exe in the no-curl case.
        for tool in ("netstat.exe", "findstr.exe", "where.exe", "ping.exe"):
            source = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / tool
            if source.is_file():
                shutil.copy2(source, bin_dir / tool)
        if with_curl_path:
            shutil.copy2(r"C:\Windows\System32\curl.exe", bin_dir / "curl.exe")
        env = os.environ.copy()
        env["PATH"] = str(bin_dir) + ";" + str(self.powershell.parent)
        env["YUHENG_POWERSHELL"] = str(self.powershell)
        env["FAKE_KERNEL_INFO"] = str(kernel.info)
        env["FAKE_KERNEL_PORT"] = str(port)
        # Do not let the fallback probes touch the real user profile.
        env["LOCALAPPDATA"] = str(self.temp_path / (name + "-local"))
        env["TEMP"] = str(self.temp_path / (name + "-temp"))
        (self.temp_path / (name + "-temp")).mkdir(exist_ok=True)
        return cmd, env, kernel, root, port

    def run_flow(self, name, with_curl_path):
        cmd, env, kernel, root, port = self.make_package(name, with_curl_path)
        output = root / "start-output.log"
        with output.open("wb") as out:
            process = subprocess.Popen(
                ["cmd.exe", "/d", "/c", str(cmd)],
                cwd=str(root),
                env=env,
                stdout=out,
                stderr=subprocess.STDOUT,
            )
            try:
                returncode = process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)
                self.fail("start.cmd did not exit within 30s")
        text = output.read_bytes().decode("mbcs", errors="replace")
        self.assertEqual(returncode, 0, text)
        self.assertIn("TEST_BROWSER_OPEN %d" % port, text)
        record = kernel.record()
        self.assertIn("serve --port %d --root" % port, record["args"])
        self.assertIn(str(root), record["args"])
        expected_db = (
            self.temp_path / (name + "-local") / "yuheng" / "yuheng.db"
            if name == "fallback-db"
            else root / "runs" / "yuheng.db"
        )
        self.assertEqual(norm(record["db"]), norm(expected_db))
        return text

    def test_full_flow_with_curl_on_path(self):
        text = self.run_flow("with-curl", True)
        self.assertIn("curl:   found", text)

    def test_full_flow_without_curl_on_path(self):
        text = self.run_flow("without-curl", False)
        self.assertIn("curl:   NOT found", text)

    def test_full_flow_exposes_and_uses_database_fallback(self):
        text = self.run_flow("fallback-db", False)
        expected = self.temp_path / "fallback-db-local" / "yuheng" / "yuheng.db"
        self.assertIn("project database path unavailable; using:", text)
        self.assertIn(str(expected), text)


class StartCmdProbeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.name != "nt":
            raise unittest.SkipTest("start.cmd probes are Windows-only")
        cls.powershell = Path(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        )
        if not cls.powershell.is_file():
            raise unittest.SkipTest("Windows PowerShell is unavailable")
        cls.temp = tempfile.TemporaryDirectory(prefix="yuheng-cmd-probe-")
        cls.temp_path = Path(cls.temp.name)

    @classmethod
    def tearDownClass(cls):
        if hasattr(cls, "temp"):
            cls.temp.cleanup()

    def free_port(self):
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            sock.bind(("127.0.0.1", 0))
            return sock.getsockname()[1]
        finally:
            sock.close()

    def serve(self, mode):
        handler = type("Handler", (_HealthHandler,), {"mode": mode})
        httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        thread = threading.Thread(target=httpd.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(httpd.server_close)
        self.addCleanup(httpd.shutdown)
        return httpd.server_address[1]

    def extract_subroutine(self, name):
        text = START_CMD.read_bytes().decode("ascii").replace("\r\n", "\n")
        marker = "\n:" + name + "\n"
        marker_at = text.index(marker)
        start = marker_at + 1
        next_label = text.find("\n:", start + len(name) + 2)
        self.assertGreater(next_label, start)
        return text[start:next_label + 1]

    def run_probe(self, port, name="probe_health", ps_exe=None):
        script = self.temp_path / (name + "-" + str(time.time_ns()) + ".cmd")
        lines = [
            "@echo off",
            "setlocal enabledelayedexpansion",
            'set "PORT=%d"' % port,
            'set "PS_EXE=%s"' % (ps_exe or self.powershell),
        ]
        lines.extend(
            [
                "call :" + name,
                "set \"RC=%errorlevel%\"",
                'echo RC=%RC%',
                'if defined YUHENG_DB echo DB=%YUHENG_DB%',
                "exit /b %RC%",
                "",
            ]
        )
        body = self.extract_subroutine(name)
        script.write_bytes(("\n".join(lines) + body).replace("\n", "\r\n").encode("ascii"))
        env = os.environ.copy()
        env["PATH"] = str(self.temp_path / "empty-path")
        result = subprocess.run(
            ["cmd.exe", "/d", "/c", str(script)],
            capture_output=True,
            text=True,
            encoding="mbcs",
            errors="replace",
            env=env,
            timeout=30,
        )
        return result

    def test_health_probe_accepts_yuheng_without_curl(self):
        port = self.serve("yuheng")
        result = self.run_probe(port)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("RC=0", result.stdout)

    def test_health_probe_rejects_non_yuheng_http_200(self):
        port = self.serve("other")
        result = self.run_probe(port)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("RC=2", result.stdout)

    def test_health_probe_fails_when_endpoint_is_unavailable(self):
        port = self.free_port()
        result = self.run_probe(port)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("RC=1", result.stdout)

    def test_missing_powershell_is_an_explicit_error(self):
        script = self.temp_path / ("no-ps-" + str(time.time_ns()) + ".cmd")
        text = START_CMD.read_bytes().decode("ascii").replace("\r\n", "\n")
        start = text.index("\n:no_powershell\n") + 1
        body = text[start:]
        body = body.replace("pause\n", "rem pause removed for test\n")
        script.write_bytes(
            ("@echo off\n" + body).replace("\n", "\r\n").encode("ascii")
        )
        result = subprocess.run(
            ["cmd.exe", "/d", "/c", str(script)],
            capture_output=True,
            text=True,
            encoding="mbcs",
            errors="replace",
            timeout=10,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Windows PowerShell", result.stdout)
        self.assertIn("netstat alone cannot prove", result.stdout)

    def test_db_subroutine_selects_writable_project_directory(self):
        root = self.temp_path / ("db-root-" + str(time.time_ns()))
        root.mkdir()
        script = self.temp_path / ("db-probe-" + str(time.time_ns()) + ".cmd")
        text = START_CMD.read_bytes().decode("ascii").replace("\r\n", "\n")
        start = text.index("\n:prepare_db_dir\n") + 1
        end = text.index("\n:probe_health", start)
        body = text[start:end + 1]
        lines = [
            "@echo off",
            "setlocal enabledelayedexpansion",
            'set "DB_DIR=%s"' % (root / "runs"),
            "call :prepare_db_dir",
            'echo RC=%errorlevel%',
            'echo DB=%YUHENG_DB%',
            "exit /b 0",
            "",
            body,
        ]
        script.write_bytes("\n".join(lines).replace("\n", "\r\n").encode("ascii"))
        result = subprocess.run(
            ["cmd.exe", "/d", "/c", str(script)],
            capture_output=True,
            text=True,
            encoding="mbcs",
            errors="replace",
            timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("RC=0", result.stdout)
        self.assertIn("DB=" + str(root / "runs" / "yuheng.db"), result.stdout)
        self.assertTrue((root / "runs").is_dir())
        self.assertEqual(list((root / "runs").iterdir()), [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
