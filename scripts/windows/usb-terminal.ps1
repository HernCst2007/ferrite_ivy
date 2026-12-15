# Regression: the init prompt must stay intact while the mouse moves and
# while the USB HID reports arrive.
#
# Case 1 (default command line): the console shows the typed line verbatim:
#   - no "mouse dx=" from the init
#   - no per-report "usb-ehci: hid dev=N ..." dumps
#   - the keyboard still works ("which sh" -> /bin/sh)
# Case 2 (ferrite.verbose): the HID dumps stay available for debugging.
param(
    [string]$Kernel = "target\x86_64-unknown-none\release\ferrite",
    [string]$Initrd = "build\initramfs.cpio",
    [int]$TimeoutSec = 300
)
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $Root
$Boot = Join-Path $PSScriptRoot "boot.ps1"
$Usb = "-usb -device usb-kbd,bus=usb-bus.0 -device usb-mouse,bus=usb-bus.0"
$failed = 0

function Check([string]$name, [bool]$ok, [string]$detail) {
    if ($ok) { Write-Host ("PASS: {0}" -f $name) }
    else { Write-Host ("FAIL: {0} -- {1}" -f $name, $detail); $script:failed++ }
}

# --- case 1: default command line ---
& powershell -NoProfile -File $Boot -Cpu IvyBridge -Kernel $Kernel -Initrd $Initrd -Append "console=ttyS0" -Until "USERSPACE" -Hmp "sendkey w;mouse_move 20 10;sendkey h;sendkey i;sendkey c;sendkey h;sendkey spc;sendkey s;sendkey h;sendkey ret;sendkey q;sendkey ret" -Then "bin/sh" -QemuExtra $Usb -TimeoutSec $TimeoutSec *> build\usb-terminal-1.log
$log = Get-Content build\last-serial.log -Raw -ErrorAction SilentlyContinue
if (-not $log) { $log = "" }
Check "serial log captured" ($log.Length -gt 0) "no serial log"
Check "typed line intact" ($log -match "ferrite-init .*which sh") "the echoed line was broken"
Check "PATH resolved the command" ($log -match "/bin/sh") "which sh failed"
Check "no mouse output" ($log -notmatch "mouse dx=") "the init still prints the mouse"
Check "no per-report HID dump" ($log -notmatch "usb-ehci: hid dev=\d+ got=") "raw HID dumps on the console"
Check "no per-report completion dump" ($log -notmatch "complete token=") "completion dumps on the console"
Check "HID attach still logged" ($log -match "usb-ehci: hid keyboard dev=1") "attach line missing"
Check "clean shutdown" ($log -match "init exited with status 0x0") "init did not exit cleanly"

# --- case 2: verbose keeps the HID dumps ---
& powershell -NoProfile -File $Boot -Cpu IvyBridge -Kernel $Kernel -Initrd $Initrd -Append "console=ttyS0 ferrite.verbose" -Until "USERSPACE" -Hmp "mouse_move 20 10;sendkey q;sendkey ret" -Then "usb-ehci: hid dev=1" -QemuExtra $Usb -TimeoutSec $TimeoutSec *> build\usb-terminal-2.log
$log = Get-Content build\last-serial.log -Raw -ErrorAction SilentlyContinue
if (-not $log) { $log = "" }
Check "verbose keeps the HID dumps" ($log -match "usb-ehci: hid dev=1 got=") "no dump with ferrite.verbose"

if ($failed -gt 0) { Write-Host "$failed check(s) failed"; exit 1 }
Write-Host "all checks passed"
exit 0
