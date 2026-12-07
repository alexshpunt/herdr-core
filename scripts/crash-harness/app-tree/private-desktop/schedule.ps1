param(
    [Parameter(Mandatory=$true)][ValidatePattern('^lpt-2251-[a-z0-9-]{1,30}$')][string]$Id,
    [Parameter(Mandatory=$true)][ValidateSet('start','stop')][string]$Operation
)
# Registers (start) or removes (stop) the scheduled task that opens the private desktop of one crash-test case. The task runs in
# the interactive session of the current user, which is what a desktop needs; it needs no desktop lock because it never
# switches to the new desktop. Derived from the LPT-2273 native stand.
$ErrorActionPreference = 'Stop'
$existing = Get-ScheduledTask -TaskName $Id -TaskPath '\' -ErrorAction SilentlyContinue
$script = Join-Path $PSScriptRoot 'launch.vbs'
$hostImage = Join-Path $env:SystemRoot 'System32\wscript.exe'
$arguments = "//B //Nologo ""$script"" $Id"
if ($Operation -eq 'stop') {
    if (!$existing) { 'Absent'; exit 0 }
    if ($existing.Actions.Count -ne 1 -or $existing.Actions[0].Execute -ne $hostImage -or $existing.Actions[0].Arguments -cne $arguments) {
        throw 'Refusing to touch a task without the exact crash-test action'
    }
    if ($existing.State -eq 'Running') { Stop-ScheduledTask -TaskName $Id -TaskPath '\' }
    Unregister-ScheduledTask -TaskName $Id -TaskPath '\' -Confirm:$false
    if (Get-ScheduledTask -TaskName $Id -TaskPath '\' -ErrorAction SilentlyContinue) { throw 'Task still registered' }
    'Removed'
    exit 0
}
if ($existing -or (Test-Path -LiteralPath (Join-Path $PSScriptRoot "$Id.result.json"))) { throw 'Run ID already used; inspect the original result' }
$principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Minutes 20) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
$action = New-ScheduledTaskAction -Execute $hostImage -Argument $arguments
$null = Register-ScheduledTask -TaskName $Id -TaskPath '\' -Action $action -Principal $principal -Settings $settings
Start-ScheduledTask -TaskName $Id -TaskPath '\'
$Id
