# 编译 yuheng-daemon：自动挂上 MSVC 的 link.exe 与 LIB 路径
# 用法：powershell -ExecutionPolicy Bypass -File .\build.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Path

$cargo = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
if (-not (Test-Path $cargo)) { $cargo = "cargo" }

$vswhere = "C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $vswhere) {
    $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($vs) {
        $msvcRoot = Join-Path $vs "VC\Tools\MSVC"
        if (Test-Path $msvcRoot) {
            $msvc = Get-ChildItem $msvcRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
            if ($msvc) {
                $env:PATH = (Join-Path $msvc.FullName "bin\Hostx64\x64") + ";" + $env:PATH
                $sdkRoot = "C:\Program Files (x86)\Windows Kits\10\Lib"
                if (Test-Path $sdkRoot) {
                    $sdk = Get-ChildItem $sdkRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
                    if ($sdk) {
                        $env:LIB = (Join-Path $msvc.FullName "lib\x64") + ";" +
                                   (Join-Path $sdk.FullName "ucrt\x64") + ";" +
                                   (Join-Path $sdk.FullName "um\x64") + ";" + $env:LIB
                    }
                }
            }
        }
    }
}

Push-Location $root
try {
    & $cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    & $cargo test
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    Pop-Location
}
