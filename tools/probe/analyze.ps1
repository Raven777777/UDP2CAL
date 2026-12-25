# Analyze a probe CSV: batch/streak structure of arrivals.
param(
  [Parameter(Mandatory=$true, Position=0)]
  [string]$Path,
  [int]$Pps = 50,
  [string]$Label = ""
)
$ErrorActionPreference = "Stop"

function Fail([string]$message) {
  [Console]::Error.WriteLine("ERROR: $message")
  exit 1
}

function Get-Percentile($sortedList, [double]$p) {
  $count = $sortedList.Count
  if ($count -eq 0) { return $null }
  $idx = [int][math]::Round(($count - 1) * $p)
  if ($idx -lt 0) { $idx = 0 } elseif ($idx -ge $count) { $idx = $count - 1 }
  return $sortedList[$idx]
}

$inv = [System.Globalization.CultureInfo]::InvariantCulture

function Format-Dec($value, [string]$fmt) {
  if ($null -eq $value) { return "N/A" }
  return ([double]$value).ToString($fmt, $inv)
}

if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { Fail "CSV not found: $Path" }
if ($Pps -lt 1 -or $Pps -gt 1000000) { Fail "-Pps must be in 1..1000000: $Pps" }

$header = Get-Content -LiteralPath $Path -TotalCount 1
if ($null -eq $header -or [string]::IsNullOrWhiteSpace($header)) { Fail "CSV is empty: $Path" }
$cols = @($header.TrimStart([char]0xFEFF).Trim().Split(',') | ForEach-Object { $_.Trim().Trim('"') })
foreach ($need in @('seq', 'sns', 'rns')) {
  if ($cols -notcontains $need) { Fail "CSV missing column '$need' (found: $($cols -join ','))" }
}

$rows = @(Import-Csv -LiteralPath $Path)
if ($rows.Count -eq 0) { Write-Output "$Label EMPTY"; exit 0 }

$recvL = New-Object System.Collections.Generic.List[decimal]
$sendL = New-Object System.Collections.Generic.List[decimal]
$rowNo = 0
foreach ($row in $rows) {
  $rowNo++
  $seqV = [uint64]0
  $snsV = [uint64]0
  $rnsV = [uint64]0
  if (-not [uint64]::TryParse([string]$row.seq, [System.Globalization.NumberStyles]::None, $inv, [ref]$seqV)) {
    Fail "invalid seq at data row ${rowNo}: '$($row.seq)'"
  }
  if (-not [uint64]::TryParse([string]$row.sns, [System.Globalization.NumberStyles]::None, $inv, [ref]$snsV)) {
    Fail "invalid sns at data row ${rowNo}: '$($row.sns)'"
  }
  if (-not [uint64]::TryParse([string]$row.rns, [System.Globalization.NumberStyles]::None, $inv, [ref]$rnsV)) {
    Fail "invalid rns at data row ${rowNo}: '$($row.rns)'"
  }
  $sendL.Add([decimal]$snsV)
  $recvL.Add([decimal]$rnsV)
}

$n = $recvL.Count
$interval = 1000.0 / $Pps

$d = New-Object System.Collections.Generic.List[decimal]
$mn = [decimal]::MaxValue
for ($i = 0; $i -lt $n; $i++) {
  $v = ($recvL[$i] - $sendL[$i]) / 1000000
  $d.Add($v)
  if ($v -lt $mn) { $mn = $v }
}
$ow = New-Object System.Collections.Generic.List[decimal]
for ($i = 0; $i -lt $d.Count; $i++) { $ow.Add($d[$i] - $mn) }
$owS = New-Object System.Collections.Generic.List[decimal]
$owS.AddRange($ow)
$owS.Sort()

$gaps = New-Object System.Collections.Generic.List[decimal]
for ($i = 1; $i -lt $n; $i++) { $gaps.Add(($recvL[$i] - $recvL[$i - 1]) / 1000000) }
$batch = 0
foreach ($g in $gaps) { if ($g -lt ($interval * 0.5)) { $batch++ } }
$gapsS = New-Object System.Collections.Generic.List[decimal]
$gapsS.AddRange($gaps)
$gapsS.Sort()

$js = 0.0
for ($i = 1; $i -lt $ow.Count; $i++) { $js += [math]::Abs([double]$ow[$i] - [double]$ow[$i - 1]) }
$jit = $js / [math]::Max(1, $ow.Count - 1)

if ($gaps.Count -gt 0) {
  $compPct = (100.0 * $batch / $gaps.Count).ToString('N1', $inv)
  $comp = "$batch/$($gaps.Count) ($compPct%)"
} else {
  $comp = "0/0 (N/A%)"
}

$out = "LABEL={0} n={1} ow_p50={2} ow_p90={3} ow_p99={4} ow_max={5} jit={6} gap_p50={7} gap_p90={8} gap_p99={9} gap_max={10} compressed={11}" -f `
  $Label, $n, `
  (Format-Dec (Get-Percentile $owS 0.5) 'N1'), `
  (Format-Dec (Get-Percentile $owS 0.9) 'N1'), `
  (Format-Dec (Get-Percentile $owS 0.99) 'N1'), `
  (Format-Dec $owS[$owS.Count - 1] 'N1'), `
  $jit.ToString('N2', $inv), `
  (Format-Dec (Get-Percentile $gapsS 0.5) 'N1'), `
  (Format-Dec (Get-Percentile $gapsS 0.9) 'N1'), `
  (Format-Dec (Get-Percentile $gapsS 0.99) 'N1'), `
  (Format-Dec $(if ($gapsS.Count -gt 0) { $gapsS[$gapsS.Count - 1] } else { $null }) 'N1'), `
  $comp
Write-Output $out
