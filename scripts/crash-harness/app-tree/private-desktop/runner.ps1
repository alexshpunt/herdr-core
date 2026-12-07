param([Parameter(Mandatory=$true)][ValidatePattern('^lpt-2251-[a-z0-9-]{1,30}$')][string]$Id)
# Creates the private desktop and runs worker.ps1 on it (inside a kill-on-close job). Writes <Id>.result.json when it ends.
$ErrorActionPreference = 'Stop'
$result = [ordered]@{ id=$Id; windowsSession=[Diagnostics.Process]::GetCurrentProcess().SessionId }
try {
    Add-Type -LiteralPath (Join-Path $PSScriptRoot 'PrivateDesktop.cs')
    $worker = Join-Path $PSScriptRoot 'worker.ps1'
    $powershell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $argv = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File ""$worker"" -Id $Id"
    $result.code = [PrivateDesktop]::Run($Id, $powershell, $argv, $PSScriptRoot, 1170000)
} catch {
    $result.code = 1
    $result.error = "$($_ | Out-String)$($_.ScriptStackTrace)"
} finally {
    $path = Join-Path $PSScriptRoot "$Id.result.json"
    [IO.File]::WriteAllText("$path.tmp", ($result | ConvertTo-Json -Depth 6))
    [IO.File]::Move("$path.tmp", $path)
}
exit $result.code
