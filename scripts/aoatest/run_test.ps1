# AOA 双向字节流一键测试：握手 -> 配件模式 -> 回显校验
# 前置：手机已装 com.udp2cal.aoatest（build/aoa-echo.apk），USB 调试关闭，手机解锁
# 用法: pwsh -NoProfile -File scripts/aoatest/run_test.ps1 [-EchoWait 45]
param([int]$EchoWait = 45)
$here = $PSScriptRoot
$adb = Join-Path $env:LOCALAPPDATA 'Android\Sdk\platform-tools\adb.exe'
# 开过 USB 调试时 adb 会占住接口，导致主机侧控制传输 access denied
if (Test-Path $adb) { & $adb kill-server 2>&1 | Out-Null; Start-Sleep 1 }
Write-Host "=== 1/2 AOA 握手 (51 -> 52x6 -> 53) ==="
python (Join-Path $here 'aoa_probe.py') --start
Write-Host "`n=== 2/2 Bulk 双向回显测试 ==="
python (Join-Path $here 'aoa_link.py') --wait 15 --echo-wait $EchoWait
