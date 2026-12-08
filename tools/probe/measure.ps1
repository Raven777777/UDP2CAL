# Runs a phone-side receive capture while PC sends; prints absolute paths of CSVs.
param([string]$Label, [int]$Port, [int]$ToS = -1, [int]$PhoneKa = 0, [int]$Pps = 50, [int]$Dur = 25, [int]$Size = 200)
$ErrorActionPreference = "Stop"
$ADB = "C:\Users\21248\AppData\Local\Android\Sdk\platform-tools\adb.exe"
$P = "C:\Users\21248\Documents\GitHub\UDP2CAL\tools\probe\target\x86_64-pc-windows-msvc\release\probe.exe"
$remoteCsv = "/data/local/tmp/$Label.csv"
$localCsv = "C:\Users\21248\Documents\GitHub\UDP2CAL\tools\probe\$Label.csv"
# start receiver on phone
& $ADB shell "rm -f $remoteCsv; setsid nohup /data/local/tmp/probe recv --port $Port --dur $Dur --pps $Pps --csv $remoteCsv --label $Label </dev/null >/dev/null 2>&1 & sleep 0.5; echo started" | Out-Null
# optional keepalive stream from phone (keeps its radio awake)
if ($PhoneKa -gt 0) {
  $sink = Start-Job -ScriptBlock { param($P) & $P recv --port 6300 --dur ($Dur+10) --pps 2000 --label sink } -ArgumentList $P
  & $ADB shell "setsid nohup /data/local/tmp/probe send --dst 10.10.10.2:6300 --pps $PhoneKa --dur $Dur --size 60 </dev/null >/dev/null 2>&1 & sleep 0.3" | Out-Null
}
$tosArg = @(); if ($ToS -ge 0) { $tosArg = @("--tos", "$ToS") }
& $P send --dst 10.10.10.8:$Port --pps $Pps --dur ($Dur-4) --size $Size @tosArg --label $Label
Start-Sleep -Seconds 5
& $ADB pull $remoteCsv $localCsv | Out-Null
if ($PhoneKa -gt 0) { Remove-Job $sink -Force }
if (Test-Path $localCsv) { Write-Output "CSV=$localCsv" } else { Write-Output "CSV_MISSING label=$Label" }
