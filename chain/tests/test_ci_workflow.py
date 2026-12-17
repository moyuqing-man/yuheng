# -*- coding: utf-8 -*-
"""CI 关键原生命令退出码与 OCP 验证口径的静态回归测试。"""
from __future__ import annotations

import importlib.util
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CI = ROOT / ".github" / "workflows" / "ci.yml"
START_CMD = ROOT / "start.cmd"

try:
    import yaml
except ImportError:  # PyYAML 不是运行链依赖；本机有则执行完整静态检查。
    yaml = None


NATIVE_RE = re.compile(
    r"^\s*(?:\$\w+\s*=\s*@\(\s*)?(?:python|python3|py|node|cargo)\b.*"
    r"(?:-m\s+pip\s+install|-m\s+pip\s+check|env_lock\.py|"
    r"-m\s+pytest|-m\s+unittest|compileall|smoke_serve\.py|"
    r"http_security_smoke\.py|check_weights\.py|check_brand\.py|"
    r"--check|firmware\.test\.js)",
    re.IGNORECASE,
)


@unittest.skipUnless(yaml is not None, "PyYAML required for CI structural test")
class CiWorkflowTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.doc = yaml.safe_load(CI.read_text(encoding="utf-8"))

    def test_every_critical_native_command_has_immediate_exit_guard(self) -> None:
        offenders = []
        checked = 0
        for job_name, job in self.doc["jobs"].items():
            for step in job.get("steps", []):
                run = step.get("run")
                if not run or step.get("shell") != "pwsh":
                    continue
                lines = run.splitlines()
                for index, line in enumerate(lines):
                    if not NATIVE_RE.match(line):
                        continue
                    checked += 1
                    following = [x.strip() for x in lines[index + 1:] if x.strip()]
                    guard = following[0] if following else ""
                    if guard != "if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }":
                        offenders.append(f"{job_name}/{step.get('name')}: {line.strip()}")
        self.assertGreaterEqual(checked, 20)
        self.assertEqual(offenders, [])

    def test_ocp_job_is_explicitly_import_smoke_not_step_e2e(self) -> None:
        job = self.doc["jobs"]["python-step-ocp-optional"]
        text = job["name"] + " " + " ".join(
            str(step.get("name", "")) for step in job["steps"]
        )
        self.assertIn("import smoke", text.lower())
        self.assertIn("no step e2e", text.lower())
        self.assertTrue(job["continue-on-error"])

    def test_latest_python_warning_does_not_claim_step_311_verified(self) -> None:
        job = self.doc["jobs"]["python-latest-informational"]
        text = " ".join(str(step.get("run", "")) for step in job["steps"])
        self.assertIn("3.11 is only the Python compatibility baseline", text)
        self.assertIn("no clean OCP install", text)
        self.assertIn("real STEP export/reimport/PMI E2E", text)
        self.assertNotIn("STEP support remains verified on 3.11", text)

    def test_start_cmd_step_wording_and_ascii_crlf_guard(self) -> None:
        data = START_CMD.read_bytes()
        self.assertEqual(sum(byte > 127 for byte in data), 0)
        text = data.decode("ascii")
        self.assertEqual(text.count("\n"), text.count("\r\n"))
        self.assertIn("STEP: Python 3.11 compatibility baseline only", text)
        self.assertIn("OCP/STEP clean install and real export/reimport/PMI E2E not verified", text)
        self.assertNotIn("lineart/model/STEP: 3.11 verified", text)


if __name__ == "__main__":
    unittest.main()
