# QEMU boot harness (Windows, TCG): boots the kernel with a given CPU model,
# waits for a serial marker, optionally takes a screendump, prints exit code.
# Usage:
#   boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "init exited"
#   boot.ps1 -Cpu max -Shot build\fb.ppm -Until "USERSPACE"
param(
    [Parameter(Mandatory=$true)][string]$Cpu,
    [string]$Kernel = "target\x86_64-unknown-none\debug\ferrite",
    [string]$Initrd = "",
    # fbcon is opt-in (see kernel/src/fb.rs): add "fbcon" or "console=tty0"
    # to mirror the log to the framebuffer and get a non-blank screendump.
    [string]$Append = "console=ttyS0",
    [string]$Until = "",
    [string]$Shot = "",
    [int]$TimeoutSec = 600,
    [int]$Port = 4444,
    # HMP commands (';'-separated) sent after the -Until marker matches, e.g.
    # "sendkey h;sendkey i;sendkey ret;mouse_move 10 -5". -Then is a second
    # serial marker waited for afterwards (proof the guest reacted).
    [string]$Hmp = "",
    [int]$HmpDelayMs = 200,
    [string]$Then = "",
    # -Iso boots a UEFI ISO through OVMF instead of -kernel/-initrd.
    [string]$Iso = "",
    # Extra QEMU arguments appended verbatim (split on whitespace), e.g.
    # "-device ich9-usb-uhci1,id=uhci1 -device usb-kbd,bus=uhci1.0".
    [string]$QemuExtra = ""
)
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $Root
$BuildDir = Join-Path $Root "build"
New-Item -ItemType Directory -Force $BuildDir | Out-Null
$Serial = Join-Path $BuildDir "last-serial.log"
$QemuErr = Join-Path $BuildDir "qemu-stderr.log"
if (Test-Path $Serial) { Remove-Item $Serial -Force }
if (Test-Path $QemuErr) { Remove-Item $QemuErr -Force }

# Resolve kernel/initrd to absolute paths BEFORE launching QEMU.
# (Start-Process inherits the caller's cwd, not $Root, so relative
#  -kernel/-initrd paths silently miss and QEMU exits before opening
#  the serial file -- that was the QEMU_EXIT= / missing-log symptom.)
function Resolve-Abs([string]$p) {
    if ([IO.Path]::IsPathRooted($p)) { return $p }
    return (Join-Path $Root $p)
}
$IsoAbs = ""
$KernelAbs = ""
$InitrdAbs = ""
if ($Iso) {
    $IsoAbs = Resolve-Abs $Iso
    if (-not (Test-Path $IsoAbs)) { throw "ISO not found: $IsoAbs (build it first: scripts\windows\mkiso.ps1)" }
} else {
    $KernelAbs = Resolve-Abs $Kernel
    if (-not (Test-Path $KernelAbs)) { throw "kernel not found: $KernelAbs (build it first: scripts\windows\build.ps1)" }
    if ($Initrd) {
        $InitrdAbs = Resolve-Abs $Initrd
        if (-not (Test-Path $InitrdAbs)) { throw "initrd not found: $InitrdAbs (build it first: scripts\windows\mkinitramfs.ps1)" }
    }
}
# OVMF: code flash from the QEMU install. No separate vars flash: this build
# ships none, and the Debian-sized 540,672-byte image maps badly on QEMU/Windows
# (firmware never prints anything). Code-only pflash keeps vars in RAM, which
# is all a live boot needs. The copy lives in build\ because QEMU on Windows
# mishandles spaces in -drive.
if ($Iso) {
    $FwCode = Join-Path $BuildDir "ovmf-code.fd"
    if (-not (Test-Path $FwCode)) {
        $src = Join-Path $env:ProgramFiles "qemu\share\edk2-x86_64-code.fd"
        if (-not (Test-Path $src)) { throw "OVMF code flash not found: $src" }
        Copy-Item $src $FwCode
    }
}

$SerialQ = $Serial -replace '\\', '/'

$Qemu = $null
foreach ($cand in @(
    "$env:ProgramFiles\qemu\qemu-system-x86_64.exe",
    "${env:ProgramFiles(x86)}\qemu\qemu-system-x86_64.exe",
    "$env:LOCALAPPDATA\Programs\qemu\qemu-system-x86_64.exe",
    "C:\tools\qemu\qemu-system-x86_64.exe",
    "$Root\build\qemu\qemu-system-x86_64.exe",
    "$HOME\tools\qemu\qemu-system-x86_64.exe"
)) { if ($cand -and (Test-Path $cand)) { $Qemu = $cand; break } }
if (-not $Qemu) {
    $c = Get-Command qemu-system-x86_64 -ErrorAction SilentlyContinue
    if ($c) { $Qemu = $c.Source }
}
if (-not $Qemu) { throw "qemu-system-x86_64 not found (see docs/superpowers/notes/2026-12-12-qemu-install.md)" }
Write-Host "QEMU=$Qemu"
if ($IsoAbs) { Write-Host "ISO=$IsoAbs" } else { Write-Host "KERNEL=$KernelAbs" }
if ($InitrdAbs) { Write-Host "INITRD=$InitrdAbs" }
Write-Host "SERIAL=$Serial"

