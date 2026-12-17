# 打包发布：dist/Yuheng-<version>-win64.zip
#   powershell -ExecutionPolicy Bypass -File pack.ps1            # 程序包（约 6MB）
#   powershell -ExecutionPolicy Bypass -File pack.ps1 -WithData  # 连演示数据一起（300MB+）
param([switch]$WithData)
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$dist = Join-Path $root "dist"
$stage = Join-Path $dist "stage"
$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"

# 1) 版本号
$cargo = Get-Content (Join-Path $root "yuheng-daemon\Cargo.toml") -Raw
if ($cargo -notmatch '(?m)^version\s*=\s*"([^"]+)"') { throw "读不到 Cargo.toml 版本号" }
$version = $Matches[1]
Write-Host "[pack] version $version"

# 2) 编译内核
Push-Location (Join-Path $root "yuheng-daemon")
& powershell -ExecutionPolicy Bypass -File "build.ps1"
$code = $LASTEXITCODE
Pop-Location
if ($code -ne 0) { throw "内核编译失败（exit $code）" }

# 2.5) PC-35 轻量守卫：内核体积预算（yuheng.exe ≤ 5MB）
$kernelExe = Join-Path $root "yuheng-daemon\target\release\yuheng.exe"
$kernelMB = [math]::Round((Get-Item $kernelExe).Length / 1MB, 2)
if ($kernelMB -gt 5) { throw "yuheng.exe 体积 $kernelMB MB 超过预算 5MB（PC-35）" }
Write-Host "[pack] kernel size: $kernelMB MB / 5 MB budget"

# 3) 图标 + 启动器
& powershell -ExecutionPolicy Bypass -File (Join-Path $root "tools\make-ico.ps1")
$ico = Join-Path $root "ui\assets\app.ico"
if (-not (Test-Path $ico)) { throw "图标没生成: $ico" }

# 4) 组装
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

& $csc /nologo /target:winexe /codepage:65001 /out:"$stage\玉衡.exe" /win32icon:"$ico" `
  /r:System.Windows.Forms.dll /r:System.Drawing.dll /r:System.Web.Extensions.dll `
  (Join-Path $root "tools\launcher\Launcher.cs")
if ($LASTEXITCODE -ne 0) { throw "启动器编译失败" }

