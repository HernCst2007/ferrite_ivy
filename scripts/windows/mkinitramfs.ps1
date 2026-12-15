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
$out = New-Object IO.MemoryStream
$e1 = Newc-Entry "init" 0x81ED $initBytes 1   # S_IFREG | 0755
$out.Write($e1, 0, $e1.Length)
# /bin/sh is the same binary: the shell resolves it through PATH, so running
# it starts a nested shell and exercises clone/execve/wait4 end to end.
$bin = Newc-Entry "bin" 0x41ED ([byte[]]@()) 2   # S_IFDIR | 0755
$out.Write($bin, 0, $bin.Length)
$sh = Newc-Entry "bin/sh" 0x81ED $initBytes 3
$out.Write($sh, 0, $sh.Length)
$e2 = Newc-Entry "TRAILER!!!" 0 ([byte[]]@())
$out.Write($e2, 0, $e2.Length)
[IO.File]::WriteAllBytes((Join-Path $BuildDir "initramfs.cpio"), $out.ToArray())

Write-Host "build\initramfs.cpio ($($out.Length) bytes) <- build\init ($($initBytes.Length) bytes)"
