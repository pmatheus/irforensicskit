<#
  Click (or type) on the interactive desktop. Must run inside the console
  user's session: run-windows.sh starts it through a scheduled task with /IT.
  -Clicks "x,y;x,y"   screen coordinates (same as the VBoxManage screenshot)
  -Keys   text for SendKeys after the clicks (e.g. "{TAB}{ENTER}")
#>
param([string]$Clicks = '', [string]$Keys = '', [int]$DelayMs = 700)
# Without arguments, read them from click.json next to the script (avoids quoting through schtasks).
$cfg = Join-Path $PSScriptRoot 'click.json'
if (-not $Clicks -and -not $Keys -and (Test-Path $cfg)) { $j = Get-Content $cfg -Raw | ConvertFrom-Json; $Clicks = $j.clicks; $Keys = $j.keys }
Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, System.UIntPtr e);
'@
foreach ($c in ($Clicks -split ';' | Where-Object { $_ })) {
  $x, $y = $c -split ','
  [W.U]::SetCursorPos([int]$x, [int]$y) | Out-Null
  Start-Sleep -Milliseconds 100
  [W.U]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
  [W.U]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds $DelayMs
}
if ($Keys) { Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.SendKeys]::SendWait($Keys) }
