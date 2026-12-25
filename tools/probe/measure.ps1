# Runs a phone-side receive capture while PC sends; prints absolute paths of CSVs.
param(
  [Parameter(Mandatory=$true, Position=0)]
  [string]$Label,
  [Parameter(Mandatory=$true, Position=1)]
  [int]$Port,
  [int]$ToS = -1,
  [int]$PhoneKa = 0,
  [int]$Pps = 50,
  [int]$Dur = 25,
  [int]$Size = 200,
  [string]$PhoneIp = "10.10.10.8",
  [string]$PcIp = "10.10.10.2",
  [int]$KaPort = 6300,
  [string]$RemoteProbe = "/data/local/tmp/probe",
  [string]$RemoteDir = "/data/local/tmp",
  [string]$Adb = "",
  [string]$Probe = "",
  [string]$LocalDir = ""
)
$ErrorActionPreference = "Stop"

function Test-IPv4([string]$value) {
  $ip = $null
  return [System.Net.IPAddress]::TryParse($value, [ref]$ip) -and
    $ip.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetwork
}

# Windows PowerShell 5.1 turns native stderr into a terminating error when
# $ErrorActionPreference is "Stop" (even with 2>&1 and exit code 0, e.g. adb's
# "daemon not running; starting now..." notice). Run native commands with
# Continue locally and check $LASTEXITCODE explicitly.
function Invoke-Native {
  param(
    [Parameter(Mandatory=$true)][string]$FilePath,
    [string[]]$Arguments = @()
  )
  $previous = $ErrorActionPreference
  $output = @()
  $code = 0
  try {
    $ErrorActionPreference = "Continue"
    $output = @(& $FilePath @Arguments 2>&1)
    $code = $LASTEXITCODE
  } finally {
    $ErrorActionPreference = $previous
  }
  return [pscustomobject]@{
    ExitCode = $code
    Lines = @($output | ForEach-Object { "$_" })
  }
}

$sinkJob = $null
$exitCode = 0
$adbExe = $null
$remoteCsv = $null
$localCsv = $null

