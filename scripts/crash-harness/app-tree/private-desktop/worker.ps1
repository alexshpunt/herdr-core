param([Parameter(Mandatory=$true)][ValidatePattern('^lpt-2251-[a-z0-9-]{1,30}$')][string]$Id)
# Runs on the private desktop. Starts the App when the test driver asks (a request file in the mailbox folder), as often as the
# case needs (a reboot case starts it twice), and ends when the driver writes `stop` or after 19 minutes; the job around this
# process then ends the App too.
$ErrorActionPreference = 'Stop'
Add-Type -LiteralPath (Join-Path $PSScriptRoot 'PrivateDesktop.cs')
$box = Join-Path $PSScriptRoot "box-$Id"
New-Item -ItemType Directory -Force -Path $box | Out-Null
$temp = Join-Path $box 'tmp'
New-Item -ItemType Directory -Force -Path $temp | Out-Null

function Write-Json($path, $value) {
    [IO.File]::WriteAllText("$path.tmp", ($value | ConvertTo-Json -Depth 6))
    [IO.File]::Move("$path.tmp", $path)
}

# The App gets only the system variables it needs and the ones the driver names: nothing of this session's own environment
# (it may hold paths of other work) reaches it.
$system = 'SystemRoot','SystemDrive','windir','ComSpec','PATHEXT','USERNAME','USERDOMAIN','COMPUTERNAME','OS','PROCESSOR_ARCHITECTURE',
    'NUMBER_OF_PROCESSORS','ProgramFiles','ProgramFiles(x86)','ProgramW6432','ProgramData','CommonProgramFiles','CommonProgramFiles(x86)',
    'CommonProgramW6432','ALLUSERSPROFILE','PUBLIC','USERPROFILE','HOMEDRIVE','HOMEPATH','SESSIONNAME'

Write-Json (Join-Path $box 'ready.json') ([ordered]@{ id=$Id; pid=$PID; session=[Diagnostics.Process]::GetCurrentProcess().SessionId; at=(Get-Date).ToString('o') })
$deadline = (Get-Date).AddMinutes(19)
while ((Get-Date) -lt $deadline -and !(Test-Path -LiteralPath (Join-Path $box 'stop'))) {
    foreach ($file in (Get-ChildItem -LiteralPath $box -Filter 'req-*.json' -ErrorAction SilentlyContinue | Sort-Object Name)) {
        $number = $file.BaseName.Substring(4)
        $answer = Join-Path $box "resp-$number.json"
        try {
            $spec = Get-Content -Raw -LiteralPath $file.FullName | ConvertFrom-Json
            # A typed dictionary: the C# side reads plain strings, and a PowerShell hashtable can hand it wrapped objects.
            $appEnv = New-Object 'System.Collections.Generic.Dictionary[string,string]'
            foreach ($name in $system) { $value = [Environment]::GetEnvironmentVariable($name); if ($value) { $appEnv[[string]$name] = [string]$value } }
            $root = $appEnv['SystemRoot']
            $appEnv['PATH'] = "$root\System32;$root;$root\System32\Wbem;$root\System32\WindowsPowerShell\v1.0"
            $appEnv['TEMP'] = [string]$temp; $appEnv['TMP'] = [string]$temp
            foreach ($property in $spec.env.PSObject.Properties) { $appEnv[[string]$property.Name] = [string]$property.Value }
            $appPid = [PrivateDesktop]::StartApp($Id, [string]$spec.image, [string]$spec.cwd, $appEnv)
            Write-Json $answer ([ordered]@{ ok=$true; pid=$appPid })
        } catch {
            Write-Json $answer ([ordered]@{ ok=$false; error="$($_ | Out-String)" })
        }
        Remove-Item -LiteralPath $file.FullName -Force
    }
    Start-Sleep -Milliseconds 200
}
exit 0
