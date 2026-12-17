#requires -Version 5.1
<#
.SYNOPSIS
  Create a project-local Python venv and verify one dependency scenario.

.DESCRIPTION
  No system Python packages are uninstalled or upgraded. Python itself is never
  downloaded automatically. Default scenario is full (lineart + model3d + STEP).
  Use -Scenario lineart or model3d to avoid installing OCP/VTK.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Scenario lineart

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Python 3.11

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Interpreter D:\Python311\python.exe -Scenario full
#>
[CmdletBinding()]
param(
    [Alias("Profile")]
    [ValidateSet("full", "lineart", "model3d", "step", "core")]
    [string]$Scenario = "full",

    [ValidatePattern("^\d+\.\d+$")]
    [string]$Python = "3.11",

    [string]$Interpreter = "",
    [string]$Venv = ".venv",
    [switch]$AllowUnverified
)

$ErrorActionPreference = "Stop"
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    $OutputEncoding = [System.Text.UTF8Encoding]::new($false)
}
catch {
    # Older consoles may not allow changing encoding; Python still writes UTF-8 via env vars below.
}
$env:PYTHONUTF8 = "1"
$env:PYTHONIOENCODING = "utf-8"
$script:Root = Split-Path -Parent $PSScriptRoot
$script:PythonExe = ""
$script:PythonArgs = @()

function Get-SafeText {
    param([string]$Text)
    if ([string]::IsNullOrEmpty($Text)) { return "" }
    # Never echo URL userinfo or common credential fields from pip/index output.
    $safe = [regex]::Replace($Text, '(?i)(https?://)[^/\s@]+@', '$1***@')
    # Strip every query string/fragment from URLs: signed index URLs may carry
    # temporary credentials under vendor-specific parameter names.
    $safe = [regex]::Replace($safe, '(?i)(https?://[^\s?#]+)[?#][^\s]+', '${1}?***')
    $safe = [regex]::Replace($safe, '(?i)(token|password|passwd|secret|api[_-]?key)=([^\s&]+)', '$1=***')
    return $safe
}

function Invoke-Captured {
    param(
        [string]$FilePath,
        [string[]]$ArgumentList,
        [string]$Step,
        [int]$Tail = 60
    )
    Write-Host "[setup] $Step"
    $output = @()
    $exitCode = 1
    $previousEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    Push-Location $script:Root
    try {
        $output = & $FilePath @ArgumentList 2>&1 | ForEach-Object { $_.ToString() }
        $exitCode = $LASTEXITCODE
    }
    finally {
        Pop-Location
        $ErrorActionPreference = $previousEap
    }
    $safeOutput = @($output | ForEach-Object { Get-SafeText $_ })
    if ($exitCode -ne 0) {
        $shown = @($safeOutput | Select-Object -Last $Tail)
        if ($shown.Count -gt 0) { $shown | ForEach-Object { Write-Host $_ } }
        $joined = ($safeOutput -join "`n")
        $hint = "Check package pins, Python wheel availability, network/proxy/index access, and compiler requirements."
        if ($joined -match "No matching distribution|Could not find a version|ResolutionImpossible|Requires-Python") {
            $hint = "Package/version or Python compatibility failure: use Python 3.11 and inspect the first ERROR above; do not invent newer pins."
        }
        elseif ($joined -match "timed out|ReadTimeout|Connection|proxy|SSL|certificate|Network is unreachable") {
            $hint = "Network/proxy/index failure: verify access to the configured Python package index, then retry. No system package was removed."
        }
        elseif ($joined -match "Microsoft Visual C\+\+|Build Tools|building wheel for|error: command .* failed|meson|cmake") {
            $hint = "Build/toolchain failure: prefer a wheel for Python 3.11 x64; if none exists, install the required compiler or choose a verified wheel version."
        }
        throw "$Step failed with exit code $exitCode. $hint"
    }
    if ($safeOutput.Count -gt 0) {
        # Success output can be long; retain the final package/install summary.
        $shown = if ($safeOutput.Count -gt 25) { $safeOutput | Select-Object -Last 25 } else { $safeOutput }
        $shown | ForEach-Object { Write-Host $_ }
    }
}