Copy-Item (Join-Path $root "yuheng-daemon\target\release\yuheng.exe") $stage
Copy-Item (Join-Path $root "yuheng-daemon\target\release\yuheng-drone.exe") $stage
Copy-Item (Join-Path $root "start.cmd") $stage
Copy-Item (Join-Path $root "skills.lock.json") $stage
# 合规文件随包分发（zip 根目录可见）
foreach ($legal in @("LICENSE", "THIRD_PARTY.md")) {
  $legalSrc = Join-Path $root $legal
  if (-not (Test-Path $legalSrc)) { throw "发布包缺少合规文件: $legal" }
  Copy-Item $legalSrc $stage
}
foreach ($d in @("ui", "chain", "docs", "spec", "fixtures", "skills")) {
  $src = Join-Path $root $d
  if (Test-Path $src) { Copy-Item $src (Join-Path $stage $d) -Recurse }
}
# three.js 的 LICENSE 随 ui 一起复制，必须在 ui 复制完成后校验。
if (-not (Test-Path (Join-Path $stage "ui\vendor\three\LICENSE"))) {
  throw "发布包缺少 ui\vendor\three\LICENSE"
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
  foreach ($pat in @("runs\yuheng.db", "runs\yuheng.db-wal", "runs\yuheng.db-shm")) {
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
  "ui\app\_restore", "ui\app\__pycache__", "ui\__pycache__",
  "runs\cleanup-backup",
  # 本地忽略的内部计划草稿与旧 UI 归档不随发布包分发
  "docs\superpowers", "docs\archive\assets", "docs\archive\ui-restore"
)
foreach ($rel in $devJunk) {
  $p = Join-Path $stage $rel
  if (Test-Path $p) { Remove-Item $p -Recurse -Force -ErrorAction SilentlyContinue }
}
if (-not (Test-Path (Join-Path $stage "ui\vendor\three\three.module.min.js")) -or
    -not (Test-Path (Join-Path $stage "ui\vendor\three\addons"))) {
  throw "缺少 ui\vendor\three（离线 3D 依赖：three.module.min.js + addons/）"
}
# P7：固件实验台、targets/schemas/runners 与内置技能必须显式入包；
# work/、固件二进制、任务/审批/密钥不属于发布证据包。
foreach ($rel in @(
  "ui\app\firmware.js", "ui\app\firmware.css",
  "chain\fwlab\targets", "chain\fwlab\schemas", "chain\fwlab\runners",
  "skills\firmware.verify.json", "skills.lock.json"
)) {
  if (-not (Test-Path (Join-Path $stage $rel))) { throw "发布包缺少固件实验台必需文件: $rel" }
}
foreach ($forbidden in @("work", "approvals", "keys", "tokens", "promo", "vibemotion")) {
  $hit = Get-ChildItem $stage -Recurse -Directory -Filter $forbidden -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($hit) { throw "发布包不得包含目录 $forbidden : $($hit.FullName)" }
}
# WP7：已移除的无人机样件/测试残留不得进入发布包（含 fixtures/demo/**/drone*、output/drone*、deliverables/drone*）
$stageFull = (Resolve-Path $stage).Path.TrimEnd('\')
$droneHits = @()
foreach ($f in (Get-ChildItem $stage -Recurse -Force -ErrorAction SilentlyContinue)) {
  $rel = $f.FullName.Substring($stageFull.Length).TrimStart('\') -replace '\\', '/'
  if ($rel -match '(?i)^fixtures/demo/(.+/)?drone' -or
      $rel -match '(?i)^fixtures/graph/drone' -or
      $rel -match '(?i)^output/drone' -or
      $rel -match '(?i)^deliverables/drone') {
    $droneHits += $rel
  }
}
if ($droneHits.Count -gt 0) { throw "发布包不得包含已移除的无人机样件数据: $($droneHits[0])" }
Get-ChildItem (Join-Path $stage "chain\fwlab") -Recurse -File -Include "*.pyc", "*.pyo", "*.bin", "*.elf", "*.hex" -ErrorAction SilentlyContinue |
  Remove-Item -Force -ErrorAction SilentlyContinue
# 全包缓存与编译临时文件不随发布：__pycache__、*.pyc/*.pyo、csc 的 *.TMP
Get-ChildItem $stage -Recurse -Directory -Filter "__pycache__" -ErrorAction SilentlyContinue |
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
foreach ($ext in @("*.pyc", "*.pyo", "*.TMP")) {
  Get-ChildItem $stage -Recurse -File -Filter $ext -ErrorAction SilentlyContinue |
    Remove-Item -Force -ErrorAction SilentlyContinue
}

# PC-40 离线演示快照（有 Python 时生成 stage\snapshot，无 Python 不影响程序包）
$pyCmd = Get-Command python -ErrorAction SilentlyContinue
if ($pyCmd) {
  & python (Join-Path $root "tools\export_snapshot.py") --out (Join-Path $stage "snapshot") | Out-Null
  if ($LASTEXITCODE -ne 0) { Write-Host "[pack] WARN: 离线快照导出失败（不影响程序包）" }
} else {
  Write-Host "[pack] WARN: 未找到 python，跳过离线快照（dist\snapshot 可单独生成）"
}

# PC-35 发布包内不得含模型权重（*.gguf/*.bin/*.onnx 等）
$weightFiles = @()
foreach ($ext in @("*.gguf", "*.ggml", "*.bin", "*.onnx", "*.pt", "*.pth", "*.safetensors", "*.tflite")) {
  $weightFiles += Get-ChildItem $stage -Recurse -File -Filter $ext -ErrorAction SilentlyContinue
}
if ($weightFiles.Count -gt 0) {
  throw "发布包内发现模型权重文件（PC-35 禁止）：$($weightFiles[0].FullName)"
}

# 5) 压缩 + 校验
Get-ChildItem $stage -Recurse -Directory -Filter "__pycache__" -ErrorAction SilentlyContinue |
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
Get-ChildItem $stage -Recurse -File -Include "*.pyc", "*.pdb" -ErrorAction SilentlyContinue |
  Remove-Item -Force -ErrorAction SilentlyContinue
$name = "Yuheng-$version-win64"
if ($WithData) { $name += "-withdata" }
$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -CompressionLevel Optimal
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash
"$hash  $name.zip" | Set-Content (Join-Path $dist "$name.zip.sha256") -Encoding ASCII

$mb = [math]::Round((Get-Item $zip).Length / 1MB, 1)
Write-Host "[pack] done: $zip ($mb MB)"
Write-Host "[pack] sha256: $hash"

# PC-35 体积清单（随 dist 输出，不进 zip）
$sizes = @()
$sizes += "Yuheng $version win64 size manifest ($(Get-Date -Format 'yyyy-MM-dd HH:mm:ss'))"
$sizes += ("sha256  {0}  {1}.zip" -f $hash, $name)
$sizes += ""
foreach ($f in @("yuheng.exe", "yuheng-drone.exe", "玉衡.exe")) {
  $p = Join-Path $stage $f
  if (Test-Path $p) {
    $sz = [math]::Round((Get-Item $p).Length / 1MB, 2)
    $note = if ($f -eq "yuheng.exe") { " (budget 5MB)" } else { "" }
    $sizes += ("{0,-22} {1,8} MB{2}" -f $f, $sz, $note)
  }
}
$sizes += ""
foreach ($d in @("ui", "chain", "docs", "spec", "fixtures", "tools", "runs")) {
  $p = Join-Path $stage $d
  if (Test-Path $p) {
    $s = Get-ChildItem $p -Recurse -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum
    $sizes += ("{0,-22} {1,8} MB  ({2} files)" -f ($d + "/"), [math]::Round($s.Sum / 1MB, 2), $s.Count)
  }
}
$sizes += ""
$sizes += ("{0,-22} {1,8} MB" -f "$name.zip", $mb)
$sizePath = Join-Path $dist "$name.sizes.txt"
$sizes | Set-Content -Path $sizePath -Encoding UTF8
Write-Host "[pack] sizes: $sizePath"
