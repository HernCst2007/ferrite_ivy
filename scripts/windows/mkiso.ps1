# Builds the UEFI payload images for the live medium:
#   build\ferrite-usb.img  FAT16 image with the loader, the release kernel,
#                          the initramfs and the kernel command line.
#   build\ferrite.iso      ISO9660 + El Torito (EFI) wrapper around that image.
# No external tools: the FAT16 and ISO structures are written by hand here.
param(
    [string]$Kernel = "target\x86_64-unknown-none\release\ferrite",
    [string]$Initrd = "build\initramfs.cpio",
    [string]$Loader = "loader\target\x86_64-unknown-uefi\release\ferrite-loader.efi",
    [string]$Cmdline = "console=ttyS0 fbcon ip=dhcp",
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

$KernelBytes = [IO.File]::ReadAllBytes($Kernel)
$InitrdBytes = [IO.File]::ReadAllBytes($Initrd)
$LoaderBytes = [IO.File]::ReadAllBytes($Loader)
$CmdlineBytes = [Text.Encoding]::ASCII.GetBytes($Cmdline)

# ---- FAT16 layout (dynamic: min 16 MiB, up to 2 GiB) ------------------------
$BPS = 512
$RESERVED = 1
$FATS = 2
$ROOT_ENTRIES = 512
$ROOT_SECTORS = 32
$MIN_TOTAL = 32768        # 16 MiB floor
$MAX_TOTAL = 4194304      # 2 GiB FAT16 limit
$FileSizes = @($KernelBytes.Length, $InitrdBytes.Length, $LoaderBytes.Length, $CmdlineBytes.Length)
$SPC = 0
$TOTAL = 0
$FAT_SECTORS = 0
foreach ($trySPC in @(4, 8, 16, 32, 64)) {
    $tryCB = $BPS * $trySPC
    $clustersNeeded = 8   # 3 subdirectories plus slack for LFN entries
    foreach ($len in $FileSizes) {
        $clustersNeeded += [int][math]::Ceiling($len / $tryCB)
    }
    $tryTotal = $MIN_TOTAL
    $ok = $false
    while ($tryTotal -le $MAX_TOTAL) {
        $fat = 1
        for ($i = 0; $i -lt 8; $i++) {
            $dataSectors = $tryTotal - $RESERVED - $ROOT_SECTORS - $FATS * $fat
            if ($dataSectors -le 0) { break }
            $cl = [int][math]::Floor($dataSectors / $trySPC)
            $need = [int][math]::Ceiling((($cl + 2) * 2) / $BPS)
            if ($need -lt 1) { $need = 1 }
            if ($need -eq $fat) { break }
            $fat = $need
        }
        $dataSectors = $tryTotal - $RESERVED - $ROOT_SECTORS - $FATS * $fat
        if ($dataSectors -le 0) { break }
        $clusters = [int][math]::Floor($dataSectors / $trySPC)
        if ($clusters -gt 65524) { break }   # FAT16 max cluster count; try a larger SPC
        if ($clusters -ge 4085 -and $clusters -ge $clustersNeeded) {
            $ok = $true
            $SPC = $trySPC
            $TOTAL = $tryTotal
            $FAT_SECTORS = $fat
            break
        }
        $tryTotal += 2048
    }
    if ($ok) { break }
}
if ($SPC -eq 0) {
    throw "image files need more than the 2 GiB FAT16 limit (FAT32 would be required)"
}
$DATA_START = $RESERVED + $FATS * $FAT_SECTORS + $ROOT_SECTORS
$CLUSTER_BYTES = $BPS * $SPC

$Img = New-Object byte[] ($TOTAL * $BPS)
$Fat = New-Object 'uint16[]' ($FAT_SECTORS * $BPS / 2)
$Fat[0] = 0xFFF8
$Fat[1] = 0xFFFF
$NextCluster = 2
$Dirs = @{}
$DirCluster = @{}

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

# Reserves the cluster chain of a directory and returns its first cluster.
# Reservations run top-down so a child can point at its parent's cluster.
function Reserve-Dir([string]$path) {
    $n = [int][math]::Ceiling((($script:Dirs[$path].Count + 2) * 32) / $CLUSTER_BYTES)
    if ($n -lt 1) { $n = 1 }
    $first = Alloc-Clusters $n
    $script:DirCluster[$path] = $first
    return $first
}

# Writes a directory's entries into the clusters reserved for it. "." points
# at the directory itself and ".." at its parent (0 for the root).
function Write-Dir([string]$path, [int]$parentCluster) {
    $list = $script:Dirs[$path]
    $first = $script:DirCluster[$path]
    $n = [int][math]::Ceiling((($list.Count + 2) * 32) / $CLUSTER_BYTES)
    if ($n -lt 1) { $n = 1 }
    $buf = New-Object byte[] ($n * $CLUSTER_BYTES)
    $dot = Entry-83 ".          " 0x10 $first 0
    $dotdot = Entry-83 "..         " 0x10 $parentCluster 0
    [Array]::Copy($dot, 0, $buf, 0, 32)
    [Array]::Copy($dotdot, 0, $buf, 32, 32)
    for ($i = 0; $i -lt $list.Count; $i++) {
        [Array]::Copy($list[$i], 0, $buf, ($i + 2) * 32, 32)
    }
    Put-Clusters $first $buf
}

# Patches the cluster field of an already created directory entry.
function Set-Cluster([byte[]]$entry, [int]$cluster) {
    [Array]::Copy([BitConverter]::GetBytes([uint16]$cluster), 0, $entry, 26, 2)
}

# ---- assemble the volume ----------------------------------------------------
New-Dir "/"
New-Dir "EFI"
New-Dir "EFI/BOOT"
New-Dir "EFI/ferrite"

# Kernel first: 3.7 MB stays contiguous.
Add-File "EFI/ferrite" "FERRITE    " $KernelBytes
Add-File "EFI/ferrite" "INITRA~1CPI" $InitrdBytes "initramfs.cpio"
Add-File "EFI/ferrite" "CMDLINE TXT" $CmdlineBytes
Add-File "EFI/BOOT" "BOOTX64 EFI" $LoaderBytes

# Subdirectory entries are created now; their cluster is patched below.
$bootEntry = Entry-83 "BOOT       " 0x10 0 0
Add-Entry "EFI" $bootEntry
$ferriteEntry = Entry-83 "FERRITE    " 0x10 0 0
Add-Entry "EFI" $ferriteEntry
$efiEntry = Entry-83 "EFI        " 0x10 0 0
Add-Entry "/" $efiEntry

# Reserve top-down (parent before children), then write bottom-up.
$efiCluster = Reserve-Dir "EFI"
Set-Cluster $bootEntry (Reserve-Dir "EFI/BOOT")
Set-Cluster $ferriteEntry (Reserve-Dir "EFI/ferrite")
Set-Cluster $efiEntry $efiCluster
Write-Dir "EFI/BOOT" $efiCluster
Write-Dir "EFI/ferrite" $efiCluster
Write-Dir "EFI" 0

# Root directory region: fixed sectors [65, 97).
$rootEntries = $script:Dirs["/"]
if (($rootEntries.Count + 2) -gt $ROOT_ENTRIES) { throw "root directory overflow" }
$rootOff = ($RESERVED + $FATS * $FAT_SECTORS) * $BPS
# The root lives in the fixed region, so "." and ".." both use cluster 0.
[Array]::Copy((Entry-83 ".          " 0x10 0 0), 0, $Img, $rootOff, 32)
[Array]::Copy((Entry-83 "..         " 0x10 0 0), 0, $Img, $rootOff + 32, 32)
for ($i = 0; $i -lt $rootEntries.Count; $i++) {
    [Array]::Copy($rootEntries[$i], 0, $Img, $rootOff + ($i + 2) * 32, 32)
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
if ($TOTAL -lt 65536) {
    [Array]::Copy([BitConverter]::GetBytes([uint16]$TOTAL), 0, $bs, 19, 2)
    [Array]::Copy([BitConverter]::GetBytes([uint32]0), 0, $bs, 32, 4)
} else {
    [Array]::Copy([BitConverter]::GetBytes([uint16]0), 0, $bs, 19, 2)
    [Array]::Copy([BitConverter]::GetBytes([uint32]$TOTAL), 0, $bs, 32, 4)
}
$bs[21] = 0xF8
[Array]::Copy([BitConverter]::GetBytes([uint16]$FAT_SECTORS), 0, $bs, 22, 2)
[Array]::Copy([BitConverter]::GetBytes([uint16]32), 0, $bs, 24, 2)   # sectors/track
[Array]::Copy([BitConverter]::GetBytes([uint16]64), 0, $bs, 26, 2)   # heads
[Array]::Copy([BitConverter]::GetBytes([uint32]0), 0, $bs, 28, 4)    # hidden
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
# ---- ISO9660 + El Torito (EFI, no emulation) -------------------------------
# The FAT image is the El Torito payload: the firmware loads it into memory
# and runs \EFI\BOOT\BOOTX64.EFI from it. Sector count is in 512-byte units,
# load_rba and all ISO addresses are in 2048-byte sectors.
$SEC = 2048
$LBA_PVD = 16
$LBA_BRVD = 17
$LBA_TERM = 18
$LBA_CAT = 19
$LBA_PATH_M = 20        # big-endian path table
$LBA_PATH_L = 21        # little-endian path table
$LBA_ROOT = 22
$LBA_DATA = 23
$VOL_SECTORS = $LBA_DATA + [int]($Img.Length / $SEC)

function Put-Le16([byte[]]$b, [int]$o, [int]$v) { [Array]::Copy([BitConverter]::GetBytes([uint16]$v), 0, $b, $o, 2) }
function Put-Le32([byte[]]$b, [int]$o, [int]$v) { [Array]::Copy([BitConverter]::GetBytes([uint32]$v), 0, $b, $o, 4) }
function Put-Be16([byte[]]$b, [int]$o, [int]$v) { $x = [BitConverter]::GetBytes([uint16]$v); [Array]::Reverse($x); [Array]::Copy($x, 0, $b, $o, 2) }
function Put-Be32([byte[]]$b, [int]$o, [int]$v) { $x = [BitConverter]::GetBytes([uint32]$v); [Array]::Reverse($x); [Array]::Copy($x, 0, $b, $o, 4) }
function Put-Both16([byte[]]$b, [int]$o, [int]$v) { Put-Le16 $b $o $v; Put-Be16 $b ($o + 2) $v }
function Put-Both32([byte[]]$b, [int]$o, [int]$v) { Put-Le32 $b $o $v; Put-Be32 $b ($o + 4) $v }
function Fill([byte[]]$b, [int]$from, [int]$to, [byte]$v) { for ($i = $from; $i -lt $to; $i++) { $b[$i] = $v } }

# ISO 9660 directory record (ECMA-119 9.1).
function Dir-Record([string]$name, [int]$extent, [int]$size, [int]$flags) {
    $n = [Text.Encoding]::ASCII.GetBytes($name)
    $len = 33 + $n.Length
    if ($len % 2 -ne 0) { $len++ }
    $r = New-Object byte[] $len
    $r[0] = [byte]$len
    Put-Both32 $r 2 $extent
    Put-Both32 $r 10 $size
    # Recording date: YYYYMMDD in 7 bytes (ECMA-119 9.1.7).
    [Array]::Copy([byte[]]@(50, 48, 50, 54, 49, 50, 49), 0, $r, 18, 7)
    $r[25] = [byte]$flags
    Put-Both16 $r 28 1
    $r[32] = [byte]$n.Length
    [Array]::Copy($n, 0, $r, 33, $n.Length)
    return ,$r
}

$isoBytes = New-Object byte[] ($VOL_SECTORS * $SEC)

# Primary Volume Descriptor.
$pvd = New-Object byte[] $SEC
$pvd[0] = 1
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("CD001"), 0, $pvd, 1, 5)
$pvd[6] = 1
Fill $pvd 8 40 0x20
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("FERRITE"), 0, $pvd, 40, 7)
Fill $pvd 47 72 0x20
Put-Both32 $pvd 80 $VOL_SECTORS
Put-Both16 $pvd 120 1
Put-Both16 $pvd 124 1
Put-Both16 $pvd 128 $SEC
Put-Both32 $pvd 132 12
Put-Le32 $pvd 140 $LBA_PATH_L
Put-Be32 $pvd 148 $LBA_PATH_M
$rootRec = Dir-Record "`0" $LBA_ROOT $SEC 2
[Array]::Copy($rootRec, 0, $pvd, 156, 34)
Fill $pvd 190 318 0x20
Fill $pvd 318 446 0x20
Fill $pvd 446 574 0x20
Fill $pvd 574 702 0x20
Fill $pvd 702 739 0x20
Fill $pvd 739 776 0x20
Fill $pvd 776 813 0x20
# Volume dates: YYYYMMDDHHMMSScc + GMT offset (ECMA-119 9.1.13).
$stamp = [byte[]]@(50, 48, 50, 54, 49, 50, 49, 51, 48, 48, 48, 48, 48, 48, 48, 48, 0)
foreach ($o in @(813, 830, 847, 864)) { [Array]::Copy($stamp, 0, $pvd, $o, 17) }
$pvd[881] = 1
[Array]::Copy($pvd, 0, $isoBytes, $LBA_PVD * $SEC, $SEC)

