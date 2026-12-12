param([switch]$Release)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $Root

# kernel/build.rs runs "sh" from Git for Windows, which is not on PATH by default.
$GitUsrBin = "C:\Program Files\Git\usr\bin"
if (-not (Get-Command sh -ErrorAction SilentlyContinue)) {
    if (-not (Test-Path "$GitUsrBin\sh.exe")) { throw "sh not found: install Git for Windows" }
    $env:PATH = "$GitUsrBin;$env:PATH"
}

# vdso/build.sh links with ld.lld; rust-lld -flavor gnu is the same linker.
if (-not (Get-Command ld.lld -ErrorAction SilentlyContinue)) {
    $tc = (rustup which rustc --toolchain nightly-2026-10-11)
    $lld = Join-Path (& $tc --print sysroot) "lib\rustlib\x86_64-pc-windows-msvc\bin\rust-lld.exe"
    if (-not (Test-Path $lld)) { throw "rust-lld not found: rustup component add llvm-tools --toolchain nightly-2026-10-11" }
    $env:LD = "$lld -flavor gnu"
}

$cargoArgs = @("build")
if ($Release) { $cargoArgs += "--release" }
cargo @cargoArgs
exit $LASTEXITCODE
