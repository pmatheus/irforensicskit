# Checks windows-legacy/irkit.exe on Windows 7 / Server 2008 R2 / 2012 R2.
# PowerShell 2.0 compatible (no Get-FileHash, no Expand-Archive).
# Runs irkit from the stick (a DVD in the VM): windows-legacy\, artifacts\, tools\.
$ErrorActionPreference = 'Continue'
$exe = Get-PSDrive -PSProvider FileSystem | ForEach-Object { "$($_.Root)windows-legacy\irkit.exe" } |
  Where-Object { Test-Path $_ } | Select-Object -First 1
Write-Output "exe=$exe"
$dest = 'C:\ev'

function Show($t) { Write-Output "== $t" }

# PowerShell 2.0 over WinRM fails with "The OS handle's position is not what
# FileStream expected" when a native program writes to the console it shares.
# irkit is started detached from that console, with its output in a file.
function Invoke-Irkit([string]$arguments, [int]$last = 0) {
  $log = Join-Path $env:TEMP 'irkit-step.log'
  $psi = New-Object Diagnostics.ProcessStartInfo
  $psi.FileName = "$env:SystemRoot\System32\cmd.exe"
  # cmd strips the first and the last quote of the line: hence the outer pair
  $psi.Arguments = '/c ""' + $exe + '" ' + $arguments + ' > "' + $log + '" 2>&1"'
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $p = [Diagnostics.Process]::Start($psi)
  $p.WaitForExit()
  $script:code = $p.ExitCode
  $lines = @(Get-Content $log -ErrorAction SilentlyContinue)
  if ($last -gt 0) { $lines | Select-Object -Last $last } else { $lines }
}

Show 'os'
(Get-WmiObject Win32_OperatingSystem | Select-Object Caption, Version, CSDVersion | Format-List | Out-String).Trim()
$ucrt = Test-Path "$env:windir\System32\ucrtbase.dll"
Write-Output "ucrtbase.dll present: $ucrt"

Show 'version'
Invoke-Irkit '--version'
Write-Output "exit=$code"

Show 'plan basic + memory'
Invoke-Irkit "plan -p basic --memory -d $dest" 6
Write-Output "exit=$code"

Show 'collect basic + memory'
$t0 = Get-Date
Invoke-Irkit "collect -p basic --memory -y -d $dest --case LEGACY" 8
Write-Output ("collect_exit=$code seconds={0:N0}" -f ((Get-Date) - $t0).TotalSeconds)

$out = Get-ChildItem $dest | Where-Object { $_.PSIsContainer } | Sort-Object LastWriteTime | Select-Object -Last 1
if (-not $out) { Write-Output 'NO OUTPUT FOLDER'; exit 1 }
$dir = $out.FullName
Write-Output "out=$dir"

Show 'manifest hash'
$expected = (Get-Content "$dir\manifest.json.sha256").Split(' ')[0]
$actual = ((certutil -hashfile "$dir\manifest.json" SHA256)[1] -replace ' ', '').ToLower()
Write-Output "manifest_ok=$($expected -eq $actual)"

Show 'magic'
function Magic($p) {
  $f = [IO.File]::OpenRead($p); $b = New-Object byte[] 4; [void]$f.Read($b, 0, 4); $f.Close()
  [Text.Encoding]::ASCII.GetString($b)
}
$files = Get-ChildItem "$dir\files" -Recurse | Where-Object { -not $_.PSIsContainer }
foreach ($n in 'SYSTEM', 'SOFTWARE', 'SAM', 'SECURITY', 'NTUSER.DAT', '$MFT') {
  $f = $files | Where-Object { $_.Name -eq $n } | Select-Object -First 1
  if ($f) { Write-Output ("{0,-12} {1,12} {2}" -f $n, $f.Length, (Magic $f.FullName)) } else { Write-Output "$n missing" }
}
$evtx = @($files | Where-Object { $_.Extension -eq '.evtx' }).Count
Write-Output "evtx files: $evtx"

