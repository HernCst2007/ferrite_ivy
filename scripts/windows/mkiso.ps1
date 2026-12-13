# Builds the UEFI payload images for the live medium:
#   build\ferrite-usb.img  FAT16 image with the loader, the release kernel,
#                          the initramfs and the kernel command line.
#   build\ferrite.iso      ISO9660 + El Torito (EFI) wrapper around that image.
# No external tools: the FAT16 and ISO structures are written by hand here.
param(
    [string]$Kernel = "target\x86_64-unknown-none\release\ferrite",
    [string]$Initrd = "build\initramfs.cpio",
    [string]$Loader = "loader\target\x86_64-unknown-uefi\release\ferrite-loader.efi",
    [string]$Cmdline = "console=ttyS0 fbcon",
    [string]$Image = "build\ferrite-usb.img",
    [string]$Iso = "build\ferrite.iso"
)
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $Root
$BuildDir = Join-Path $Root "build"
New-Item -ItemType Directory -Force $BuildDir | Out-Null

function Resolve-Abs([string]$p) {
    if ([IO.Path]::IsPathRooted($p)) { return $p }
    return (Join-Path $Root $p)
}
$Kernel = Resolve-Abs $Kernel
$Initrd = Resolve-Abs $Initrd
$Loader = Resolve-Abs $Loader
$Image = Resolve-Abs $Image
$Iso = Resolve-Abs $Iso

if (-not (Test-Path $Loader)) {
    Write-Host "building the UEFI loader..."
    Push-Location (Join-Path $Root "loader")
    try {
        & cargo build --release --target x86_64-unknown-uefi
        if ($LASTEXITCODE -ne 0) { throw "loader build failed" }
    } finally { Pop-Location }
}
foreach ($f in @($Kernel, $Initrd, $Loader)) {
    if (-not (Test-Path $f)) { throw "missing input: $f" }
}

# ---- FAT16 layout (pinned: do not recompute) --------------------------------
$BPS = 512
$SPC = 4
$RESERVED = 1
$FATS = 2
$ROOT_ENTRIES = 512
$TOTAL = 32768            # 16 MiB
$FAT_SECTORS = 32
$ROOT_SECTORS = 32
$DATA_START = 97          # 1 + 2*32 + 32
$CLUSTER_BYTES = $BPS * $SPC

$Img = New-Object byte[] ($TOTAL * $BPS)
$Fat = New-Object 'uint16[]' ($FAT_SECTORS * $BPS / 2)
$Fat[0] = 0xFFF8
$Fat[1] = 0xFFFF
$NextCluster = 2
$Dirs = @{}

function Cluster-Offset([int]$c) { return ($DATA_START + ($c - 2) * $SPC) * $BPS }

function Alloc-Clusters([int]$n) {
    $first = $script:NextCluster
    for ($i = 0; $i -lt $n; $i++) {
        $c = $script:NextCluster
        $script:NextCluster++
        if ($i -eq $n - 1) { $script:Fat[$c] = 0xFFFF } else { $script:Fat[$c] = [uint16]($c + 1) }
    }
    return $first
}

function Put-Clusters([int]$first, [byte[]]$data) {
    $c = $first
    $off = 0
    while ($off -lt $data.Length) {
        $n = [math]::Min($CLUSTER_BYTES, $data.Length - $off)
        [Array]::Copy($data, $off, $script:Img, (Cluster-Offset $c), $n)
        $off += $n
        if ($off -lt $data.Length) { $c = $script:Fat[$c] }
    }
}

function New-Dir([string]$path) { $script:Dirs[$path] = New-Object Collections.ArrayList }

function Add-Entry([string]$path, [byte[]]$e) {
    if (-not $script:Dirs.ContainsKey($path)) { throw "no dir [$path]; have: $(($script:Dirs.Keys) -join ',')" }
    [void]$script:Dirs[$path].Add($e)
}

