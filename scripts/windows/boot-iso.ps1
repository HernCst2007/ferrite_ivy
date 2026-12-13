# Boots the UEFI ISO through OVMF (the pendrive test, minus the pendrive).
# Same options as boot.ps1 plus the defaults for disk images.
param(
    [string]$Iso = "build\ferrite.iso",
    [string]$Until = "USERSPACE",
    [string]$Hmp = "",
    [string]$Then = "",
    [string]$Shot = "",
    [int]$TimeoutSec = 600,
    [int]$Port = 4444,
    [string]$Cpu = "IvyBridge"
)
& (Join-Path $PSScriptRoot "boot.ps1") -Cpu $Cpu -Iso $Iso -Until $Until -Hmp $Hmp -Then $Then -Shot $Shot -TimeoutSec $TimeoutSec -Port $Port
exit $LASTEXITCODE
