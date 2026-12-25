# Opens (or closes) the port for `hwnet serve`. It has no login, so close it
# when you are done measuring. Elevated PowerShell:
#   scripts\bench-firewall.ps1 -Exe C:\Homewire\hwnet.exe
#   scripts\bench-firewall.ps1 -Close
param([string]$Exe = (Join-Path $PSScriptRoot '..\hwnet.exe'), [switch]$Close, [int]$Port = 47992)
$ErrorActionPreference = 'Stop'
Get-NetFirewallRule -DisplayName 'Homewire benchmark*' -ErrorAction SilentlyContinue | Remove-NetFirewallRule
if ($Close) { Write-Host 'Closed.'; return }
$Exe = (Resolve-Path $Exe).Path
foreach ($p in 'UDP', 'TCP') {
    New-NetFirewallRule -DisplayName "Homewire benchmark $p" -Direction Inbound -Action Allow -Protocol $p `
        -LocalPort $Port -Program $Exe -RemoteAddress LocalSubnet -Profile Private | Out-Null
}
Write-Host "Open: UDP and TCP $Port from the local subnet. Run with -Close afterwards."
