# QEMU boot harness (Windows, TCG): boots the kernel with a given CPU model,
# waits for a serial marker, optionally takes a screendump, prints exit code.
# Usage:
#   boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "init exited"
#   boot.ps1 -Cpu max -Shot build\fb.ppm -Until "USERSPACE"
param(
    [Parameter(Mandatory=$true)][string]$Cpu,
    [string]$Kernel = "target\x86_64-unknown-none\debug\ferrite",
    [string]$Initrd = "",
    [string]$Until = "",
    [string]$Shot = "",
    [int]$TimeoutSec = 600,
    [int]$Port = 4444
)
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $Root
$BuildDir = Join-Path $Root "build"
New-Item -ItemType Directory -Force $BuildDir | Out-Null
$Serial = Join-Path $BuildDir "last-serial.log"
if (Test-Path $Serial) { Remove-Item $Serial -Force }

$Qemu = $null
foreach ($cand in @(
    "$env:LOCALAPPDATA\Programs\qemu\qemu-system-x86_64.exe",
    "C:\tools\qemu\qemu-system-x86_64.exe",
    "$Root\build\qemu\qemu-system-x86_64.exe",
    "$HOME\tools\qemu\qemu-system-x86_64.exe"
)) { if (Test-Path $cand) { $Qemu = $cand; break } }
if (-not $Qemu) {
    $c = Get-Command qemu-system-x86_64 -ErrorAction SilentlyContinue
    if ($c) { $Qemu = $c.Source }
}
if (-not $Qemu) { throw "qemu-system-x86_64 not found (see docs/superpowers/notes/2026-12-12-qemu-install.md)" }

$args = @(
    "-machine", "q35",
    "-cpu", $Cpu,
    "-smp", "4",
    "-m", "2G",
    "-vga", "std",
    "-display", "none",
    "-serial", "file:$Serial",
    "-no-reboot",
    "-device", "isa-debug-exit,iobase=0xf4,iosize=4",
    "-monitor", "tcp:127.0.0.1:$Port,server,nowait",
    "-kernel", $Kernel,
    "-append", "console=ttyS0"
)
if ($Initrd) { $args += @("-initrd", $Initrd) }

$p = Start-Process -FilePath $Qemu -ArgumentList $args -PassThru -NoNewWindow
$deadline = (Get-Date).AddSeconds($TimeoutSec)
$matched = $false
while ((Get-Date) -lt $deadline) {
    if ($p.HasExited) { break }
    if ($Until -and (Test-Path $Serial)) {
        if ((Get-Content $Serial -Raw -ErrorAction SilentlyContinue) -match $Until) { $matched = $true; break }
    }
    Start-Sleep -Milliseconds 500
}

if ($Shot -and -not $p.HasExited) {
    try {
        $client = New-Object Net.Sockets.TcpClient("127.0.0.1", $Port)
        $stream = $client.GetStream()
        $cmd = "screendump $((Resolve-Path (Split-Path $Shot -Parent)).Path)\$((Split-Path $Shot -Leaf))`n"
        # screendump needs an absolute path QEMU can write; use the build dir.
        $absShot = Join-Path $BuildDir "fb.ppm"
        if (Test-Path $absShot) { Remove-Item $absShot -Force }
        $cmd = "screendump $absShot`n"
        $b = [Text.Encoding]::ASCII.GetBytes($cmd)
        $stream.Write($b, 0, $b.Length); $stream.Flush()
        Start-Sleep -Milliseconds 1500
        $stream.Close(); $client.Close()
    } catch { Write-Host "screendump failed: $_" }
}

if (-not $p.HasExited) {
    try {
        $client = New-Object Net.Sockets.TcpClient("127.0.0.1", $Port)
        $stream = $client.GetStream()
        $b = [Text.Encoding]::ASCII.GetBytes("quit`n")
        $stream.Write($b, 0, $b.Length); $stream.Flush()
        $stream.Close(); $client.Close()
        $p.WaitForExit(5000) | Out-Null
    } catch {}
}
if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }

Write-Host "QEMU_EXIT=$($p.ExitCode)"
if ($Shot -and (Test-Path (Join-Path $BuildDir "fb.ppm"))) {
    Copy-Item (Join-Path $BuildDir "fb.ppm") $Shot -Force
    Write-Host "SHOT=$Shot ($((Get-Item $Shot).Length) bytes)"
}
if (Test-Path $Serial) {
    Write-Host "--- serial (last 60 lines) ---"
    Get-Content $Serial -Tail 60
    if ($Until -and -not $matched) { exit 2 }
}
exit 0