function Entry-83([string]$name11, [byte]$attr, [int]$cluster, [int]$size) {
    $e = New-Object byte[] 32
    for ($i = 0; $i -lt 11; $i++) { $e[$i] = [byte][char]$name11[$i] }
    $e[11] = $attr
    $cl = [BitConverter]::GetBytes([uint16]$cluster)
    [Array]::Copy($cl, 0, $e, 26, 2)
    $sz = [BitConverter]::GetBytes([uint32]$size)
    [Array]::Copy($sz, 0, $e, 28, 4)
    return ,$e
}

function Lfn-Checksum([string]$name11) {
    $sum = 0
    foreach ($b in [Text.Encoding]::ASCII.GetBytes($name11)) {
        $sum = ((($sum -band 1) * 0x80) + ($sum -shr 1) + $b) -band 0xFF
    }
    return $sum
}

# Long-name entries are needed for anything that does not fit 8.3
# (initramfs.cpio), so the UEFI loader can open it by its real name.
function Lfn-Entries([string]$longName, [string]$short11) {
    $cs = Lfn-Checksum $short11
    $n = [int][math]::Ceiling(($longName.Length + 1) / 13)
    $total = $n * 13
    $u = New-Object 'uint16[]' $total
    for ($i = 0; $i -lt $total; $i++) { $u[$i] = 0xFFFF }
    for ($i = 0; $i -lt $longName.Length; $i++) { $u[$i] = [uint16][char]$longName[$i] }
    $u[$longName.Length] = 0
    $offs = @(1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30)
    $out = New-Object Collections.ArrayList
    for ($k = $n; $k -ge 1; $k--) {
        $e = New-Object byte[] 32
        $seq = [byte]$k
        if ($k -eq $n) { $seq = $seq -bor 0x40 }
        $e[0] = $seq
        $e[11] = 0x0F
        $e[13] = [byte]$cs
        $base = ($k - 1) * 13
        for ($j = 0; $j -lt 13; $j++) {
            $v = [BitConverter]::GetBytes($u[$base + $j])
            $e[$offs[$j]] = $v[0]
            $e[$offs[$j] + 1] = $v[1]
        }
        [void]$out.Add($e)
    }
    return $out
}

function Add-File([string]$dir, [string]$short11, [byte[]]$data, [string]$longName = "") {
    if ($longName) {
        foreach ($e in (Lfn-Entries $longName $short11)) { Add-Entry $dir $e }
    }
    $n = [int][math]::Ceiling($data.Length / $CLUSTER_BYTES)
    $first = 0
    if ($n -gt 0) {
        $first = Alloc-Clusters $n
        Put-Clusters $first $data
    }
    Add-Entry $dir (Entry-83 $short11 0x20 $first $data.Length)
}

# Writes a directory's clusters and returns its first cluster. "." and ".."
# go in first, so they are inserted after the deferred child entries.
function Flush-Dir([string]$path, [int]$selfClusterExpected = 0) {
    $list = $script:Dirs[$path]
    $n = [int][math]::Ceiling((($list.Count + 2) * 32) / $CLUSTER_BYTES)
    if ($n -lt 1) { $n = 1 }
    $first = Alloc-Clusters $n
    $buf = New-Object byte[] ($n * $CLUSTER_BYTES)
    $dot = Entry-83 ".          " 0x10 $first 0
    $parentCluster = if ($selfClusterExpected -ne 0) { $selfClusterExpected } else { $first }
    $dotdot = Entry-83 "..         " 0x10 $parentCluster 0
    [Array]::Copy($dot, 0, $buf, 0, 32)
    [Array]::Copy($dotdot, 0, $buf, 32, 32)
    for ($i = 0; $i -lt $list.Count; $i++) {
        [Array]::Copy($list[$i], 0, $buf, ($i + 2) * 32, 32)
    }
    Put-Clusters $first $buf
    return $first
}

# ---- assemble the volume ----------------------------------------------------
$KernelBytes = [IO.File]::ReadAllBytes($Kernel)
$InitrdBytes = [IO.File]::ReadAllBytes($Initrd)
$LoaderBytes = [IO.File]::ReadAllBytes($Loader)
$CmdlineBytes = [Text.Encoding]::ASCII.GetBytes($Cmdline)

New-Dir "/"
New-Dir "EFI"
New-Dir "EFI/BOOT"
New-Dir "EFI/ferrite"

