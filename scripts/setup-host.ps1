# Prepares the Windows desktop: key, certificate and firewall rules.
# Run in an elevated PowerShell:
#   powershell -ExecutionPolicy Bypass -File scripts\setup-host.ps1 -Exe C:\Homewire\homewire-host.exe
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\homewire-host.exe'),
    [int]$Port = 47990,
    [int]$PairPort = 47991
)
$ErrorActionPreference = 'Stop'
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Open PowerShell with "Run as administrator" first; firewall rules need it.'
}
$Exe = (Resolve-Path $Exe).Path

& $Exe init
if ($LASTEXITCODE -ne 0) { throw 'Creating the key failed.' }

# Inbound UDP, only this program, only from the local subnet, only on networks
# marked Private. Nothing is opened towards the internet.
Get-NetFirewallRule -DisplayName 'Homewire*' -ErrorAction SilentlyContinue | Remove-NetFirewallRule
$common = @{
    Direction = 'Inbound'; Action = 'Allow'; Protocol = 'UDP'
    Program = $Exe; RemoteAddress = 'LocalSubnet'; Profile = 'Private'
}
New-NetFirewallRule -DisplayName 'Homewire host' -LocalPort $Port @common | Out-Null
New-NetFirewallRule -DisplayName 'Homewire pairing' -LocalPort $PairPort @common | Out-Null
New-NetFirewallRule -DisplayName 'Homewire search' -LocalPort 47993 @common | Out-Null

Get-NetConnectionProfile | ForEach-Object {
    if ($_.NetworkCategory -eq 'Private' -or $_.NetworkCategory -eq 'DomainAuthenticated') {
        Write-Host "OK    $($_.InterfaceAlias): network '$($_.Name)' is $($_.NetworkCategory)"
    } else {
        Write-Warning "$($_.InterfaceAlias): network '$($_.Name)' is Public, so the rules do not apply there."
        Write-Host    "      If this is your home network: Set-NetConnectionProfile -InterfaceAlias '$($_.InterfaceAlias)' -NetworkCategory Private"
    }
}
Write-Host "Firewall rules are in place for $Exe (UDP $Port and $PairPort)."