# Boot Record Volume Descriptor pointing at the catalog.
$brvd = New-Object byte[] $SEC
$brvd[0] = 0
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("CD001"), 0, $brvd, 1, 5)
$brvd[6] = 1
# Boot system identifier: "EL TORITO SPECIFICATION" zero padded to 32 bytes.
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("EL TORITO SPECIFICATION"), 0, $brvd, 7, 23)
Fill $brvd 30 39 0x00
Put-Le32 $brvd 71 $LBA_CAT
[Array]::Copy($brvd, 0, $isoBytes, $LBA_BRVD * $SEC, $SEC)

# Volume descriptor set terminator.
$term = New-Object byte[] $SEC
$term[0] = 255
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("CD001"), 0, $term, 1, 5)
$term[6] = 1
[Array]::Copy($term, 0, $isoBytes, $LBA_TERM * $SEC, $SEC)

# El Torito boot catalog: validation entry + one no-emulation EFI entry.
$cat = New-Object byte[] $SEC
$cat[0] = 1
$cat[1] = 0xEF
[Array]::Copy([Text.Encoding]::ASCII.GetBytes("FERRITE"), 0, $cat, 4, 7)
Fill $cat 11 28 0x20
# The validation checksum covers all 16 words of the entry, signature
# included, so the signature must be in place before summing.
$cat[30] = 0x55
$cat[31] = 0xAA
$sum = 0
for ($i = 0; $i -lt 32; $i += 2) { $sum = ($sum + [BitConverter]::ToUInt16($cat, $i)) -band 0xFFFF }
$ck = (0x10000 - $sum) -band 0xFFFF
$cat[28] = [byte]($ck -band 0xFF)
$cat[29] = [byte]($ck -shr 8)
$cat[32] = 0x88
# UEFI: Sector Count 0 or 1 means the EFI partition runs from the image start
# to the end of the CD-ROM. Use that for images that overflow the 16-bit field.
$bootSectors = [int]($Img.Length / 512)
if ($bootSectors -gt 65535) { $bootSectors = 1 }
Put-Le16 $cat 38 $bootSectors
Put-Le32 $cat 40 $LBA_DATA
[Array]::Copy($cat, 0, $isoBytes, $LBA_CAT * $SEC, $SEC)

