# Starts the host when you sign in, with administrator rights so it can also
# control elevated windows. Elevated PowerShell:
#   scripts\autostart.ps1 -Exe C:\Homewire\homewire-host.exe [-HostArgs 'run --clipboard']
param([string]$Exe = (Join-Path $PSScriptRoot '..\homewire-host.exe'), [string]$HostArgs = 'run')
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path
$action = New-ScheduledTaskAction -Execute $Exe -Argument $HostArgs
$user = "$env:USERDOMAIN\$env:USERNAME"
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit 0 -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) `
    -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName 'Homewire host' -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
Write-Host "'Homewire host' starts at sign-in. Start it now with: Start-ScheduledTask 'Homewire host'"
