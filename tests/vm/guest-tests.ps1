<#
  irkit Windows guest tests. Runs inside the test VM (called by run-windows.sh
  through `vagrant winrm`). Writes everything under $Results (normally the
  Vagrant synced folder, so the host sees it) and prints a JSON summary.

  -Stick     drive or folder holding windows\irkit.exe, artifacts\, tools\
  -Results   where to write results (C:\vagrant\results\<label>)
  -Tests     subset to run: cli,collect,exit,second,user (default all but user)
#>
param(
  [string]$Stick = 'D:\',
  [string]$Results = 'C:\vagrant\results\run',
  [string]$Dest = 'C:\irkit-out',
  [string]$SecondDest = 'E:\ev',
  [string[]]$Tests = @('cli', 'collect', 'exit', 'second')
)
$ErrorActionPreference = 'Continue'
$Tests = @($Tests | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$exe = Join-Path $Stick 'windows\irkit.exe'
New-Item -ItemType Directory -Force -Path $Results | Out-Null
$summary = [ordered]@{
  host = $env:COMPUTERNAME
  os = [Environment]::OSVersion.VersionString
  ram_bytes = (Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory
  exe = $exe
  exe_sha256 = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
  exe_mtime = (Get-Item $exe).LastWriteTimeUtc.ToString('o')
  gui_sha256 = (Get-FileHash (Join-Path $Stick 'windows\irkit-gui.exe') -Algorithm SHA256).Hash.ToLower()
  steps = @()
}

# Run irkit with a timeout; capture stdout, stderr, exit code and duration.
function Invoke-Irkit([string]$name, [string[]]$argv, [int]$timeoutSec = 3600, [switch]$EmptyStdin) {
  $out = Join-Path $Results "$name.stdout"
  $err = Join-Path $Results "$name.stderr"
  $psi = New-Object Diagnostics.ProcessStartInfo
  $psi.FileName = $exe
  $psi.Arguments = ($argv | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } }) -join ' '
  $psi.UseShellExecute = $false
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $psi.RedirectStandardInput = [bool]$EmptyStdin
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $p = [Diagnostics.Process]::Start($psi)
  if ($EmptyStdin) { $p.StandardInput.Close() }
  $so = $p.StandardOutput.ReadToEndAsync(); $se = $p.StandardError.ReadToEndAsync()
  $timedOut = -not $p.WaitForExit($timeoutSec * 1000)
  if ($timedOut) { $p.Kill() ; $p.WaitForExit() }
  $sw.Stop()
  [IO.File]::WriteAllText($out, $so.Result); [IO.File]::WriteAllText($err, $se.Result)
  $r = [ordered]@{ name = $name; args = $psi.Arguments; exit = $p.ExitCode; seconds = [math]::Round($sw.Elapsed.TotalSeconds, 1)
                   timed_out = $timedOut; stdout_bytes = $so.Result.Length; stderr_tail = ($se.Result -split "`n" | Select-Object -Last 5) -join "`n" }
  $script:summary.steps += $r
  return $r
}
function Test-Json([string]$path) { try { Get-Content $path -Raw | ConvertFrom-Json | Out-Null; $true } catch { $false } }

