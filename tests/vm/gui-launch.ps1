<#
  Start irkit-gui.exe in the interactive console session (through a scheduled
  task with /IT, which runs in the session of the user who is logged on) and
  report the process. Run from WinRM as an administrator.
#>
param([string]$Gui = 'D:\windows\irkit-gui.exe', [int]$WaitSec = 20)
Get-Process irkit-gui -ErrorAction SilentlyContinue | Stop-Process -Force
$line = (query user 2>$null | Select-Object -Skip 1 | Where-Object { $_ -match '\bActive\b' } | Select-Object -First 1)
if (-not $line) { 'NO_INTERACTIVE_USER'; exit 9 }
$user = ($line -replace '^[ >]+', '' -split '\s+')[0]
"console user: $user"
schtasks /create /tn irkitgui /tr "`"$Gui`"" /sc once /st 23:59 /ru $user /it /f | Out-Null
schtasks /run /tn irkitgui | Out-Null
Start-Sleep $WaitSec
$p = Get-CimInstance Win32_Process -Filter "Name='irkit-gui.exe'"
if (-not $p) {
  'GUI_NOT_RUNNING'
  schtasks /query /tn irkitgui /v /fo list | Select-String 'Last Result|Status'
  Get-WinEvent -LogName Application -MaxEvents 20 | Where-Object { $_.Message -match 'irkit' } |
    Format-List TimeCreated, ProviderName, Id, Message | Out-String -Width 200
  exit 1
}
$p | ForEach-Object {
  $o = Invoke-CimMethod -InputObject $_ -MethodName GetOwner
  "pid=$($_.ProcessId) session=$($_.SessionId) owner=$($o.Domain)\$($o.User) ws=$([math]::Round($_.WorkingSetSize/1MB,1))MB"
}
(Get-Process irkit-gui | Select-Object -First 1).MainWindowTitle
