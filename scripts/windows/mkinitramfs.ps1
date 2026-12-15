# Builds build\initramfs.cpio (newc) containing the minimal static /init.
# Windows counterpart of scripts/mkinitramfs.sh — no external deps.
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $Root
$BuildDir = Join-Path $Root "build"
New-Item -ItemType Directory -Force $BuildDir | Out-Null

$Tc = (rustup which rustc --toolchain nightly-2026-10-11)
$Obj = Join-Path $BuildDir "init.o"
$Init = Join-Path $BuildDir "init"
& $Tc --edition 2024 --crate-type lib --emit=obj --crate-name init `
    --target x86_64-unknown-linux-gnu -C panic=abort -C opt-level=2 `
    -C relocation-model=static -o $Obj "tests\initramfs\init.rs"
if ($LASTEXITCODE -ne 0) { throw "init compile failed" }

# Link statically with rust-lld (same linker vdso/build.sh falls back to).
# NOTE: no Invoke-Expression/string-built command lines here: a quoted
# linker path plus "-flavor gnu" made PowerShell split the line and
# report "Token '-flavor' unexpected". Call the executables directly.
# libcore is linked (not a third-party dependency, it ships with the pinned
# toolchain) so the bounds/slice-check panic entries resolve; --gc-sections
# keeps only the panicking objects the shell can actually reach.
$CoreDir = & $Tc --print target-libdir --target x86_64-unknown-linux-gnu
$Core = (Get-ChildItem (Join-Path $CoreDir "libcore-*.rlib") | Select-Object -First 1).FullName
if (-not $Core) { throw "libcore rlib not found for x86_64-unknown-linux-gnu" }
if (Get-Command ld.lld -ErrorAction SilentlyContinue) {
    & ld.lld -static -nostdlib --gc-sections -e _start -o $Init $Obj $Core
} else {
    $cand = Join-Path (& $Tc --print sysroot) "lib\rustlib\x86_64-pc-windows-msvc\bin\rust-lld.exe"
    if (-not (Test-Path $cand)) { throw "rust-lld not found: rustup component add llvm-tools --toolchain nightly-2026-10-11" }
    & $cand -flavor gnu -static -nostdlib --gc-sections -e _start -o $Init $Obj $Core
}
if ($LASTEXITCODE -ne 0) { throw "init link failed" }

function Newc-Entry([string]$Name, [uint32]$Mode, [byte[]]$Body, [uint32]$Ino = 1) {
    $NameBytes = [Text.Encoding]::ASCII.GetBytes($Name + "`0")
    $ms = New-Object IO.MemoryStream
    # 070701 + 13 fields of 8 hex digits: ino mode uid gid nlink mtime filesize
    # devmajor devminor rdevmajor rdevminor namesize check
    $fields = @(
        $Ino,                    # ino
        $Mode,                   # mode
        0, 0, 1, 0, $Body.Length,# uid gid nlink mtime filesize
        0, 0, 0, 0,              # devmajor devminor rdevmajor rdevminor
        $NameBytes.Length, 0)    # namesize (incl. NUL) check
    $hdr = "070701" + (($fields | ForEach-Object { "{0:x8}" -f $_ }) -join "")
    $hb = [Text.Encoding]::ASCII.GetBytes($hdr)
    $ms.Write($hb, 0, $hb.Length)
    $ms.Write($NameBytes, 0, $NameBytes.Length)
    while ($ms.Position % 4 -ne 0) { $ms.WriteByte(0) }
    $ms.Write($Body, 0, $Body.Length)
    while ($ms.Position % 4 -ne 0) { $ms.WriteByte(0) }
    $ms.ToArray()
}

$initBytes = [IO.File]::ReadAllBytes($Init)
$apkDir = Join-Path $Root "third_party\apk"
$apkBin = [IO.File]::ReadAllBytes((Join-Path $apkDir "apk.static"))
$apkCa = [IO.File]::ReadAllBytes((Join-Path $apkDir "ca-certificates.crt"))
$out = New-Object IO.MemoryStream
$script:NextIno = 0
function Add-Cpio([string]$Name, [uint32]$Mode, [byte[]]$Body) {
    $script:NextIno++
    $e = Newc-Entry $Name $Mode $Body $script:NextIno
    $out.Write($e, 0, $e.Length)
}
Add-Cpio "init" 0x81ED $initBytes
foreach ($d in @(
    "bin", "sbin", "lib", "lib/apk", "lib/apk/db", "lib/apk/exec",
    "usr", "usr/bin", "usr/lib", "usr/sbin", "usr/share",
    "etc", "etc/apk", "etc/apk/keys", "etc/apk/protected_paths.d", "etc/ssl", "etc/ssl/certs",
    "var", "var/cache", "var/cache/apk", "var/log", "var/tmp",
    "tmp", "run", "root", "home", "home/user", "proc", "sys", "dev", "mnt", "opt", "srv"
)) {
    Add-Cpio $d 0x41ED ([byte[]]@())
}
# /bin/sh is the same binary: the shell resolves it through PATH, so running
# it starts a nested shell and exercises clone/execve/wait4 end to end.
Add-Cpio "bin/sh" 0x81ED $initBytes
Add-Cpio "bin/apk" 0x81ED $apkBin
Add-Cpio "bin/apk.static" 0xA1FF ([Text.Encoding]::ASCII.GetBytes("apk"))
$repos = "https://dl-cdn.alpinelinux.org/alpine/v3.25/main`nhttps://dl-cdn.alpinelinux.org/alpine/v3.25/community`n"
Add-Cpio "etc/apk/repositories" 0x81A4 ([Text.Encoding]::ASCII.GetBytes($repos))
Add-Cpio "etc/apk/arch" 0x81A4 ([Text.Encoding]::ASCII.GetBytes("x86_64`n"))
Add-Cpio "etc/apk/world" 0x81A4 ([byte[]]@())
Add-Cpio "lib/apk/db/installed" 0x81A4 ([byte[]]@())
Add-Cpio "lib/apk/db/triggers" 0x81A4 ([byte[]]@())
foreach ($k in (Get-ChildItem (Join-Path $apkDir "keys") -File)) {
    Add-Cpio ("etc/apk/keys/" + $k.Name) 0x81A4 ([IO.File]::ReadAllBytes($k.FullName))
}
Add-Cpio "etc/ssl/certs/ca-certificates.crt" 0x81A4 $apkCa
Add-Cpio "etc/ssl/cert.pem" 0xA1FF ([Text.Encoding]::ASCII.GetBytes("certs/ca-certificates.crt"))
Add-Cpio "etc/resolv.conf" 0xA1FF ([Text.Encoding]::ASCII.GetBytes("/proc/net/pnp"))
Add-Cpio "etc/passwd" 0x81A4 ([Text.Encoding]::ASCII.GetBytes("root:x:0:0:root:/root:/bin/sh`n"))
Add-Cpio "etc/group" 0x81A4 ([Text.Encoding]::ASCII.GetBytes("root:x:0:`n"))
Add-Cpio "TRAILER!!!" 0 ([byte[]]@())
[IO.File]::WriteAllBytes((Join-Path $BuildDir "initramfs.cpio"), $out.ToArray())

Write-Host "build\initramfs.cpio ($($out.Length) bytes) <- build\init ($($initBytes.Length) bytes)"