# Path tables: one record for the root, in both endiannesses (ECMA-119 9.4).
# Record: id length, ext attr length, extent, parent number, id, padding.
# A path table record is 12 bytes for the root: identifier length, extended
# attribute length, extent (LE+BE), parent number (LE+BE), identifier 0x00 and
# one padding byte.
$ptL = New-Object byte[] 12
$ptL[0] = 1
Put-Le16 $ptL 2 $LBA_ROOT
Put-Be16 $ptL 4 $LBA_ROOT
Put-Le16 $ptL 6 1
Put-Be16 $ptL 8 1
[Array]::Copy($ptL, 0, $isoBytes, $LBA_PATH_L * $SEC, 12)
$ptM = New-Object byte[] 12
$ptM[0] = 1
Put-Be16 $ptM 2 $LBA_ROOT
Put-Le16 $ptM 4 $LBA_ROOT
Put-Be16 $ptM 6 1
Put-Le16 $ptM 8 1
[Array]::Copy($ptM, 0, $isoBytes, $LBA_PATH_M * $SEC, 12)

$rootDir = New-Object byte[] $SEC
# The "." and ".." identifiers are the bytes 0x00 and 0x01. PowerShell has
# no "`1" escape, so the parent record must be built from the raw byte.
$dot = Dir-Record ([string][char]0) $LBA_ROOT $SEC 2
$dotdot = Dir-Record ([string][char]1) $LBA_ROOT $SEC 2
$fileRec = Dir-Record "EFIBOOT.IMG;1" $LBA_DATA $Img.Length 0
$off = 0
foreach ($e in @($dot, $dotdot, $fileRec)) { [Array]::Copy($e, 0, $rootDir, $off, $e.Length); $off += $e.Length }
[Array]::Copy($rootDir, 0, $isoBytes, $LBA_ROOT * $SEC, $SEC)

[Array]::Copy($Img, 0, $isoBytes, $LBA_DATA * $SEC, $Img.Length)
[IO.File]::WriteAllBytes($Iso, $isoBytes)
Write-Host ("{0} ({1} bytes, {2} sectors of {3})" -f $Iso, $isoBytes.Length, $VOL_SECTORS, $SEC)