try {
  if ($Label -notmatch '^[A-Za-z0-9_.-]{1,64}$') { throw "invalid -Label (allowed: A-Z a-z 0-9 _ . -): '$Label'" }
  if ($Port -lt 1 -or $Port -gt 65535) { throw "-Port must be in 1..65535: $Port" }
  if ($ToS -lt -1 -or $ToS -gt 255) { throw "-ToS must be in -1..255: $ToS" }
  if ($PhoneKa -lt 0) { throw "-PhoneKa must be >= 0: $PhoneKa" }
  if ($Pps -lt 1) { throw "-Pps must be >= 1: $Pps" }
  if ($Dur -lt 5) { throw "-Dur must be >= 5 (PC sends for Dur-4, then waits 5s): $Dur" }
  if ($Size -lt 24 -or $Size -gt 65507) { throw "-Size must be in 24..65507: $Size" }
  if ($KaPort -lt 1 -or $KaPort -gt 65535) { throw "-KaPort must be in 1..65535: $KaPort" }
  if (-not (Test-IPv4 $PhoneIp)) { throw "invalid -PhoneIp: $PhoneIp" }
  if (-not (Test-IPv4 $PcIp)) { throw "invalid -PcIp: $PcIp" }
  if ($RemoteProbe -notmatch '^/[A-Za-z0-9_./-]+$') { throw "invalid -RemoteProbe: $RemoteProbe" }
  if ($RemoteDir -notmatch '^/[A-Za-z0-9_./-]+$') { throw "invalid -RemoteDir: $RemoteDir" }

  if (-not $Adb) {
    if ($env:ADB) {
      $Adb = $env:ADB
    } else {
      $adbCandidates = @()
      foreach ($sdkEnv in @($env:ANDROID_HOME, $env:ANDROID_SDK_ROOT)) {
        if ($sdkEnv) { $adbCandidates += (Join-Path $sdkEnv "platform-tools\adb.exe") }
      }
      if ($env:LOCALAPPDATA) {
        $adbCandidates += (Join-Path $env:LOCALAPPDATA "Android\Sdk\platform-tools\adb.exe")
      }
      if ($env:USERPROFILE) {
        $adbCandidates += (Join-Path $env:USERPROFILE "AppData\Local\Android\Sdk\platform-tools\adb.exe")
      }
      $foundAdb = $null
      foreach ($cand in $adbCandidates) {
        if (Test-Path -LiteralPath $cand -PathType Leaf) { $foundAdb = $cand; break }
      }
      if ($foundAdb) { $Adb = $foundAdb } else { $Adb = "adb" }
    }
  }
  $adbCmd = Get-Command $Adb -ErrorAction SilentlyContinue
  if ($adbCmd) {
    $adbExe = $adbCmd.Source
    if ($adbExe -and (Test-Path -LiteralPath $adbExe -PathType Leaf)) {
      $adbExe = (Resolve-Path -LiteralPath $adbExe -ErrorAction Stop).ProviderPath
    }
  } elseif (Test-Path -LiteralPath $Adb -PathType Leaf) {
    $adbExe = (Resolve-Path -LiteralPath $Adb -ErrorAction Stop).ProviderPath
  } else {
    throw "adb not found: '$Adb' (pass -Adb <path> or set ADB)"
  }

  $probePath = $Probe
  if (-not $probePath) {
    $candidates = @(
      (Join-Path $PSScriptRoot "target\release\probe.exe"),
      (Join-Path $PSScriptRoot "target\x86_64-pc-windows-msvc\release\probe.exe"),
      (Join-Path $PSScriptRoot "target\debug\probe.exe")
    )
    foreach ($cand in $candidates) {
      if (Test-Path -LiteralPath $cand -PathType Leaf) { $probePath = $cand; break }
    }
    if (-not $probePath) {
      throw ("probe.exe not found; build it (cargo build --release in tools/probe) or pass -Probe. Tried: " +
        ($candidates -join "; "))
    }
  }
  if (-not (Test-Path -LiteralPath $probePath -PathType Leaf)) {
    throw "probe.exe not found: $probePath"
  }
  # Windows PowerShell 5.1 Start-Job does not inherit the caller's working
  # directory: resolve the probe to an absolute path before starting the job.
  $probePath = (Resolve-Path -LiteralPath $probePath -ErrorAction Stop).ProviderPath

  if (-not $LocalDir) { $LocalDir = $PSScriptRoot }
  if (-not (Test-Path -LiteralPath $LocalDir -PathType Container)) {
    throw "local CSV directory does not exist: $LocalDir"
  }
  $LocalDir = (Resolve-Path -LiteralPath $LocalDir -ErrorAction Stop).ProviderPath
  $remoteCsv = "$($RemoteDir.TrimEnd('/'))/$Label.csv"
  $localCsv = Join-Path $LocalDir "$Label.csv"
  # Never report a stale capture from an earlier run.
  if (Test-Path -LiteralPath $localCsv) { Remove-Item -LiteralPath $localCsv -Force }

  # start receiver on phone
  $recvCmd = "rm -f '$remoteCsv'; setsid nohup $RemoteProbe recv --port $Port --dur $Dur --pps $Pps --csv '$remoteCsv' --label '$Label' </dev/null >/dev/null 2>&1 & sleep 0.5; echo started"
  $recvOut = Invoke-Native -FilePath $adbExe -Arguments @("shell", $recvCmd)
  if ($recvOut.ExitCode -ne 0) {
    throw "adb shell failed starting phone receiver (exit $($recvOut.ExitCode)): $($recvOut.Lines -join ' ')"
  }
  if (($recvOut.Lines -join "`n") -notmatch 'started') {
    throw "phone receiver start produced no confirmation: $($recvOut.Lines -join ' ')"
  }

  # optional keepalive stream from phone (keeps its radio awake)
  if ($PhoneKa -gt 0) {
    $sinkDur = $Dur + 10
    $sinkJob = Start-Job -ArgumentList $probePath, $KaPort, $sinkDur -ScriptBlock {
      param([string]$ProbePath, [int]$SinkPort, [int]$SinkDur)
      & $ProbePath recv --port $SinkPort --dur $SinkDur --pps 2000 --label sink
      exit $LASTEXITCODE
    }
    Start-Sleep -Milliseconds 800
    $sinkJob = Get-Job -Id $sinkJob.Id
    if ($sinkJob.State -ne 'Running') {
      $sinkOut = ""
      try { $sinkOut = (Receive-Job -Job $sinkJob -Keep -ErrorAction SilentlyContinue 2>&1 | Out-String).Trim() } catch {}
      if (-not $sinkOut) {
        $sinkOut = (@($sinkJob.ChildJobs | ForEach-Object { $_.Error } | ForEach-Object { "$_" }) -join ' ').Trim()
      }
      throw "keepalive sink job failed to stay running (state=$($sinkJob.State)): $sinkOut"
    }
    $kaCmd = "setsid nohup $RemoteProbe send --dst ${PcIp}:${KaPort} --pps $PhoneKa --dur $Dur --size 60 </dev/null >/dev/null 2>&1 & sleep 0.3; echo started"
    $kaOut = Invoke-Native -FilePath $adbExe -Arguments @("shell", $kaCmd)
    if ($kaOut.ExitCode -ne 0) {
      throw "adb shell failed starting phone keepalive send (exit $($kaOut.ExitCode)): $($kaOut.Lines -join ' ')"
    }
    if (($kaOut.Lines -join "`n") -notmatch 'started') {
      throw "phone keepalive start produced no confirmation: $($kaOut.Lines -join ' ')"
    }
  }

  $sendArgs = @(
    "send", "--dst", "${PhoneIp}:${Port}", "--pps", "$Pps", "--dur", "$($Dur - 4)",
    "--size", "$Size"
  )
  if ($ToS -ge 0) { $sendArgs += @("--tos", "$ToS") }
  $sendArgs += @("--label", $Label)
  $send = Invoke-Native -FilePath $probePath -Arguments $sendArgs
  if ($send.ExitCode -ne 0) {
    throw "PC probe send failed (exit $($send.ExitCode)): $($send.Lines -join ' ')"
  }
  Start-Sleep -Seconds 5

  $pullOut = Invoke-Native -FilePath $adbExe -Arguments @("pull", $remoteCsv, $localCsv)
  if ($pullOut.ExitCode -ne 0) {
    throw "adb pull failed (exit $($pullOut.ExitCode)): $($pullOut.Lines -join ' ')"
  }
  if (-not (Test-Path -LiteralPath $localCsv -PathType Leaf)) {
    throw "CSV not found after adb pull: $localCsv"
  }
  $rows = @(Import-Csv -LiteralPath $localCsv)
  if ($rows.Count -lt 1) {
    throw "CSV has no data rows (phone receiver may not have captured): $localCsv"
  }
  Write-Output "CSV=$localCsv"
} catch {
  [Console]::Error.WriteLine("ERROR: $($_.Exception.Message)")
  $exitCode = 1
  if ($localCsv -and (Test-Path -LiteralPath $localCsv -PathType Leaf)) {
    Remove-Item -LiteralPath $localCsv -Force -ErrorAction SilentlyContinue
  }
  if ($adbExe -and $remoteCsv) {
    try { $null = Invoke-Native -FilePath $adbExe -Arguments @("shell", "rm -f '$remoteCsv'") } catch {}
  }
} finally {
  if ($sinkJob) {
    try { Stop-Job -Job $sinkJob -ErrorAction SilentlyContinue } catch {}
    try { Remove-Job -Job $sinkJob -Force -ErrorAction SilentlyContinue } catch {}
  }
}
exit $exitCode
