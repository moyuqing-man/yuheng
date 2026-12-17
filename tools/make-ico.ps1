# Generate the Yuheng app icon (Big Dipper + highlighted Yuheng star + armillary rings).
# Usage: powershell -ExecutionPolicy Bypass -File tools\make-ico.ps1
# Outputs: ui\assets\yuheng-icon.png (256px) and multi-size ui\assets\app.ico
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$root = Split-Path -Parent $PSScriptRoot
$assets = Join-Path $root "ui\assets"
if (-not (Test-Path $assets)) { New-Item -ItemType Directory -Force -Path $assets | Out-Null }
$pngOut = Join-Path $assets "yuheng-icon.png"
$icoOut = Join-Path $assets "app.ico"

# Star layout in a 256x256 design space: the Big Dipper bowl + handle.
# Index 4 is Yuheng (the 5th star, highlighted in gold).
$stars = @(
  @(58, 78, 7.5, 0),    # 0 Dubhe / TianShu
  @(52, 126, 7.5, 0),   # 1 Merak / TianXuan
  @(100, 142, 7.5, 0),  # 2 Phecda / TianJi
  @(116, 98, 7.5, 0),   # 3 Megrez / TianQuan
  @(160, 84, 13.0, 1),  # 4 Alioth / YuHeng (highlight)
  @(198, 58, 7.0, 0),   # 5 Mizar / KaiYang
  @(214, 100, 6.5, 0)   # 6 Alkaid / YaoGuang
)
$edges = @(@(0, 1), @(1, 2), @(2, 3), @(3, 0), @(3, 4), @(4, 5), @(5, 6))

function New-YuhengBitmap([int]$size) {
  $s = $size / 256.0
  $bmp = New-Object System.Drawing.Bitmap $size, $size
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
  $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
  $g.Clear([System.Drawing.Color]::Transparent)

  # Rounded square background with night-sky gradient
  $r = 56.0 * $s
  $path = New-Object System.Drawing.Drawing2D.GraphicsPath
  $d = $r * 2.0
  $path.AddArc(0, 0, $d, $d, 180, 90)
  $path.AddArc($size - $d, 0, $d, $d, 270, 90)
  $path.AddArc($size - $d, $size - $d, $d, $d, 0, 90)
  $path.AddArc(0, $size - $d, $d, $d, 90, 90)
  $path.CloseFigure()
  $rect = New-Object System.Drawing.RectangleF 0, 0, $size, $size
  $bg = New-Object System.Drawing.Drawing2D.LinearGradientBrush $rect, ([System.Drawing.Color]::FromArgb(255, 22, 34, 60)), ([System.Drawing.Color]::FromArgb(255, 7, 10, 18)), 90.0
  $g.FillPath($bg, $path)

  # Armillary rings (ancient Yuheng instrument hint)
  $cx = 128.0 * $s
  $cy = 128.0 * $s
  $penOuter = New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(78, 143, 184, 255)), ([float](2.4 * $s))
  $g.DrawEllipse($penOuter, [float]($cx - 98 * $s), [float]($cy - 98 * $s), [float](196 * $s), [float](196 * $s))
  $penInner = New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(46, 143, 184, 255)), ([float](1.6 * $s))
  $penInner.DashStyle = [System.Drawing.Drawing2D.DashStyle]::Dash
  $g.DrawEllipse($penInner, [float]($cx - 76 * $s), [float]($cy - 76 * $s), [float](152 * $s), [float](152 * $s))

  # Constellation lines
  $linePen = New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(165, 143, 184, 255)), ([float](3.2 * $s))
  $linePen.StartCap = [System.Drawing.Drawing2D.LineCap]::Round
  $linePen.EndCap = [System.Drawing.Drawing2D.LineCap]::Round
  foreach ($e in $edges) {
    $a = $stars[$e[0]]
    $b = $stars[$e[1]]
    $g.DrawLine($linePen, [float]($a[0] * $s), [float]($a[1] * $s), [float]($b[0] * $s), [float]($b[1] * $s))
  }

  # Stars
  foreach ($st in $stars) {
    $x = [float]($st[0] * $s)
    $y = [float]($st[1] * $s)
    $rad = [float]($st[2] * $s)
    if ($st[3] -eq 1) {
      $glow1 = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(55, 255, 214, 107))
      $g.FillEllipse($glow1, [float]($x - $rad * 2.5), [float]($y - $rad * 2.5), [float]($rad * 5.0), [float]($rad * 5.0))
      $glow2 = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(110, 255, 214, 107))
      $g.FillEllipse($glow2, [float]($x - $rad * 1.6), [float]($y - $rad * 1.6), [float]($rad * 3.2), [float]($rad * 3.2))
      $gold = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255, 255, 222, 128))
      $g.FillEllipse($gold, [float]($x - $rad), [float]($y - $rad), [float]($rad * 2.0), [float]($rad * 2.0))
      $spark = New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(210, 255, 238, 180)), ([float](1.8 * $s))
      $g.DrawLine($spark, [float]($x - $rad * 2.0), $y, [float]($x + $rad * 2.0), $y)
      $g.DrawLine($spark, $x, [float]($y - $rad * 2.0), $x, [float]($y + $rad * 2.0))
    } else {
      $brush = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(240, 204, 222, 255))
      $g.FillEllipse($brush, [float]($x - $rad), [float]($y - $rad), [float]($rad * 2.0), [float]($rad * 2.0))
    }
  }
  $g.Dispose()
  return $bmp
}

# 256px PNG master
$master = New-YuhengBitmap 256
$master.Save($pngOut, [System.Drawing.Imaging.ImageFormat]::Png)
$master.Dispose()

# Multi-size ICO (PNG-compressed frames)
$sizes = @(16, 24, 32, 48, 64, 128, 256)
$blobs = @()
foreach ($sz in $sizes) {
  $b = New-YuhengBitmap $sz
  $ms = New-Object System.IO.MemoryStream
  $b.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
  $b.Dispose()
  $blobs += , $ms.ToArray()
  $ms.Dispose()
}
$fs = [System.IO.File]::Create($icoOut)
$bw = New-Object System.IO.BinaryWriter($fs)
$bw.Write([UInt16]0)
$bw.Write([UInt16]1)
$bw.Write([UInt16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
  $sz = $sizes[$i]
  $dim = if ($sz -ge 256) { 0 } else { $sz }
  $bw.Write([Byte]$dim)
  $bw.Write([Byte]$dim)
  $bw.Write([Byte]0)
  $bw.Write([Byte]0)
  $bw.Write([UInt16]1)
  $bw.Write([UInt16]32)
  $bw.Write([UInt32]$blobs[$i].Length)
  $bw.Write([UInt32]$offset)
  $offset += $blobs[$i].Length
}
foreach ($blob in $blobs) { $bw.Write($blob) }
$bw.Close()
$fs.Close()

Write-Host "[make-ico] generated $pngOut ($((Get-Item $pngOut).Length) bytes)"
Write-Host "[make-ico] generated $icoOut ($((Get-Item $icoOut).Length) bytes)"
