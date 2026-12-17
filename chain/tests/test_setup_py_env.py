# -*- coding: utf-8 -*-
"""setup_py_env.ps1 缺 Python 分支的离线 PowerShell 回归测试。"""
from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "setup_py_env.ps1"
POWERSHELL = shutil.which("powershell.exe") if os.name == "nt" else None


@unittest.skipUnless(POWERSHELL and SCRIPT.is_file(), "Windows PowerShell and setup script required")
class SetupPythonPs1Test(unittest.TestCase):
    def run_with_mock_python(self, requested: str | None) -> subprocess.CompletedProcess:
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        root = Path(td.name)
        fake_python = root / "python.cmd"
        # Get-Version 只检查 stdout 与退出码；无需复制/下载真实 Python。
        fake_python.write_text("@echo Python 3.12.7\r\n", encoding="ascii")
        env = os.environ.copy()
        env.update({
            "WP12_TEST_SCRIPT": str(SCRIPT),
            "WP12_TEST_PYTHON": str(fake_python),
            "WP12_TEST_VENV": str(root / ".venv"),
        })
        args = "" if requested is None else f"-Python {requested}"
        command = rf"""
function global:Get-Command {{
    [CmdletBinding()]
    param([string]$Name, [Parameter(ValueFromRemainingArguments=$true)]$Rest)
    if ($Name -eq 'py.exe') {{ return $null }}
    if ($Name -eq 'python.exe') {{
        return [pscustomobject]@{{ Source = $env:WP12_TEST_PYTHON }}
    }}
    Microsoft.PowerShell.Core\Get-Command -Name $Name @Rest
}}
& $env:WP12_TEST_SCRIPT -Scenario core {args} -Venv $env:WP12_TEST_VENV
exit $LASTEXITCODE
"""
        return subprocess.run(
            [POWERSHELL, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
             "-Command", command],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            env=env,
            timeout=60,
        )

    def test_python_39_missing_gives_install_guidance_not_type_error(self) -> None:
        proc = self.run_with_mock_python("3.9")
        combined = (proc.stdout or "") + (proc.stderr or "")
        self.assertNotEqual(proc.returncode, 0, combined)
        self.assertIn("Python 3.9 was not found", combined)
        self.assertIn("-Interpreter", combined)
        self.assertNotIn("op_Addition", combined)
        self.assertNotIn("Cannot convert", combined)

    def test_default_311_missing_gives_download_and_rerun_guidance(self) -> None:
        proc = self.run_with_mock_python(None)
        combined = (proc.stdout or "") + (proc.stderr or "")
        self.assertNotEqual(proc.returncode, 0, combined)
        self.assertIn("Python 3.11 was not found", combined)
        self.assertIn("python.org/downloads", combined)
        self.assertIn("No Python interpreter was downloaded", combined)
        self.assertNotIn("op_Addition", combined)


if __name__ == "__main__":
    unittest.main()
