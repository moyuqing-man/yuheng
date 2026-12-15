# 打包发布：dist/Tuzhu-ATLAS4-<version>-win64.zip
#   powershell -ExecutionPolicy Bypass -File pack.ps1            # 程序包（约 6MB）
#   powershell -ExecutionPolicy Bypass -File pack.ps1 -WithData  # 连演示数据一起（300MB+）
param([switch]$WithData)
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$dist = Join-Path $root "dist"
$stage = Join-Path $dist "stage"
$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"

# 1) 版本号
$cargo = Get-Content (Join-Path $root "tuzhu-daemon\Cargo.toml") -Raw
if ($cargo -notmatch '(?m)^version\s*=\s*"([^"]+)"') { throw "读不到 Cargo.toml 版本号" }
$version = $Matches[1]
Write-Host "[pack] version $version"

# 2) 编译内核
Push-Location (Join-Path $root "tuzhu-daemon")
& powershell -ExecutionPolicy Bypass -File "build.ps1"
$code = $LASTEXITCODE
Pop-Location
if ($code -ne 0) { throw "内核编译失败（exit $code）" }

# 3) 图标 + 启动器
& powershell -ExecutionPolicy Bypass -File (Join-Path $root "tools\make-ico.ps1")
$ico = Join-Path $root "ui\assets\app.ico"
if (-not (Test-Path $ico)) { throw "图标没生成: $ico" }

# 4) 组装
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

& $csc /nologo /target:winexe /codepage:65001 /out:"$stage\图铸.exe" /win32icon:"$ico" `
  /r:System.Windows.Forms.dll /r:System.Drawing.dll (Join-Path $root "tools\launcher\Launcher.cs")
if ($LASTEXITCODE -ne 0) { throw "启动器编译失败" }

Copy-Item (Join-Path $root "tuzhu-daemon\target\release\tuzhu.exe") $stage
Copy-Item (Join-Path $root "tuzhu-daemon\target\release\tuzhu-drone.exe") $stage
Copy-Item (Join-Path $root "start.cmd") $stage
foreach ($d in @("ui", "chain", "docs", "spec")) {
  $src = Join-Path $root $d
  if (Test-Path $src) { Copy-Item $src (Join-Path $stage $d) -Recurse }
}
# 沙箱二进制模拟适配器（sandbox.emulate 运行时需要）
$sbx = Join-Path $root "tools\sandbox"
if (Test-Path $sbx) {
  New-Item -ItemType Directory -Force -Path (Join-Path $stage "tools") | Out-Null
  Copy-Item $sbx (Join-Path $stage "tools\sandbox") -Recurse
}

if ($WithData) {
  Write-Host "[pack] copying demo data (may take a while)..."
  foreach ($d in @("deliverables", "runs", "output")) {
    $src = Join-Path $root $d
    if (Test-Path $src) { Copy-Item $src (Join-Path $stage $d) -Recurse }
  }
  # 个人运行痕迹不随包分发：会话库、对话记录、临时运行目录
  foreach ($pat in @("runs\tuzhu.db", "runs\tuzhu.db-wal", "runs\tuzhu.db-shm")) {
    $p = Join-Path $stage $pat
    if (Test-Path $p) { Remove-Item $p -Force -ErrorAction SilentlyContinue }
  }
  $agentState = Join-Path $stage "runs\agent"
  if (Test-Path $agentState) {
    Get-ChildItem $agentState -File -Include "*.json", "*.jsonl" -Recurse -ErrorAction SilentlyContinue |
      Remove-Item -Force -ErrorAction SilentlyContinue
  }
} else {
  # 不带动数据时也建一个空 runs：start.cmd / 启动器默认把 SQLite 放这里
  New-Item -ItemType Directory -Force -Path (Join-Path $stage "runs") | Out-Null
}

# 开发期残留不进包：旧版界面、一次性脚本、备份目录
$devJunk = @(
  "ui\app\index_backup.html", "ui\app\index_new.html",
  "ui\app\_old_script.js", "ui\app\_final_check.js", "ui\app\_tmp_check.js", "ui\app\_check.js",
  "ui\app\_restore", "ui\app\__pycache__", "ui\__pycache__"
)
foreach ($rel in $devJunk) {
  $p = Join-Path $stage $rel
  if (Test-Path $p) { Remove-Item $p -Recurse -Force -ErrorAction SilentlyContinue }
}
if (-not (Test-Path (Join-Path $stage "ui\vendor\three\three.min.js"))) {
  throw "缺少 ui\vendor\three（离线 3D 依赖），先执行一次本地化下载"
}

# 5) 压缩 + 校验
Get-ChildItem $stage -Recurse -Directory -Filter "__pycache__" -ErrorAction SilentlyContinue |
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
Get-ChildItem $stage -Recurse -File -Include "*.pyc", "*.pdb" -ErrorAction SilentlyContinue |
  Remove-Item -Force -ErrorAction SilentlyContinue
$name = "Tuzhu-ATLAS4-$version-win64"
if ($WithData) { $name += "-withdata" }
$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -CompressionLevel Optimal
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash
"$hash  $name.zip" | Set-Content (Join-Path $dist "$name.zip.sha256") -Encoding ASCII

$mb = [math]::Round((Get-Item $zip).Length / 1MB, 1)
Write-Host "[pack] done: $zip ($mb MB)"
Write-Host "[pack] sha256: $hash"