$qargs = @(
    "-machine", "q35",
    "-cpu", $Cpu,
    "-smp", "4",
    "-m", "2G",
    "-vga", "std",
    "-display", "none",
    "-serial", "file:$SerialQ",
    "-no-reboot",
    "-device", "isa-debug-exit,iobase=0xf4,iosize=4",
    "-monitor", ("tcp:127.0.0.1:{0},server,nowait" -f $Port)
)
if ($QemuExtra) {
    foreach ($tok in ($QemuExtra -split '\s+' | Where-Object { $_ -ne "" })) { $qargs += $tok }
}
if ($IsoAbs) {
    $qargs += @(
        "-drive", "if=pflash,format=raw,readonly=on,file=$FwCode",
        "-cdrom", $IsoAbs,
        "-boot", "d"
    )
} else {
    $qargs += @("-kernel", $KernelAbs, "-append", $Append)
    if ($InitrdAbs) { $qargs += @("-initrd", $InitrdAbs) }
}
Write-Host "QEMU_ARGS=$($qargs -join ' ')"
# Guard: Start-Process rejects null elements in -ArgumentList; fail with a
# clear message naming the offending variable instead of a binding error.
foreach ($a in $qargs) {
    if ($null -eq $a -or $a -eq "") { throw "argumento QEMU vazio/nulo detectado (verifique \$Cpu/\$KernelAbs/\$SerialQ/\$Port acima)" }
}

# Launch through .NET Process (not Start-Process -PassThru): on Windows
# PowerShell 5.1 a Start-Process handle with -RedirectStandardError never
# exposes ExitCode, which made QEMU_EXIT empty even after a clean poweroff.
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $Qemu
$psi.Arguments = ($qargs | ForEach-Object { if ($_ -match '[\s"]') { '"' + ($_ -replace '"','\"') + '"' } else { $_ } }) -join ' '
$psi.UseShellExecute = $false
$psi.RedirectStandardError = $true
$psi.WorkingDirectory = $Root
$p = New-Object System.Diagnostics.Process
$p.StartInfo = $psi
[void]$p.Start()
$stderrTask = $p.StandardError.ReadToEndAsync()
Write-Host "QEMU_PID=$($p.Id)"
$deadline = (Get-Date).AddSeconds($TimeoutSec)
$matched = $false
while ((Get-Date) -lt $deadline) {
    if ($Until -and (Test-Path $Serial)) {
        if ((Get-Content $Serial -Raw -ErrorAction SilentlyContinue) -match $Until) { $matched = $true; break }
    }
    if ($p.HasExited) { break }
    # Poll fast: userspace runs and powers off within a few hundred ms of the
    # USERSPACE marker, so a 500 ms poll made -Shot lose the race to poweroff.
    Start-Sleep -Milliseconds 50
}

if ($Hmp) {
    Start-Sleep -Milliseconds $HmpDelayMs
    try {
        $client = New-Object Net.Sockets.TcpClient("127.0.0.1", $Port)
        $stream = $client.GetStream()
        foreach ($cmd in ($Hmp -split ';')) {
            $b = [Text.Encoding]::ASCII.GetBytes($cmd + [char]10)
            $stream.Write($b, 0, $b.Length)
        }
        $stream.Flush(); Start-Sleep -Milliseconds 100
        $stream.Close(); $client.Close()
    } catch { Write-Host "hmp failed: $_" }
}
if ($Then) {
    $matched = $false
    while ((Get-Date) -lt $deadline) {
        # Check the serial before HasExited: a guest that powers off right after
        # printing the marker would otherwise report a false miss.
        if ((Get-Content $Serial -Raw -ErrorAction SilentlyContinue) -match $Then) { $matched = $true; break }
        if ($p.HasExited) { break }
        Start-Sleep -Milliseconds 50
    }
    if (-not $matched) { Write-Host "THEN_MISS=$Then" }
}

if ($Shot -and -not $p.HasExited) {
    try {
        $client = New-Object Net.Sockets.TcpClient("127.0.0.1", $Port)
        $stream = $client.GetStream()
        # screendump straight to the requested path: copying build\fb.ppm onto
        # itself (the documented default) used to fail and leave no file.
        $absShot = Resolve-Abs $Shot
        if (Test-Path $absShot) { Remove-Item $absShot -Force }
        $cmd = "screendump $($absShot -replace '\\','/')`n"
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
if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue; $p.WaitForExit() | Out-Null }

# QEMU can exit by itself (isa-debug-exit after poweroff); reap it fully
# before reading ExitCode so QEMU_EXIT is exact.
if (-not $p.HasExited) { try { $p.WaitForExit() } catch {} }
$exitCode = $p.ExitCode
Write-Host "QEMU_EXIT=$exitCode"
try {
    $errTxt = $stderrTask.GetAwaiter().GetResult()
    if ($errTxt) { Set-Content -Path $QemuErr -Value $errTxt }
} catch {}
if (Test-Path $QemuErr) {
    $errTxt = Get-Content $QemuErr -Raw -ErrorAction SilentlyContinue
    if ($errTxt) { Write-Host "--- qemu stderr ---"; Write-Host $errTxt }
}
if ($Shot -and (Test-Path (Resolve-Abs $Shot))) {
    $absShot = Resolve-Abs $Shot
    Write-Host "SHOT=$absShot ($((Get-Item $absShot).Length) bytes)"
}
if (Test-Path $Serial) {
    Write-Host "--- serial (last 60 lines) ---"
    Get-Content $Serial -Tail 60
    if ($Until -and -not $matched) { exit 2 }
    exit 0
}
Write-Host "--- serial file nao criado: $Serial ---"
Write-Host "Verifique 'build\qemu-stderr.log' acima (erro fatal do QEMU antes do boot)."
exit 3
