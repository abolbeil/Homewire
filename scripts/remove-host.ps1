# Undoes setup-host.ps1 and autostart.ps1. Keys stay unless -Keys is given.
param([switch]$Keys)
$ErrorActionPreference = 'Stop'
Get-NetFirewallRule -DisplayName 'Homewire*' -ErrorAction SilentlyContinue | Remove-NetFirewallRule
Unregister-ScheduledTask -TaskName 'Homewire host' -Confirm:$false -ErrorAction SilentlyContinue
if ($Keys) { Remove-Item -Recurse -Force (Join-Path $env:LOCALAPPDATA 'homewire') -ErrorAction SilentlyContinue }
Write-Host 'Removed.'
