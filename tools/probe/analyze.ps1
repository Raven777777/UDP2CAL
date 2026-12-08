# Analyze a probe CSV: batch/streak structure of arrivals.
param([string]$Path, [int]$Pps = 50, [string]$Label = "")
$rows = Import-Csv $Path
if ($rows.Count -eq 0) { Write-Output "$Label EMPTY"; exit }
$interval = 1000.0 / $Pps
$recv = @($rows | ForEach-Object { [decimal]$_.rns })
$send = @($rows | ForEach-Object { [decimal]$_.sns })
$d = 0..($rows.Count-1) | ForEach-Object { ($recv[$_] - $send[$_]) / 1000000 }
$mn = ($d | Measure-Object -Minimum).Minimum
$ow = @($d | ForEach-Object { $_ - $mn })
$owS = @($ow | Sort-Object)
$gaps = @(); for ($i=1; $i -lt $recv.Count; $i++) { $gaps += ($recv[$i]-$recv[$i-1])/1000000 }
$gapsS = @($gaps | Sort-Object)
$batch = @($gaps | Where-Object { $_ -lt ($interval*0.5) }).Count
$js = 0.0; for ($i=1; $i -lt $ow.Count; $i++) { $js += [math]::Abs($ow[$i]-$ow[$i-1]) }
$jit = $js / [math]::Max(1,$ow.Count-1)
$out = "LABEL={0} n={1} ow_p50={2:N1} ow_p90={3:N1} ow_p99={4:N1} ow_max={5:N1} jit={6:N2} gap_p50={7:N1} gap_p90={8:N1} gap_p99={9:N1} gap_max={10:N1} compressed={11}/{12} ({13:N1}%)" -f `
  $Label, $rows.Count, $owS[[int][math]::Round(($owS.Count-1)*0.5)], $owS[[int][math]::Round(($owS.Count-1)*0.9)], $owS[[int][math]::Round(($owS.Count-1)*0.99)], $owS[-1], $jit, `
  $gapsS[[int][math]::Round(($gapsS.Count-1)*0.5)], $gapsS[[int][math]::Round(($gapsS.Count-1)*0.9)], $gapsS[[int][math]::Round(($gapsS.Count-1)*0.99)], $gapsS[-1], $batch, $gaps.Count, (100.0*$batch/[math]::Max(1,$gaps.Count))
Write-Output $out