function Get-Version {
    param([string]$FilePath, [string[]]$ArgumentList)
    Push-Location $script:Root
    try {
        $text = & $FilePath @ArgumentList -c "import sys; print('%d.%d.%d' % sys.version_info[:3])" 2>$null
        if ($LASTEXITCODE -ne 0) { return $null }
        return ($text | Select-Object -Last 1).ToString().Trim()
    }
    catch {
        return $null
    }
    finally {
        Pop-Location
    }
}

function Find-BasePython {
    if ($Interpreter) {
        $resolved = $Interpreter
        if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
            $cmd = Get-Command $Interpreter -ErrorAction SilentlyContinue
            if ($cmd) { $resolved = $cmd.Source }
        }
        if (-not $resolved) {
            throw "Interpreter not found: $Interpreter"
        }
        $version = Get-Version $resolved @()
        if (-not $version) { throw "Not a runnable Python interpreter: $Interpreter" }
        $script:PythonExe = $resolved
        $script:PythonArgs = @()
        return $version
    }

    $py = Get-Command py.exe -ErrorAction SilentlyContinue
    if ($py) {
        $version = Get-Version $py.Source @("-$Python")
        if ($version) {
            $script:PythonExe = $py.Source
            $script:PythonArgs = @("-$Python")
            return $version
        }
    }

    # Some machines have Python without the py launcher. Only accept an exact
    # major.minor match; never silently substitute 3.12/3.15 for requested 3.11.
    $pythonCmd = Get-Command python.exe -ErrorAction SilentlyContinue
    if ($pythonCmd) {
        $version = Get-Version $pythonCmd.Source @()
        $expectedPrefix = [string]$Python + "."
        if ($version -and $version.StartsWith($expectedPrefix, [System.StringComparison]::Ordinal)) {
            $script:PythonExe = $pythonCmd.Source
            $script:PythonArgs = @()
            return $version
        }
        if ($version) {
            Write-Host "[setup] python.exe is $version, but requested $Python; not substituting it."
        }
    }

    if ($Python -eq "3.11") {
        throw @"
Python 3.11 was not found. Install 64-bit Python 3.11 from https://www.python.org/downloads/release/python-3119/ (or another 3.11.x release), enable 'Add python.exe to PATH', then rerun:
  py -3.11 -m venv .venv
  powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Scenario $Scenario
No Python interpreter was downloaded or installed by this script. For standard-library-only scripts, Python 3.10+ can be used with -Scenario core and -Python 3.10.
"@
    }
    throw "Python $Python was not found. Install that exact x64 release, or pass -Interpreter C:\path\to\python.exe. No interpreter was downloaded automatically."
}

