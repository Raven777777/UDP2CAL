<#
.SYNOPSIS
    从上游源码重建 vendor/libwdi/x86_64/libwdi.dll（可复现，供 LGPL 合规与升级）。
.NOTES
    需要 Visual Studio（含 MSVC 工具集）+ Windows SDK。脚本会自动探测工具集版本并
    施加 vendor/libwdi/README.md 里记录的 embedder_files.h 裁剪。
#>
param([string]$WorkDir = "$env:TEMP\libwdi-build")
$ErrorActionPreference = 'Stop'
# 本脚本位于 scripts/deps/，仓库根要往上两层
$repo = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$out  = Join-Path $repo 'vendor\libwdi\x86_64\libwdi.dll'

# ---- MSBuild / 工具集探测 ----
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw "找不到 vswhere（未安装 Visual Studio？）" }
$vsPath = & $vswhere -latest -products * -property installationPath
$msb = Join-Path $vsPath 'MSBuild\Current\Bin\MSBuild.exe'
$toolsetDir = Get-ChildItem (Join-Path $vsPath 'MSBuild\Microsoft\VC') -Directory | Sort-Object Name | Select-Object -Last 1
$toolsets = Get-ChildItem (Join-Path $toolsetDir.FullName 'Platforms\x64\PlatformToolsets') -Directory -ErrorAction SilentlyContinue
$toolset = ($toolsets | Select-Object -Last 1).Name
if (-not $toolset) { throw "找不到 x64 PlatformToolset" }
Write-Host "使用 MSBuild=$msb  PlatformToolset=$toolset"

# ---- 拉源码 ----
if (-not (Test-Path (Join-Path $WorkDir 'libwdi.sln'))) {
    git clone --depth 1 https://github.com/pbatard/libwdi $WorkDir
}
$lib = Join-Path $WorkDir 'libwdi'

# ---- 裁剪嵌入资源（Windows Kits 8.0 / libusb0 / libusbK 本机不存在）----
$emb = Join-Path $lib 'embedder_files.h'
$lines = [IO.File]::ReadAllLines($emb)
if ($lines -match 'WDK_DIR') {
    $start = -1; $common = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match 'struct emb embeddable_fixed\[\] = \{') { $start = $i }
        if ($start -ge 0 -and $lines[$i] -match '^// Common files') { $common = $i; break }
    }
    if ($start -lt 0 -or $common -lt 0) { throw "embedder_files.h 结构变化，请人工确认裁剪点" }
    $hook = @(
        '// UDP2CAL 裁剪：只保留 WinUSB 公共资源（见 vendor/libwdi/README.md）'
    )
    $new = @($lines[0..$start]) + $hook + @($lines[$common..($lines.Count - 1)])
    [IO.File]::WriteAllLines($emb, $new)
    Write-Host "已裁剪 embedder_files.h"
}

# ---- 构建：先编辅助程序（作为项目引用的可执行文件），再编 DLL ----
function Build($proj, $platform, $targets = @()) {
    $args = @($proj, "/p:Configuration=Release", "/p:Platform=$platform", "/p:PlatformToolset=$toolset", '/v:m', '/nologo')
    if ($targets.Count -gt 0) { $args += "/t:$($targets -join ',')" }
    & $msb @args
    if ($LASTEXITCODE) { throw "构建失败: $proj ($platform)" }
}
Build (Join-Path $lib '.msvc\embedder.vcxproj') 'Win32'
Build (Join-Path $lib '.msvc\installer_x86.vcxproj') 'Win32'
Build (Join-Path $lib '.msvc\installer_x64.vcxproj') 'x64'
Build (Join-Path $lib '.msvc\installer_arm64.vcxproj') 'ARM64'

# INSTALLER_PATH_* 指向仓库根的 Win32/x64/arm64 目录，先把产物放好
foreach ($pair in @(@('Win32', 'Win32'), @('x64', 'x64'), @('ARM64', 'arm64'))) {
    $from = Join-Path $lib ".msvc\$($pair[0])\Release\helper"
    $to = Join-Path $WorkDir "$($pair[1])\Release\helper"
    New-Item -ItemType Directory -Force -Path $to | Out-Null
    Get-ChildItem $from -Filter '*.exe' -ErrorAction SilentlyContinue | Copy-Item -Destination $to -Force
}

# DLL 项目引用了 x86/arm64 项目（无法跨平台配置），这里去掉引用，改为直接用已编好的 exe 嵌入
$dllProj = Join-Path $lib '.msvc\libwdi_dll.vcxproj'
$pl = [IO.File]::ReadAllLines($dllProj)
if ($pl -match '<ProjectReference') {
    $s = ($pl | Select-String -Pattern '<ItemGroup>' -Context 0,1 | Where-Object { $_.Context.PostContext -match 'ProjectReference' } | Select-Object -First 1).LineNumber - 1
    $e = $s
    while ($pl[$e] -notmatch '</ItemGroup>') { $e++ }
    $pl = @($pl[0..($s - 1)]) + @($pl[($e + 1)..($pl.Count - 1)])
    [IO.File]::WriteAllLines($dllProj, $pl)
    Write-Host "已移除 libwdi_dll.vcxproj 的 ProjectReference"
}
Remove-Item (Join-Path $lib 'embedded.h') -ErrorAction SilentlyContinue
Build $dllProj 'x64'

# ---- 落盘 + 许可 ----
$built = Join-Path $lib '.msvc\x64\Release\dll\libwdi.dll'
if (-not (Test-Path $built)) { throw "未生成 libwdi.dll" }
New-Item -ItemType Directory -Force -Path (Split-Path $out) | Out-Null
Copy-Item $built $out -Force
Copy-Item (Join-Path $WorkDir 'COPYING-LGPL') (Join-Path $repo 'vendor\libwdi\COPYING-LGPL') -Force
$vi = (Get-Item $out).VersionInfo
Write-Host "已更新 $out  ($($vi.FileVersion))"