Show 'memory'
$m = Get-ChildItem "$dir\memory" -ErrorAction SilentlyContinue | Select-Object -First 1
if ($m) { Write-Output "memory: $($m.Name) $($m.Length) bytes" } else { Write-Output 'memory: none' }
$ram = (Get-WmiObject Win32_ComputerSystem).TotalPhysicalMemory
Write-Output "physical RAM: $ram"

Show 'errors'
Get-Content "$dir\events.ndjson" | Where-Object { $_ -match '"event":"(error|warning)"' } | Select-Object -First 15

# The folder just collected (memory image included) must match its manifest;
# then it is closed into an encrypted archive, which must verify with the
# password only and leave no folder behind.
Show 'verify, report, pack'
Write-Output "report=$(Test-Path "$dir\report.html") bytes=$((Get-Item "$dir\report.html").Length)"
Invoke-Irkit "verify $dir" 3
Write-Output "verify_folder_exit=$code"
Set-Content C:\irkit-pw.txt 'legacy-test-password' -Encoding ASCII
Set-Content C:\irkit-pw-wrong.txt 'something-else' -Encoding ASCII
$t0 = Get-Date
Invoke-Irkit "pack $dir --password-file C:\irkit-pw.txt" 3
Write-Output ("pack_exit=$code seconds={0:N0} folder_left=$(Test-Path $dir)" -f ((Get-Date) - $t0).TotalSeconds)
$zip = "$dir.zip"
Write-Output "zip_bytes=$((Get-Item $zip).Length)"
Invoke-Irkit "verify $zip --password-file C:\irkit-pw.txt" 3
Write-Output "verify_zip_exit=$code"
Invoke-Irkit "verify $zip --password-file C:\irkit-pw-wrong.txt" 2
Write-Output "verify_wrong_password_exit=$code"
Remove-Item $zip, C:\irkit-pw.txt, C:\irkit-pw-wrong.txt -Force

# An intruder's clean-up with a shadow copy on each side of it (see NOTES.md).
Show 'shadow copies'
$mark = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\profile.ps1"
Set-Content $mark '# irkit shadow copy test'
$c1 = ([wmiclass]'Win32_ShadowCopy').Create('C:\', 'ClientAccessible')
Remove-Item $mark -Force
wevtutil cl 'Windows PowerShell'
$c2 = ([wmiclass]'Win32_ShadowCopy').Create('C:\', 'ClientAccessible')
Write-Output "created: $($c1.ReturnValue) $($c2.ReturnValue)"
$before = (cmd /c 'fsutil fsinfo drives') -join ' '
$t0 = Get-Date
Invoke-Irkit 'collect -a win.persistence_extra,win.evtx,kape.registryhivessystem,kape._mft --vss -y -d C:\ev-vss --case LEGACYVSS' 6
Write-Output ("vss_exit=$code seconds={0:N0}" -f ((Get-Date) - $t0).TotalSeconds)
Write-Output "drives before: $before"
Write-Output ("drives after:  " + ((cmd /c 'fsutil fsinfo drives') -join ' '))
$v = Get-ChildItem C:\ev-vss | Where-Object { $_.PSIsContainer } | Sort-Object LastWriteTime | Select-Object -Last 1
if ($v) {
  $wanted = 'profile.ps1', 'Windows PowerShell.evtx', 'identical.csv', '$MFT'
  Get-ChildItem "$($v.FullName)\shadow" -Recurse -ErrorAction SilentlyContinue |
    Where-Object { -not $_.PSIsContainer -and ($wanted -contains $_.Name) } |
    ForEach-Object { "{0,12} {1}" -f $_.Length, $_.FullName.Substring($v.FullName.Length) }
  Get-Content "$($v.FullName)\events.ndjson" | Where-Object { $_ -match '"event":"(info|error)"' } | Select-Object -First 8
}
foreach ($c in $c1, $c2) {
  if ($c.ShadowID) { Get-WmiObject Win32_ShadowCopy | Where-Object { $_.ID -eq $c.ShadowID } | ForEach-Object { $_.Delete() } }
}