try {
    $baseVersion = Find-BasePython
    Write-Host "[setup] base interpreter: $script:PythonExe $($script:PythonArgs -join ' ') ($baseVersion)"

    $venvPath = if ([System.IO.Path]::IsPathRooted($Venv)) { $Venv } else { Join-Path $script:Root $Venv }
    $venvPython = if ($IsWindows -or $env:OS -eq "Windows_NT") {
        Join-Path $venvPath "Scripts\python.exe"
    } else {
        Join-Path $venvPath "bin/python"
    }

    if (-not (Test-Path -LiteralPath $venvPython -PathType Leaf)) {
        if (Test-Path -LiteralPath $venvPath) {
            throw "Venv path exists but has no Python executable: $venvPath. Choose another -Venv path or move it aside manually; this script never deletes it."
        }
        Write-Host "[setup] creating venv: $venvPath"
        Push-Location $script:Root
        try {
            & $script:PythonExe @script:PythonArgs -m venv $venvPath
            if ($LASTEXITCODE -ne 0) { throw "python -m venv failed (exit $LASTEXITCODE). Ensure venv module and write permission are available." }
        }
        finally { Pop-Location }
    }
    else {
        Write-Host "[setup] reusing existing venv: $venvPath"
    }

    $venvPython = (Resolve-Path -LiteralPath $venvPython).Path
    $venvVersion = Get-Version $venvPython @()
    if (-not $venvVersion) { throw "Venv Python is not runnable: $venvPython" }
    Write-Host "[setup] actual interpreter: $venvPython ($venvVersion)"

    if ($Scenario -ne "core") {
        Invoke-Captured $venvPython @("-m", "pip", "install", "--disable-pip-version-check", "--upgrade", "pip>=24.0,<26") "upgrade pip within tested major bounds"
        if ($Scenario -eq "full") {
            $requirements = Join-Path $script:Root "chain\requirements.lock"
            Invoke-Captured $venvPython @("-m", "pip", "install", "--disable-pip-version-check", "-r", $requirements) "install full locked requirements (includes OCP/VTK and scipy)"
        }
        else {
            Push-Location $script:Root
            try {
                $pins = @(& $venvPython "chain\env_lock.py" --profile $Scenario --print-requirements)
                if ($LASTEXITCODE -ne 0 -or $pins.Count -eq 0) { throw "Could not resolve profile requirements from chain/requirements.lock." }
            }
            finally { Pop-Location }
            $installArgs = @("-m", "pip", "install", "--disable-pip-version-check") + @($pins)
            Invoke-Captured $venvPython $installArgs "install $Scenario locked requirements: $($pins -join ', ')"
        }
        Invoke-Captured $venvPython @("-m", "pip", "check") "pip dependency consistency check" -Tail 30
    }
    else {
        Write-Host "[setup] core profile: no third-party packages installed; skipping pip install/check."
    }

    $smoke = switch ($Scenario) {
        "lineart" { "import cv2,numpy,PIL; assert hasattr(cv2,'ximgproc') and hasattr(cv2.ximgproc,'thinning'); print('cv2',cv2.__version__,'ximgproc.thinning OK')" }
        "model3d" { "import numpy,PIL,scipy; from scipy.spatial import cKDTree; print('numpy',numpy.__version__,'scipy',scipy.__version__,'PIL',PIL.__version__)" }
        "step" { "import OCP; import importlib.metadata as m; print('OCP',m.version('cadquery-ocp'))" }
        "full" { "import cv2,numpy,PIL,scipy,OCP; assert hasattr(cv2,'ximgproc') and hasattr(cv2.ximgproc,'thinning'); print('cv2',cv2.__version__,'ximgproc.thinning OK; numpy/scipy/PIL/OCP imports OK')" }
        default { "import sys; print('core standard-library profile OK', sys.version)" }
    }
    Invoke-Captured $venvPython @("-c", $smoke) "import smoke ($Scenario)" -Tail 20

    $lock = Join-Path $script:Root "chain\requirements.lock"
    $envArgs = @("chain\env_lock.py", "--strict", "--profile", $Scenario, "--lock", $lock, "--no-interpreters")
    if ($AllowUnverified) { $envArgs += "--allow-unverified" }
    Invoke-Captured $venvPython $envArgs "locked environment verification ($Scenario)" -Tail 80

    Write-Host "[setup] DONE: $venvPython ($venvVersion), scenario=$Scenario"
    Write-Host "[setup] Run scripts with this interpreter, or set YUHENG_PYTHON to its full path before starting yuheng."
    exit 0
}
catch {
    Write-Host ""
    Write-Host "[setup] FAILED: $(Get-SafeText $_.Exception.Message)"
    Write-Host "[setup] No system Python packages were uninstalled. If OpenCV distributions conflict, create a new venv with -Venv .venv-clean rather than overwriting the old one."
    exit 1
}