# Analyse one collection output folder: manifest, errors, hashes.
function Get-CollectionReport([string]$destRoot, [string]$label) {
  $dir = Get-ChildItem $destRoot -Directory | Sort-Object LastWriteTime -Descending | Select-Object -First 1
  if (-not $dir) { return @{ error = "no output folder in $destRoot" } }
  $mfPath = Join-Path $dir.FullName 'manifest.json'
  $rep = [ordered]@{ label = $label; folder = $dir.FullName }
  if (-not (Test-Path $mfPath)) { $rep.error = 'manifest.json missing'; return $rep }
  $m = Get-Content $mfPath -Raw | ConvertFrom-Json
  $expected = ((Get-Content (Join-Path $dir.FullName 'manifest.json.sha256') -Raw) -split '\s+')[0].ToLower()
  $actual = (Get-FileHash $mfPath -Algorithm SHA256).Hash.ToLower()
  $rep.manifest_sha256_ok = ($expected -eq $actual)
  $all = @(); if ($m.memory) { $all += $m.memory }; $all += @($m.live); $all += @($m.files)
  $rep.records = $all.Count
  $rep.files_ok = @($all | Where-Object { -not $_.error }).Count
  $rep.bytes_ok = ($all | Where-Object { -not $_.error } | Measure-Object size -Sum).Sum
  $errs = @($all | Where-Object { $_.error })
  $rep.errors = $errs.Count
  $rep.error_list = @($errs | ForEach-Object { [ordered]@{ artifact = $_.artifact; source = "$($_.source)"; error = $_.error } })
  $rep.files_on_disk = @(Get-ChildItem $dir.FullName -Recurse -File).Count
  $rep.bytes_on_disk = (Get-ChildItem $dir.FullName -Recurse -File | Measure-Object Length -Sum).Sum
  if ($m.memory) {
    $rep.memory = [ordered]@{ stored = "$($m.memory.stored)"; size = $m.memory.size; error = $m.memory.error }
  }
  $memDir = Join-Path $dir.FullName 'memory'
  if (Test-Path $memDir) { $rep.memory_dir = @(Get-ChildItem $memDir -File | ForEach-Object { "$($_.Name) $($_.Length)" }) }
  # Recompute SHA-256 of three random collected files.
  $ok = @($m.files | Where-Object { $_.stored -and $_.sha256 -and -not $_.error })
  $rep.hash_checks = @($ok | Get-Random -Count ([math]::Min(3, $ok.Count)) | ForEach-Object {
    $p = "$($_.stored)"; if (-not [IO.Path]::IsPathRooted($p)) { $p = Join-Path $dir.FullName $p }
    $h = if (Test-Path -LiteralPath $p) { (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLower() } else { 'MISSING' }
    [ordered]@{ stored = "$($_.stored)"; manifest = $_.sha256; recomputed = $h; match = ($h -eq $_.sha256) } })
  $rep.started_utc = $m.started_utc; $rep.finished_utc = $m.finished_utc
  # Magic bytes of files that need the raw NTFS reader (locked or metadata files).
  $magic = @{ 'regf' = '\\config\\(SAM|SECURITY|SOFTWARE|SYSTEM|DEFAULT)$|NTUSER\.DAT$|UsrClass\.dat$|Amcache\.hve$'; 'FILE' = '\$MFT$'; 'RSTR' = '\$LogFile$' }
  $rep.magic_checks = @($all | Where-Object { $_.stored -and -not $_.error } | ForEach-Object {
    $rec = $_; $src = "$($rec.source)"
    foreach ($sig in $magic.Keys) {
      if ($src -match $magic[$sig]) {
        $p = Join-Path $dir.FullName "$($rec.stored)"
        $b = [byte[]]::new(4); $fs = [IO.File]::OpenRead($p); [void]$fs.Read($b, 0, 4); $fs.Close()
        [ordered]@{ source = $src; size = $rec.size; expected = $sig; got = [Text.Encoding]::ASCII.GetString($b) }
      }
    } })
  # Copy the output to the results folder, without the memory image and files over 50 MB.
  $copy = Join-Path $Results "$label-output"
  robocopy $dir.FullName $copy /E /XF memory.raw /MAX:52428800 /NFL /NDL /NJH /NJS /NP | Out-Null
  return $rep
}

if ($Tests -contains 'cli') {
  Invoke-Irkit 'version' @('--version') 60 | Out-Null
  Invoke-Irkit 'list' @('list') 60 | Out-Null
  $r = Invoke-Irkit 'list-json' @('list', '--json') 60; $r.json_valid = Test-Json (Join-Path $Results 'list-json.stdout')
  Invoke-Irkit 'show-evtx' @('show', 'win.evtx') 60 | Out-Null
  Invoke-Irkit 'plan' @('plan', '-p', 'triage', '-d', $Dest) 600 | Out-Null
  $r = Invoke-Irkit 'plan-json' @('plan', '-p', 'triage', '-d', $Dest, '--json') 600; $r.json_valid = Test-Json (Join-Path $Results 'plan-json.stdout')
}
if ($Tests -contains 'collect') {
  if (Test-Path $Dest) { Remove-Item $Dest -Recurse -Force }
  New-Item -ItemType Directory -Force $Dest | Out-Null
  $r = Invoke-Irkit 'collect-triage' @('collect', '-p', 'sans', '-d', $Dest, '--case', 'WIN-TEST', '--examiner', 'agent', '-y', '--json') 7200
  $ev = @(Get-Content (Join-Path $Results 'collect-triage.stdout') | Where-Object { $_.Trim() })
  $r.events = $ev.Count
  $r.events_invalid = @($ev | Where-Object { try { $_ | ConvertFrom-Json | Out-Null; $false } catch { $true } }).Count
  $r.event_kinds = @($ev | ForEach-Object { try { ($_ | ConvertFrom-Json).event } catch {} } | Group-Object | ForEach-Object { "$($_.Name)=$($_.Count)" })
  $parsed = @($ev | ForEach-Object { try { $_ | ConvertFrom-Json } catch {} })
  $r.warnings = @($parsed | Where-Object { $_.event -eq 'warning' } | ForEach-Object { $_.message })
  $r.error_events = @($parsed | Where-Object { $_.event -eq 'error' } | ForEach-Object { $_.message })
  $r.finished = $parsed | Where-Object { $_.event -eq 'finished' } | Select-Object -Last 1
  $summary.collect_triage = Get-CollectionReport $Dest 'triage'
}
if ($Tests -contains 'exit') {
  $r = Invoke-Irkit 'collect-no-yes' @('collect', '-p', 'triage-no-memory', '-d', 'C:\irkit-noyes') 120
  $r.expected = 3
  $r = Invoke-Irkit 'collect-no-yes-emptystdin' @('collect', '-p', 'triage-no-memory', '-d', 'C:\irkit-noyes') 120 -EmptyStdin
  $r.expected = 3
  $r = Invoke-Irkit 'plan-bad-artifact' @('plan', '-a', 'does.not.exist') 60
  $r.expected = 1
  $r = Invoke-Irkit 'collect-bad-artifact' @('collect', '-a', 'does.not.exist', '-d', 'C:\irkit-noyes', '-y') 60
  $r.expected = 1
}
if ($Tests -contains 'second') {
  if (Test-Path $SecondDest) { Remove-Item $SecondDest -Recurse -Force }
  New-Item -ItemType Directory -Force $SecondDest | Out-Null
  Invoke-Irkit 'plan-second' @('plan', '-p', 'triage-no-memory', '-d', $SecondDest) 600 | Out-Null
  Invoke-Irkit 'plan-system-volume' @('plan', '-p', 'triage-no-memory', '-d', 'C:\irkit-sysvol') 600 | Out-Null
  $r = Invoke-Irkit 'collect-second' @('collect', '-p', 'triage-no-memory', '-d', $SecondDest, '--case', 'WIN-E', '--examiner', 'agent', '-y', '--json') 7200
  $r.system_volume_warning = [bool](Select-String -Path (Join-Path $Results 'collect-second.*'), (Join-Path $Results 'plan-second.*') -Pattern 'system volume|system drive' -Quiet)
  $summary.collect_second = Get-CollectionReport $SecondDest 'second'
}
$summary | ConvertTo-Json -Depth 8 | Set-Content (Join-Path $Results 'summary.json') -Encoding UTF8
$summary | ConvertTo-Json -Depth 8