# Kernel first: 3.7 MB stays contiguous.
Add-File "EFI/ferrite" "FERRITE    " $KernelBytes
Add-File "EFI/ferrite" "INITRA~1CPI" $InitrdBytes "initramfs.cpio"
Add-File "EFI/ferrite" "CMDLINE TXT" $CmdlineBytes
Add-File "EFI/BOOT" "BOOTX64 EFI" $LoaderBytes

$bootCluster = Flush-Dir "EFI/BOOT"
Add-Entry "EFI" (Entry-83 "BOOT       " 0x10 $bootCluster 0)
$ferriteCluster = Flush-Dir "EFI/ferrite"
Add-Entry "EFI" (Entry-83 "FERRITE    " 0x10 $ferriteCluster 0)
$efiCluster = Flush-Dir "EFI"
Add-Entry "/" (Entry-83 "EFI        " 0x10 $efiCluster 0)

# Root directory region: fixed sectors [65, 97).
$rootEntries = $script:Dirs["/"]
if ($rootEntries.Count -gt $ROOT_ENTRIES) { throw "root directory overflow" }
$rootOff = ($RESERVED + $FATS * $FAT_SECTORS) * $BPS
for ($i = 0; $i -lt $rootEntries.Count; $i++) {
    [Array]::Copy($rootEntries[$i], 0, $Img, $rootOff + $i * 32, 32)
}

# Boot sector.
$bs = New-Object byte[] 512
$bs[0] = 0xEB; $bs[1] = 0x3C; $bs[2] = 0x90
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("FERRITE "), 0, $bs, 3, 8)
[Array]::Copy([BitConverter]::GetBytes([uint16]$BPS), 0, $bs, 11, 2)
$bs[13] = [byte]$SPC
[Array]::Copy([BitConverter]::GetBytes([uint16]$RESERVED), 0, $bs, 14, 2)
$bs[16] = [byte]$FATS
[Array]::Copy([BitConverter]::GetBytes([uint16]$ROOT_ENTRIES), 0, $bs, 17, 2)
[Array]::Copy([BitConverter]::GetBytes([uint16]$TOTAL), 0, $bs, 19, 2)
$bs[21] = 0xF8
[Array]::Copy([BitConverter]::GetBytes([uint16]$FAT_SECTORS), 0, $bs, 22, 2)
[Array]::Copy([BitConverter]::GetBytes([uint16]32), 0, $bs, 24, 2)   # sectors/track
[Array]::Copy([BitConverter]::GetBytes([uint16]64), 0, $bs, 26, 2)   # heads
[Array]::Copy([BitConverter]::GetBytes([uint32]0), 0, $bs, 28, 4)    # hidden
[Array]::Copy([BitConverter]::GetBytes([uint32]0), 0, $bs, 32, 4)    # total32
$bs[36] = 0x80
$bs[38] = 0x29
[Array]::Copy([BitConverter]::GetBytes([uint32]0x46525254), 0, $bs, 39, 4)
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("FERRITE    "), 0, $bs, 43, 11)
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("FAT16   "), 0, $bs, 54, 8)
$bs[510] = 0x55
$bs[511] = 0xAA
[Array]::Copy($bs, 0, $Img, 0, 512)

# Both FAT copies.
$fatBytes = New-Object byte[] ($FAT_SECTORS * $BPS)
[Buffer]::BlockCopy($Fat, 0, $fatBytes, 0, $Fat.Length * 2)
for ($k = 0; $k -lt $FATS; $k++) {
    [Array]::Copy($fatBytes, 0, $Img, ($RESERVED + $k * $FAT_SECTORS) * $BPS, $fatBytes.Length)
}

[IO.File]::WriteAllBytes($Image, $Img)
$used = ([int]$script:NextCluster - 2) * $CLUSTER_BYTES
# Parens around the product: -f binds tighter than *, otherwise the format
# result (a string) gets repeated by the multiplication.
Write-Host ("{0} ({1} bytes, {2} data bytes used of {3})" -f $Image, $Img.Length, $used, (($TOTAL - $DATA_START) * $BPS))