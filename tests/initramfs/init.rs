#![no_std]

//! Interactive `/init`: a small Linux-like shell for the live initramfs.
//!
//! The console TTY runs in canonical mode with echo inside the kernel, so this
//! program receives whole lines and only has to parse them. Every command is a
//! built-in over the raw syscall ABI: no libc, no allocator, no external
//! binary. Buffers are fixed-size statics.
//!
//! Command reference and the researched Linux command catalog: `docs/SHELL.md`.

use core::arch::asm;
use core::panic::PanicInfo;

// ---------------------------------------------------------------------------
// Syscalls (x86-64 Linux numbers implemented by the Ferrite kernel)
// ---------------------------------------------------------------------------
const SYS_READ: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_CLOSE: u64 = 3;
const SYS_POLL: u64 = 7;
const SYS_MMAP: u64 = 9;
const SYS_NANOSLEEP: u64 = 35;
const SYS_UNAME: u64 = 63;
const SYS_GETCWD: u64 = 79;
const SYS_CHDIR: u64 = 80;
const SYS_GETUID: u64 = 102;
const SYS_STATFS: u64 = 137;
const SYS_MOUNT: u64 = 165;
const SYS_UMOUNT2: u64 = 166;
const SYS_REBOOT: u64 = 169;
const SYS_GETDENTS64: u64 = 217;
const SYS_CLOCK_GETTIME: u64 = 228;
const SYS_EXIT_GROUP: u64 = 231;
const SYS_OPENAT: u64 = 257;
const SYS_MKDIRAT: u64 = 258;
const SYS_FSTATAT: u64 = 262;
const SYS_UNLINKAT: u64 = 263;
const SYS_CLONE: u64 = 56;
const SYS_EXECVE: u64 = 59;
const SYS_WAIT4: u64 = 61;

const SIGCHLD: u64 = 17;
const EINTR: i64 = 4;

const AT_FDCWD: i64 = -100;
const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
const AT_REMOVEDIR: u32 = 0x200;

const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_CREAT: u32 = 0o100;
const O_DIRECTORY: u32 = 0o200000;

const POLLIN: i16 = 1;
const IDLE_MS: i64 = 300_000;
const MAX_ARGS: usize = 8;
const EMPTY: &[u8] = b"";

const LINE_MAX: usize = 512;
const IO_MAX: usize = 8192;
const PATH_MAX: usize = 512;

static mut LINE: [u8; LINE_MAX] = [0; LINE_MAX];
static mut IO: [u8; IO_MAX] = [0; IO_MAX];
static mut PATH_A: [u8; PATH_MAX] = [0; PATH_MAX];
static mut PATH_B: [u8; PATH_MAX] = [0; PATH_MAX];
static mut PATH_C: [u8; 64] = [0; 64];
static mut STBUF: [u8; 192] = [0; 192];
static mut COMM: [u8; 64] = [0; 64];
static mut PATH_VAR: [u8; 256] = [0; 256];
static mut FOUND: [u8; PATH_MAX] = [0; PATH_MAX];
static mut ARG_BUF: [u8; 1024] = [0; 1024];
static mut ENV_BUF: [u8; 384] = [0; 384];
static mut ARGV_PTRS: [u64; MAX_ARGS + 1] = [0; MAX_ARGS + 1];
static mut ENV_PTRS: [u64; 4] = [0; 4];
static mut WAIT_STATUS: i32 = 0;

// Default search path used until `export PATH=...` overrides it.
const DEFAULT_PATH: &[u8] = b"/bin:/usr/bin:/sbin:/usr/sbin";

fn line_buf() -> &'static mut [u8; LINE_MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(LINE) }
}
fn io_buf() -> &'static mut [u8; IO_MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(IO) }
}
fn path_a() -> &'static mut [u8; PATH_MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(PATH_A) }
}
fn path_b() -> &'static mut [u8; PATH_MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(PATH_B) }
}
fn path_c() -> &'static mut [u8; 64] {
    unsafe { &mut *core::ptr::addr_of_mut!(PATH_C) }
}
fn comm_buf() -> &'static mut [u8; 64] {
    unsafe { &mut *core::ptr::addr_of_mut!(COMM) }
}
fn path_var() -> &'static mut [u8; 256] {
    unsafe { &mut *core::ptr::addr_of_mut!(PATH_VAR) }
}
fn found_buf() -> &'static mut [u8; PATH_MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(FOUND) }
}
fn arg_buf() -> &'static mut [u8; 1024] {
    unsafe { &mut *core::ptr::addr_of_mut!(ARG_BUF) }
}
fn env_buf() -> &'static mut [u8; 384] {
    unsafe { &mut *core::ptr::addr_of_mut!(ENV_BUF) }
}
fn argv_ptrs() -> &'static mut [u64; MAX_ARGS + 1] {
    unsafe { &mut *core::ptr::addr_of_mut!(ARGV_PTRS) }
}
fn env_ptrs() -> &'static mut [u64; 4] {
    unsafe { &mut *core::ptr::addr_of_mut!(ENV_PTRS) }
}
fn stbuf_ptr() -> *mut u8 {
    core::ptr::addr_of_mut!(STBUF) as *mut u8
}

// Linux stat layout written by the kernel (kernel/src/syscall/fs/stat.rs).
#[repr(C)]
#[derive(Clone, Copy)]
struct KStat {
    dev: u64,
    ino: u64,
    nlink: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    pad0: u32,
    rdev: u64,
    size: i64,
    blksize: i64,
    blocks: i64,
    atime: i64,
    atime_ns: i64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
    unused: [i64; 3],
}

fn st_read() -> KStat {
    unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(STBUF) as *const KStat) }
}

#[repr(C)]
struct Timespec {
    sec: i64,
    nsec: i64,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

#[inline(always)]
unsafe fn syscall3(nr: u64, a: u64, b: u64, c: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("syscall", inlateout("rax") nr as i64 => ret, in("rdi") a, in("rsi") b,
             in("rdx") c, lateout("rcx") _, lateout("r11") _, options(nostack))
    };
    ret
}

#[inline(always)]
unsafe fn syscall6(nr: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("syscall", inlateout("rax") nr as i64 => ret, in("rdi") a, in("rsi") b,
             in("rdx") c, in("r10") d, in("r8") e, in("r9") f,
             lateout("rcx") _, lateout("r11") _, options(nostack))
    };
    ret
}

unsafe fn write_all(fd: i32, bytes: &[u8]) {
    // Raw pointer walk on purpose: slicing would pull core's panic machinery
    // (slice_index_fail) into a binary linked with -nostdlib.
    let mut p = bytes.as_ptr();
    let mut left = bytes.len();
    while left > 0 {
        let n = unsafe { syscall3(SYS_WRITE, fd as u64, p as u64, left as u64) };
        if n <= 0 { return }
        p = unsafe { p.add(n as usize) };
        left -= n as usize;
    }
}

fn out(bytes: &[u8]) {
    unsafe { write_all(1, bytes) }
}

fn out_u64(mut v: u64) {
    let mut b = [0u8; 20];
    let mut i = 20;
    loop {
        i -= 1;
        b[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 { break }
    }
    out(&b[i..]);
}

fn out_i64(v: i64) {
    if v < 0 { out(b"-"); out_u64((-v) as u64) } else { out_u64(v as u64) }
}

/// Right-aligned decimal in a field of `width` characters.
fn out_pad(v: u64, width: usize) {
    let mut b = [b' '; 24];
    let mut i = 24;
    let mut x = v;
    loop {
        i -= 1;
        b[i] = b'0' + (x % 10) as u8;
        x /= 10;
        if x == 0 { break }
    }
    let start = if 24 - i >= width { i } else { 24 - width };
    out(&b[start..]);
}

fn out_02(v: u64) {
    let b = [b'0' + ((v / 10) % 10) as u8, b'0' + (v % 10) as u8];
    out(&b);
}

fn out_hex8(v: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let b = [HEX[(v >> 4) as usize], HEX[(v & 0xf) as usize]];
    out(&b);
}

fn out_hex(mut v: u64, digits: usize) {
    let mut b = [b'0'; 16];
    let mut i = digits;
    while i > 0 {
        i -= 1;
        b[i] = b"0123456789abcdef"[(v & 0xf) as usize];
        v >>= 4;
    }
    out(&b[..digits]);
}

fn out_oct(v: u32) {
    let mut b = [0u8; 11];
    let mut i = 11;
    let mut x = v;
    loop {
        i -= 1;
        b[i] = b'0' + (x & 7) as u8;
        x >>= 3;
        if x == 0 { break }
    }
    out(&b[i..]);
}

fn errno_str(e: i64) -> &'static [u8] {
    match -e {
        1 => b"operacao nao permitida",
        2 => b"arquivo ou diretorio inexistente",
        9 => b"descritor invalido",
        12 => b"memoria insuficiente",
        13 => b"permissao negada",
        17 => b"ja existe",
        20 => b"nao e um diretorio",
        21 => b"e um diretorio",
        22 => b"argumento invalido",
        28 => b"sem espaco no dispositivo",
        30 => b"sistema de arquivos somente leitura",
        36 => b"nome de arquivo muito longo",
        39 => b"diretorio nao vazio",
        _ => b"erro",
    }
}

fn err(cmd: &[u8], path: &[u8], e: i64) {
    out(cmd);
    out(b": ");
    out(path);
    out(b": ");
    out(errno_str(e));
    out(b"\n");
}

fn eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() { return false }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] { return false }
        i += 1;
    }
    true
}

fn starts_at(buf: &[u8], off: usize, p: &[u8]) -> bool {
    if off + p.len() > buf.len() { return false }
    let mut i = 0;
    while i < p.len() {
        if buf[off + i] != p[i] { return false }
        i += 1;
    }
    true
}

fn parse_u64(s: &[u8]) -> u64 {
    let mut v = 0u64;
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c < b'0' || c > b'9' { break }
        v = v * 10 + (c - b'0') as u64;
        i += 1;
    }
    v
}

/// Decimal value only when every byte is a digit (used to spot /proc PIDs).
fn digits_value(s: &[u8]) -> Option<u64> {
    if s.is_empty() { return None }
    let mut v = 0u64;
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c < b'0' || c > b'9' { return None }
        v = v * 10 + (c - b'0') as u64;
        i += 1;
    }
    Some(v)
}

/// Copy `s` into `dst` and terminate it, returning the C string pointer.
fn fill<'a>(dst: &'a mut [u8], s: &[u8]) -> Option<*const u8> {
    if s.len() >= dst.len() { return None }
    let mut i = 0;
    while i < s.len() {
        dst[i] = s[i];
        i += 1;
    }
    dst[s.len()] = 0;
    Some(dst.as_ptr())
}

fn join_path(dir: &[u8], name: &[u8]) -> Option<&'static [u8]> {
    let b = path_b();
    let cap = b.len() - 1;
    let mut i = 0;
    while i < dir.len() && i < cap {
        b[i] = dir[i];
        i += 1;
    }
    if i > 0 && b[i - 1] != b'/' && i < cap {
        b[i] = b'/';
        i += 1;
    }
    let mut k = 0;
    while k < name.len() && i < cap {
        b[i] = name[k];
        i += 1;
        k += 1;
    }
    if k < name.len() { return None }
    Some(&b[..i])
}

fn base_name(p: &[u8]) -> &[u8] {
    let mut i = p.len();
    while i > 0 {
        i -= 1;
        if p[i] == b'/' { return &p[i + 1..] }
    }
    p
}

fn open_dir(path: &[u8]) -> i64 {
    let p = match fill(path_a(), path) {
        Some(p) => p,
        None => return -36,
    };
    unsafe {
        syscall6(SYS_OPENAT, AT_FDCWD as u64, p as u64, (O_RDONLY | O_DIRECTORY) as u64, 0, 0, 0)
    }
}

fn open_read(path: &[u8]) -> i64 {
    let p = match fill(path_a(), path) {
        Some(p) => p,
        None => return -36,
    };
    unsafe { syscall6(SYS_OPENAT, AT_FDCWD as u64, p as u64, O_RDONLY as u64, 0, 0, 0) }
}

fn close_fd(fd: i64) {
    unsafe {
        syscall3(SYS_CLOSE, fd as u64, 0, 0);
    }
}

fn stat_path(path: &[u8], follow: bool) -> i64 {
    let p = match fill(path_a(), path) {
        Some(p) => p,
        None => return -36,
    };
    let flags = if follow { 0 } else { AT_SYMLINK_NOFOLLOW };
    unsafe {
        syscall6(SYS_FSTATAT, AT_FDCWD as u64, p as u64, stbuf_ptr() as u64, flags as u64, 0, 0)
    }
}

fn cat_file(path: &[u8]) -> i32 {
    let fd = open_read(path);
    if fd < 0 {
        err(b"cat", path, fd);
        return 1;
    }
    let io = io_buf();
    loop {
        let n = unsafe { syscall3(SYS_READ, fd as u64, io.as_mut_ptr() as u64, io.len() as u64) };
        if n < 0 {
            err(b"cat", path, n);
            close_fd(fd);
            return 1;
        }
        if n == 0 { break }
        out(&io[..n as usize]);
    }
    close_fd(fd);
    0
}

/// Read up to IO_MAX bytes of `path`; returns the byte count.
fn slurp(path: &[u8]) -> Result<usize, i64> {
    let fd = open_read(path);
    if fd < 0 { return Err(fd) }
    let io = io_buf();
    let mut total = 0;
    loop {
        if total == io.len() { break }
        let n = unsafe {
            syscall3(SYS_READ, fd as u64, io.as_mut_ptr().add(total) as u64, (io.len() - total) as u64)
        };
        if n < 0 {
            close_fd(fd);
            return Err(n);
        }
        if n == 0 { break }
        total += n as usize;
    }
    close_fd(fd);
    Ok(total)
}

/// Current PATH value (NUL-terminated static).
fn path_string() -> &'static [u8] {
    let p = path_var();
    let mut n = 0;
    while n < p.len() && p[n] != 0 { n += 1 }
    &p[..n]
}

fn set_path(s: &[u8]) -> bool {
    let p = path_var();
    if s.len() >= p.len() { return false }
    let mut i = 0;
    while i < s.len() {
        p[i] = s[i];
        i += 1;
    }
    p[s.len()] = 0;
    true
}

/// Executable check done with stat: access(2) for uid 0 succeeds when any
/// execute bit is set, and that is the only rule the shell needs here.
fn is_executable(path: &[u8]) -> bool {
    if stat_path(path, true) < 0 { return false }
    let st = st_read();
    (st.mode & 0o170000) != 0o040000 && st.mode & 0o111 != 0
}

/// Resolve a command name: absolute/relative paths as-is, otherwise each PATH
/// component. Returns the NUL-terminated path in FOUND.
fn resolve(name: &[u8]) -> Option<&'static [u8]> {
    let out = found_buf();
    if name.is_empty() || name.len() >= out.len() - 1 { return None }
    let mut slash = false;
    let mut i = 0;
    while i < name.len() {
        if name[i] == b'/' { slash = true; break }
        i += 1;
    }
    if slash {
        let mut k = 0;
        while k < name.len() {
            out[k] = name[k];
            k += 1;
        }
        out[k] = 0;
        return if is_executable(&out[..k]) { Some(&out[..k]) } else { None };
    }
    let pv = path_string();
    let mut start = 0;
    loop {
        let mut end = start;
        while end < pv.len() && pv[end] != b':' { end += 1 }
        let dir = &pv[start..end];
        let mut k = 0;
        if !dir.is_empty() {
            while k < dir.len() {
                out[k] = dir[k];
                k += 1;
            }
            if out[k - 1] != b'/' {
                out[k] = b'/';
                k += 1;
            }
        } else {
            out[k] = b'.';
            out[k + 1] = b'/';
            k += 2;
        }
        let mut j = 0;
        while j < name.len() && k < out.len() - 1 {
            out[k] = name[j];
            k += 1;
            j += 1;
        }
        if j == name.len() {
            out[k] = 0;
            if is_executable(&out[..k]) { return Some(&out[..k]) }
        }
        if end == pv.len() { break }
        start = end + 1;
    }
    None
}

fn push_bytes(dst: &mut [u8], pos: &mut usize, s: &[u8]) -> bool {
    let mut i = 0;
    while i < s.len() {
        if *pos >= dst.len() - 1 { return false }
        dst[*pos] = s[i];
        *pos += 1;
        i += 1;
    }
    true
}

/// fork + execve + wait4. Returns the child's exit status (or 1 on failure).
fn run_program(path: &[u8], args: &[&[u8]]) -> i32 {
    let pathp = match fill(path_a(), path) {
        Some(p) => p,
        None => {
            err(b"exec", path, -36);
            return 1;
        }
    };
    let ab = arg_buf();
    let argv = argv_ptrs();
    let mut pos = 0;
    let mut i = 0;
    while i < args.len() && i < MAX_ARGS {
        argv[i] = unsafe { ab.as_mut_ptr().add(pos) } as u64;
        if !push_bytes(ab, &mut pos, args[i]) { return 1 }
        ab[pos] = 0;
        pos += 1;
        i += 1;
    }
    argv[i] = 0;

    let eb = env_buf();
    let envp = env_ptrs();
    let mut epos = 0;
    let mut e = 0;
    while e < 3 {
        envp[e] = unsafe { eb.as_mut_ptr().add(epos) } as u64;
        match e {
            0 => {
                if !push_bytes(eb, &mut epos, b"PATH=") || !push_bytes(eb, &mut epos, path_string()) {
                    return 1;
                }
            }
            1 => {
                if !push_bytes(eb, &mut epos, b"HOME=/") { return 1 }
            }
            _ => {
                if !push_bytes(eb, &mut epos, b"TERM=linux") { return 1 }
            }
        }
        eb[epos] = 0;
        epos += 1;
        e += 1;
    }
    envp[3] = 0;

    let pid = unsafe { syscall6(SYS_CLONE, SIGCHLD, 0, 0, 0, 0, 0) };
    if pid < 0 {
        err(b"exec", path, pid);
        return 1;
    }
    if pid == 0 {
        unsafe {
            syscall3(SYS_EXECVE, pathp as u64, argv.as_ptr() as u64, envp.as_ptr() as u64);
        }
        out(b"exec: falhou: ");
        out(path);
        out(b"\n");
        unsafe { exit(127) };
    }
    let mut r;
    loop {
        r = unsafe {
            syscall6(SYS_WAIT4, pid as u64, core::ptr::addr_of_mut!(WAIT_STATUS) as u64, 0, 0, 0, 0)
        };
        if r >= 0 || r != -EINTR { break }
    }
    if r < 0 {
        err(b"wait", path, r);
        return 1;
    }
    let st = unsafe { *core::ptr::addr_of!(WAIT_STATUS) };
    if st & 0x7f == 0 { (st >> 8) & 0xff } else { 128 + (st & 0x7f) }
}

fn put_mode(mode: u32) {
    let mut m = [b'-'; 10];
    m[0] = match mode & 0o170000 {
        0o040000 => b'd',
        0o120000 => b'l',
        0o020000 => b'c',
        0o060000 => b'b',
        0o010000 => b'p',
        0o140000 => b's',
        _ => b'-',
    };
    let bits = [0o400u32, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001];
    let chars = [b'r', b'w', b'x', b'r', b'w', b'x', b'r', b'w', b'x'];
    let mut i = 0;
    while i < 9 {
        if mode & bits[i] != 0 { m[i + 1] = chars[i] }
        i += 1;
    }
    out(&m);
}

fn type_name(mode: u32) -> &'static [u8] {
    match mode & 0o170000 {
        0o040000 => b"diretorio",
        0o120000 => b"link simbolico",
        0o020000 => b"dispositivo de caractere",
        0o060000 => b"dispositivo de bloco",
        0o010000 => b"pipe",
        0o140000 => b"socket",
        _ => b"arquivo regular",
    }
}

// ---------------------------------------------------------------------------
// Time formatting (UTC, no libc)
// ---------------------------------------------------------------------------
const MONTHS: [&[u8]; 12] = [
    b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun",
    b"Jul", b"Aug", b"Sep", b"Oct", b"Nov", b"Dec",
];
const WDAYS: [&[u8]; 7] = [b"Sun", b"Mon", b"Tue", b"Wed", b"Thu", b"Fri", b"Sat"];

fn div_floor(a: i64, b: i64) -> i64 {
    if a >= 0 { a / b } else { (a - b + 1) / b }
}

/// Howard Hinnant's civil_from_days: days since 1970-01-01 -> (y, m, d).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m as u32, d as u32)
}

fn print_datetime(secs: i64) {
    let days = div_floor(secs, 86400);
    let sod = secs - days * 86400;
    let (y, mo, d) = civil_from_days(days);
    let wd = (((days % 7) + 7 + 4) % 7) as usize;
    out(WDAYS[wd]);
    out(b" ");
    out(MONTHS[(mo - 1) as usize]);
    out(b" ");
    out_02(d as u64);
    out(b" ");
    out_02((sod / 3600) as u64);
    out(b":");
    out_02(((sod / 60) % 60) as u64);
    out(b":");
    out_02((sod % 60) as u64);
    out(b" UTC ");
    out_u64(y as u64);
}

fn print_stamp(secs: i64) {
    let days = div_floor(secs, 86400);
    let sod = secs - days * 86400;
    let (y, mo, d) = civil_from_days(days);
    let mut b = [b'0'; 19];
    let mut year = y as u64;
    let mut k = 4;
    while k > 0 {
        k -= 1;
        b[k] = b'0' + (year % 10) as u8;
        year /= 10;
    }
    b[4] = b'-';
    b[5] = b'0' + (mo / 10) as u8;
    b[6] = b'0' + (mo % 10) as u8;
    b[7] = b'-';
    b[8] = b'0' + (d / 10) as u8;
    b[9] = b'0' + (d % 10) as u8;
    b[10] = b' ';
    let h = (sod / 3600) as u64;
    let mi = ((sod / 60) % 60) as u64;
    let s = (sod % 60) as u64;
    b[11] = b'0' + (h / 10) as u8;
    b[12] = b'0' + (h % 10) as u8;
    b[13] = b':';
    b[14] = b'0' + (mi / 10) as u8;
    b[15] = b'0' + (mi % 10) as u8;
    b[16] = b':';
    b[17] = b'0' + (s / 10) as u8;
    b[18] = b'0' + (s % 10) as u8;
    out(&b);
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------
fn cmd_help(_a: &[&[u8]]) -> i32 {
    out(b"comandos do initramfs:\n");
    let mut i = 0;
    while i < CMDS.len() {
        let e = &CMDS[i];
        out(b"  ");
        out(e.name);
        let mut pad = e.name.len();
        while pad < 10 {
            out(b" ");
            pad += 1;
        }
        out(e.help);
        out(b"\n");
        i += 1;
    }
    out(b"  q          sai do shell (tambem: exit)\n");
    0
}

fn cmd_ls(a: &[&[u8]]) -> i32 {
    let mut long = false;
    let mut all = false;
    let mut path: &[u8] = b".";
    let mut i = 1;
    while i < a.len() {
        let s = a[i];
        if s.len() > 1 && s[0] == b'-' {
            let mut k = 1;
            while k < s.len() {
                match s[k] {
                    b'l' => long = true,
                    b'a' => all = true,
                    _ => {
                        out(b"ls: opcao invalida: ");
                        out(s);
                        out(b"\n");
                        return 1;
                    }
                }
                k += 1;
            }
        } else {
            path = s;
        }
        i += 1;
    }
    let fd = open_dir(path);
    if fd == -20 {
        // ls FILE on a plain file: report the file itself.
        if stat_path(path, true) < 0 {
            err(b"ls", path, -20);
            return 1;
        }
        let st = st_read();
        if long {
            put_mode(st.mode);
            out_pad(st.size.max(0) as u64, 9);
            out(b" ");
        }
        out(base_name(path));
        out(b"\n");
        return 0;
    }
    if fd < 0 {
        err(b"ls", path, fd);
        return 1;
    }
    let io = io_buf();
    let mut first = true;
    loop {
        let n = unsafe { syscall3(SYS_GETDENTS64, fd as u64, io.as_mut_ptr() as u64, io.len() as u64) };
        if n < 0 {
            err(b"ls", path, n);
            close_fd(fd);
            return 1;
        }
        if n == 0 { break }
        let n = n as usize;
        let mut off = 0;
        while off + 19 <= n {
            let ring = &io[off..n];
            let reclen = u16::from_ne_bytes([ring[16], ring[17]]) as usize;
            if reclen < 20 || off + reclen > n { break }
            let mut nl = 19;
            while nl < reclen && ring[nl] != 0 { nl += 1 }
            let name = &ring[19..nl];
            if all || (name.len() > 0 && name[0] != b'.') {
                if long {
                    let full = join_path(path, name).unwrap_or(b"?");
                    if stat_path(full, true) == 0 {
                        let st = st_read();
                        put_mode(st.mode);
                        out_pad(st.size.max(0) as u64, 9);
                        out(b" ");
                        out(name);
                        out(b"\n");
                    } else {
                        out(b"?????????? ");
                        out(name);
                        out(b"\n");
                    }
                } else {
                    if !first { out(b" ") }
                    out(name);
                    first = false;
                }
            }
            off += reclen;
        }
    }
    close_fd(fd);
    if !long && !first { out(b"\n") }
    0
}

fn cmd_cd(a: &[&[u8]]) -> i32 {
    let path: &[u8] = if a.len() > 1 { a[1] } else { b"/" };
    let p = match fill(path_a(), path) {
        Some(p) => p,
        None => {
            err(b"cd", path, -36);
            return 1;
        }
    };
    let r = unsafe { syscall3(SYS_CHDIR, p as u64, 0, 0) };
    if r < 0 {
        err(b"cd", path, r);
        return 1;
    }
    0
}

fn cmd_pwd(_a: &[&[u8]]) -> i32 {
    let buf = path_b();
    let r = unsafe { syscall3(SYS_GETCWD, buf.as_mut_ptr() as u64, buf.len() as u64, 0) };
    if r < 0 {
        err(b"pwd", b".", r);
        return 1;
    }
    let mut n = r as usize;
    if n > buf.len() { n = buf.len() }
    while n > 0 && buf[n - 1] == 0 { n -= 1 }
    out(&buf[..n]);
    out(b"\n");
    0
}

fn cmd_cat(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: cat ARQUIVO...\n");
        return 1;
    }
    let mut i = 1;
    while i < a.len() {
        if cat_file(a[i]) != 0 { return 1 }
        i += 1;
    }
    0
}

fn cmd_head(a: &[&[u8]]) -> i32 {
    let mut want = 10u64;
    let mut start = 1;
    if a.len() > 1 && eq(a[1], b"-n") {
        if a.len() < 3 {
            out(b"uso: head [-n N] ARQUIVO...\n");
            return 1;
        }
        want = parse_u64(a[2]);
        start = 3;
    }
    if start >= a.len() {
        out(b"uso: head [-n N] ARQUIVO...\n");
        return 1;
    }
    let mut i = start;
    while i < a.len() {
        let fd = open_read(a[i]);
        if fd < 0 {
            err(b"head", a[i], fd);
            return 1;
        }
        let io = io_buf();
        let mut left = want;
        loop {
            let n = unsafe { syscall3(SYS_READ, fd as u64, io.as_mut_ptr() as u64, io.len() as u64) };
            if n <= 0 { break }
            let n = n as usize;
            let mut cut = 0;
            while cut < n && left > 0 {
                if io[cut] == b'\n' { left -= 1 }
                cut += 1;
            }
            out(&io[..cut]);
            if left == 0 { break }
        }
        close_fd(fd);
        i += 1;
    }
    0
}

fn cmd_hexdump(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: hexdump ARQUIVO...\n");
        return 1;
    }
    let mut i = 1;
    while i < a.len() {
        let fd = open_read(a[i]);
        if fd < 0 {
            err(b"hexdump", a[i], fd);
            return 1;
        }
        let io = io_buf();
        let mut base = 0u64;
        loop {
            let n = unsafe { syscall3(SYS_READ, fd as u64, io.as_mut_ptr() as u64, io.len() as u64) };
            if n < 0 {
                err(b"hexdump", a[i], n);
                break;
            }
            if n == 0 { break }
            let n = n as usize;
            let mut off = 0;
            while off < n {
                let end = if off + 16 < n { off + 16 } else { n };
                out_hex(base + off as u64, 6);
                out(b"  ");
                let mut k = 0;
                while k < 16 {
                    if off + k < end {
                        out_hex8(io[off + k]);
                        out(b" ");
                    } else {
                        out(b"   ");
                    }
                    k += 1;
                }
                out(b" |");
                let mut k = 0;
                while k < 16 && off + k < end {
                    let c = io[off + k];
                    let ch = if c >= 0x20 && c < 0x7f { c } else { b'.' };
                    out(&[ch]);
                    k += 1;
                }
                out(b"|\n");
                off = end;
            }
            base += n as u64;
        }
        close_fd(fd);
        i += 1;
    }
    0
}

fn cmd_echo(a: &[&[u8]]) -> i32 {
    let mut start = 1;
    let mut newline = true;
    if a.len() > 1 && eq(a[1], b"-n") {
        newline = false;
        start = 2;
    }
    let mut i = start;
    while i < a.len() {
        if i > start { out(b" ") }
        out(a[i]);
        i += 1;
    }
    if newline { out(b"\n") }
    0
}

fn cmd_which(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: which COMANDO...\n");
        return 1;
    }
    let mut status = 0;
    let mut i = 1;
    while i < a.len() {
        match resolve(a[i]) {
            Some(p) => {
                out(p);
                out(b"\n");
            }
            None => {
                out(b"which: ");
                out(a[i]);
                out(b": nao encontrado\n");
                status = 1;
            }
        }
        i += 1;
    }
    status
}

fn cmd_export(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"PATH=");
        out(path_string());
        out(b"\n");
        return 0;
    }
    let arg = a[1];
    if arg.len() >= 5 && starts_at(arg, 0, b"PATH=") {
        if !set_path(&arg[5..]) {
            out(b"export: PATH muito longo\n");
            return 1;
        }
        return 0;
    }
    out(b"export: so PATH e suportado (export PATH=DIR:DIR)\n");
    1
}

fn cmd_touch(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: touch ARQUIVO...\n");
        return 1;
    }
    let mut i = 1;
    while i < a.len() {
        let p = match fill(path_a(), a[i]) {
            Some(p) => p,
            None => {
                err(b"touch", a[i], -36);
                return 1;
            }
        };
        let fd = unsafe {
            syscall6(SYS_OPENAT, AT_FDCWD as u64, p as u64, (O_CREAT | O_WRONLY) as u64, 0o644, 0, 0)
        };
        if fd < 0 {
            err(b"touch", a[i], fd);
            return 1;
        }
        close_fd(fd);
        i += 1;
    }
    0
}

fn cmd_mkdir(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: mkdir DIRETORIO...\n");
        return 1;
    }
    let mut i = 1;
    while i < a.len() {
        let p = match fill(path_a(), a[i]) {
            Some(p) => p,
            None => {
                err(b"mkdir", a[i], -36);
                return 1;
            }
        };
        let r = unsafe { syscall6(SYS_MKDIRAT, AT_FDCWD as u64, p as u64, 0o755, 0, 0, 0) };
        if r < 0 {
            err(b"mkdir", a[i], r);
            return 1;
        }
        i += 1;
    }
    0
}

fn cmd_rm(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: rm ARQUIVO...\n");
        return 1;
    }
    let mut i = 1;
    while i < a.len() {
        let p = match fill(path_a(), a[i]) {
            Some(p) => p,
            None => {
                err(b"rm", a[i], -36);
                return 1;
            }
        };
        let r = unsafe { syscall6(SYS_UNLINKAT, AT_FDCWD as u64, p as u64, 0, 0, 0, 0) };
        if r < 0 {
            err(b"rm", a[i], r);
            return 1;
        }
        i += 1;
    }
    0
}

fn cmd_rmdir(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: rmdir DIRETORIO...\n");
        return 1;
    }
    let mut i = 1;
    while i < a.len() {
        let p = match fill(path_a(), a[i]) {
            Some(p) => p,
            None => {
                err(b"rmdir", a[i], -36);
                return 1;
            }
        };
        let r = unsafe { syscall6(SYS_UNLINKAT, AT_FDCWD as u64, p as u64, AT_REMOVEDIR as u64, 0, 0, 0) };
        if r < 0 {
            err(b"rmdir", a[i], r);
            return 1;
        }
        i += 1;
    }
    0
}

fn cmd_stat(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: stat ARQUIVO...\n");
        return 1;
    }
    let mut i = 1;
    while i < a.len() {
        let r = stat_path(a[i], true);
        if r < 0 {
            err(b"stat", a[i], r);
            return 1;
        }
        let s = st_read();
        out(b"  Arquivo: ");
        out(a[i]);
        out(b"\n  Tipo: ");
        out(type_name(s.mode));
        out(b"\n  Tamanho: ");
        out_i64(s.size);
        out(b" bytes, ");
        out_i64(s.blocks);
        out(b" blocos, inodo ");
        out_u64(s.ino);
        out(b"\n  Modo: ");
        put_mode(s.mode);
        out(b"  (0");
        out_oct(s.mode & 0o7777);
        out(b")  Links: ");
        out_u64(s.nlink);
        out(b"\n  Modificado: ");
        print_stamp(s.mtime);
        out(b" UTC\n");
        i += 1;
    }
    0
}

fn cmd_df(_a: &[&[u8]]) -> i32 {
    let p = match fill(path_a(), b"/") {
        Some(p) => p,
        None => return 1,
    };
    let mut v = [0u64; 15];
    let r = unsafe { syscall3(SYS_STATFS, p as u64, v.as_mut_ptr() as u64, 0) };
    if r < 0 {
        err(b"df", b"/", r);
        return 1;
    }
    let bsize = if v[1] == 0 { 1 } else { v[1] };
    let total_k = v[2].saturating_mul(bsize) / 1024;
    let free_k = v[3].saturating_mul(bsize) / 1024;
    let used_k = total_k.saturating_sub(free_k);
    let pct = if total_k == 0 { 0 } else { used_k.saturating_mul(100) / total_k };
    out(b"Filesystem     1K-blocos     Usado  Disponivel  Uso%  Montado em\n");
    out(b"rootfs        ");
    out_pad(total_k, 10);
    out_pad(used_k, 10);
    out_pad(free_k, 12);
    out_pad(pct, 6);
    out(b"%  /\n");
    0
}

fn mem_kb(buf: &[u8], key: &[u8]) -> u64 {
    let mut i = 0;
    while i < buf.len() {
        if starts_at(buf, i, key) {
            let mut j = i + key.len();
            while j < buf.len() && (buf[j] == b' ' || buf[j] == b'\t') { j += 1 }
            let mut v = 0u64;
            while j < buf.len() && buf[j] >= b'0' && buf[j] <= b'9' {
                v = v * 10 + (buf[j] - b'0') as u64;
                j += 1;
            }
            return v;
        }
        while i < buf.len() && buf[i] != b'\n' { i += 1 }
        i += 1;
    }
    0
}

fn cmd_free(_a: &[&[u8]]) -> i32 {
    let n = match slurp(b"/proc/meminfo") {
        Ok(n) => n,
        Err(e) => {
            err(b"free", b"/proc/meminfo", e);
            return 1;
        }
    };
    let io = io_buf();
    let b: &[u8] = &io[..n];
    let total = mem_kb(b, b"MemTotal:");
    let free_kb = mem_kb(b, b"MemFree:");
    let avail = mem_kb(b, b"MemAvailable:");
    let used = total.saturating_sub(avail);
    out(b"              total        used        free   available\n");
    out(b"Mem:  ");
    out_pad(total, 12);
    out_pad(used, 12);
    out_pad(free_kb, 12);
    out_pad(avail, 12);
    out(b" kB\n");
    0
}

fn cmd_uptime(_a: &[&[u8]]) -> i32 {
    let n = match slurp(b"/proc/uptime") {
        Ok(n) => n,
        Err(e) => {
            err(b"uptime", b"/proc/uptime", e);
            return 1;
        }
    };
    let secs = {
        let io = io_buf();
        parse_u64(&io[..n])
    };
    out(b"up ");
    let days = secs / 86400;
    if days > 0 {
        out_u64(days);
        out(if days == 1 { b" dia, " } else { b" dias, " });
    }
    out_02((secs / 3600) % 24);
    out(b":");
    out_02((secs / 60) % 60);
    out(b":");
    out_02(secs % 60);
    if let Ok(m) = slurp(b"/proc/loadavg") {
        let io = io_buf();
        out(b"  load average: ");
        let mut i = 0;
        let mut t = 0;
        while i < m && t < 3 {
            while i < m && io[i] == b' ' { i += 1 }
            let start = i;
            while i < m && io[i] != b' ' && io[i] != b'\n' { i += 1 }
            if start == i { break }
            if t > 0 { out(b", ") }
            out(&io[start..i]);
            t += 1;
        }
    }
    out(b"\n");
    0
}

fn pid_comm_path(name: &[u8]) -> Option<&'static [u8]> {
    let b = path_b();
    let mut pos = 0;
    if !push_bytes(b, &mut pos, b"/proc/") || !push_bytes(b, &mut pos, name) {
        return None;
    }
    if !push_bytes(b, &mut pos, b"/comm") { return None }
    Some(&b[..pos])
}

fn cmd_ps(_a: &[&[u8]]) -> i32 {
    let fd = open_dir(b"/proc");
    if fd < 0 {
        err(b"ps", b"/proc", fd);
        return 1;
    }
    out(b"  PID  CMD\n");
    let io = io_buf();
    loop {
        let n = unsafe { syscall3(SYS_GETDENTS64, fd as u64, io.as_mut_ptr() as u64, io.len() as u64) };
        if n < 0 {
            err(b"ps", b"/proc", n);
            break;
        }
        if n == 0 { break }
        let n = n as usize;
        let mut off = 0;
        while off + 19 <= n {
            let ring = &io[off..n];
            let reclen = u16::from_ne_bytes([ring[16], ring[17]]) as usize;
            if reclen < 20 || off + reclen > n { break }
            let mut nl = 19;
            while nl < reclen && ring[nl] != 0 { nl += 1 }
            let name = &ring[19..nl];
            if let Some(pid) = digits_value(name) {
                out_pad(pid, 5);
                out(b"  ");
                let mut shown = 0;
                if let Some(full) = pid_comm_path(name) {
                    let cfd = open_read(full);
                    if cfd >= 0 {
                        let comm = comm_buf();
                        let k = unsafe {
                            syscall3(SYS_READ, cfd as u64, comm.as_mut_ptr() as u64, comm.len() as u64)
                        };
                        close_fd(cfd);
                        let mut e = if k > 0 { k as usize } else { 0 };
                        while e > 0 && (comm[e - 1] == b'\n' || comm[e - 1] == b'\r') { e -= 1 }
                        out(&comm[..e]);
                        shown = e;
                    }
                }
                // Kernel threads have no comm; show the pid the way ps does.
                if shown == 0 {
                    out(b"[");
                    out(name);
                    out(b"]");
                }
                out(b"\n");
            }
            off += reclen;
        }
    }
    close_fd(fd);
    0
}

fn cmd_kmsg(_a: &[&[u8]]) -> i32 {
    cat_file(b"/proc/kmsg")
}

fn ufield<'a>(u: &'a [u8; 390], i: usize) -> &'a [u8] {
    let base = i * 65;
    let mut n = 0;
    while n < 65 && u[base + n] != 0 { n += 1 }
    &u[base..base + n]
}

fn cmd_uname(a: &[&[u8]]) -> i32 {
    let mut u = [0u8; 390];
    let r = unsafe { syscall3(SYS_UNAME, u.as_mut_ptr() as u64, 0, 0) };
    if r < 0 {
        err(b"uname", b"kernel", r);
        return 1;
    }
    let mut want = [false; 6];
    let mut any = false;
    let mut i = 1;
    while i < a.len() {
        let s = a[i];
        let mut k = 0;
        while k < s.len() {
            match s[k] {
                b'a' => {
                    want = [true; 6];
                    any = true;
                }
                b's' => { want[0] = true; any = true }
                b'n' => { want[1] = true; any = true }
                b'r' => { want[2] = true; any = true }
                b'v' => { want[3] = true; any = true }
                b'm' => { want[4] = true; any = true }
                b'o' => { want[5] = true; any = true }
                _ => {}
            }
            k += 1;
        }
        i += 1;
    }
    if !any { want[0] = true }
    let mut printed = false;
    let mut f = 0;
    while f < 6 {
        if want[f] {
            if printed { out(b" ") }
            out(ufield(&u, f));
            printed = true;
        }
        f += 1;
    }
    out(b"\n");
    0
}

fn cmd_date(_a: &[&[u8]]) -> i32 {
    let mut ts = Timespec { sec: 0, nsec: 0 };
    let r = unsafe { syscall3(SYS_CLOCK_GETTIME, 0, &mut ts as *mut Timespec as u64, 0) };
    if r < 0 {
        err(b"date", b"clock", r);
        return 1;
    }
    print_datetime(ts.sec);
    out(b"\n");
    0
}

fn mount_fs(src: &[u8], target: &[u8], fstype: &[u8]) -> i64 {
    let sp = match fill(path_a(), src) {
        Some(p) => p,
        None => return -36,
    };
    let tp = match fill(path_b(), target) {
        Some(p) => p,
        None => return -36,
    };
    let fp = match fill(path_c(), fstype) {
        Some(p) => p,
        None => return -22,
    };
    unsafe { syscall6(SYS_MOUNT, sp as u64, tp as u64, fp as u64, 0, 0, 0) }
}

fn cmd_mount(a: &[&[u8]]) -> i32 {
    if a.len() == 1 { return cat_file(b"/proc/mounts") }
    if a.len() == 5 && eq(a[1], b"-t") {
        let r = mount_fs(a[3], a[4], a[2]);
        if r < 0 {
            err(b"mount", a[4], r);
            return 1;
        }
        return 0;
    }
    out(b"uso: mount | mount -t TIPO ORIGEM DESTINO\n");
    1
}

fn cmd_umount(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: umount PONTO\n");
        return 1;
    }
    let p = match fill(path_a(), a[1]) {
        Some(p) => p,
        None => {
            err(b"umount", a[1], -36);
            return 1;
        }
    };
    let r = unsafe { syscall3(SYS_UMOUNT2, p as u64, 0, 0) };
    if r < 0 {
        err(b"umount", a[1], r);
        return 1;
    }
    0
}

fn cmd_sleep(a: &[&[u8]]) -> i32 {
    if a.len() < 2 {
        out(b"uso: sleep SEGUNDOS\n");
        return 1;
    }
    let ts = Timespec { sec: parse_u64(a[1]) as i64, nsec: 0 };
    unsafe {
        syscall3(SYS_NANOSLEEP, &ts as *const Timespec as u64, 0, 0);
    }
    0
}

fn cmd_whoami(_a: &[&[u8]]) -> i32 {
    let uid = unsafe { syscall3(SYS_GETUID, 0, 0, 0) };
    if uid == 0 {
        out(b"root\n");
    } else {
        out(b"uid=");
        out_i64(uid);
        out(b"\n");
    }
    0
}

fn cmd_poweroff(_a: &[&[u8]]) -> i32 {
    out(b"desligando...\n");
    unsafe {
        syscall3(SYS_REBOOT, 0xfee1dead, 672274793, 0x4321fedc);
    }
    out(b"poweroff: falhou\n");
    1
}

fn cmd_reboot(_a: &[&[u8]]) -> i32 {
    out(b"reiniciando...\n");
    unsafe {
        syscall3(SYS_REBOOT, 0xfee1dead, 672274793, 0x01234567);
    }
    out(b"reboot: falhou\n");
    1
}

// ---------------------------------------------------------------------------
// Dispatch table
// ---------------------------------------------------------------------------
type CmdFn = fn(&[&[u8]]) -> i32;

struct Entry {
    name: &'static [u8],
    run: CmdFn,
    help: &'static [u8],
}

const CMDS: &[Entry] = &[
    Entry { name: b"help", run: cmd_help, help: b"lista os comandos" },
    Entry { name: b"ls", run: cmd_ls, help: b"lista diretorio (-l, -a)" },
    Entry { name: b"cd", run: cmd_cd, help: b"muda o diretorio atual" },
    Entry { name: b"pwd", run: cmd_pwd, help: b"diretorio atual" },
    Entry { name: b"cat", run: cmd_cat, help: b"escreve arquivos na saida" },
    Entry { name: b"head", run: cmd_head, help: b"primeiras linhas (-n N)" },
    Entry { name: b"hexdump", run: cmd_hexdump, help: b"bytes em hexadecimal" },
    Entry { name: b"echo", run: cmd_echo, help: b"escreve argumentos (-n)" },
    Entry { name: b"touch", run: cmd_touch, help: b"cria arquivo vazio" },
    Entry { name: b"which", run: cmd_which, help: b"procura comando no PATH" },
    Entry { name: b"export", run: cmd_export, help: b"define PATH (export PATH=DIR:DIR)" },
    Entry { name: b"mkdir", run: cmd_mkdir, help: b"cria diretorios" },
    Entry { name: b"rm", run: cmd_rm, help: b"remove arquivos" },
    Entry { name: b"rmdir", run: cmd_rmdir, help: b"remove diretorio vazio" },
    Entry { name: b"stat", run: cmd_stat, help: b"metadados do arquivo" },
    Entry { name: b"df", run: cmd_df, help: b"espaco do sistema de arquivos" },
    Entry { name: b"free", run: cmd_free, help: b"memoria (/proc/meminfo)" },
    Entry { name: b"uptime", run: cmd_uptime, help: b"tempo ligado (/proc/uptime)" },
    Entry { name: b"ps", run: cmd_ps, help: b"processos (/proc)" },
    Entry { name: b"kmsg", run: cmd_kmsg, help: b"log do kernel (/proc/kmsg)" },
    Entry { name: b"uname", run: cmd_uname, help: b"dados do kernel (-a, -r)" },
    Entry { name: b"date", run: cmd_date, help: b"data e hora UTC" },
    Entry { name: b"mount", run: cmd_mount, help: b"lista/monta (-t TIPO ORIGEM DESTINO)" },
    Entry { name: b"umount", run: cmd_umount, help: b"desmonta um ponto" },
    Entry { name: b"sleep", run: cmd_sleep, help: b"espera N segundos" },
    Entry { name: b"whoami", run: cmd_whoami, help: b"usuario atual" },
    Entry { name: b"poweroff", run: cmd_poweroff, help: b"desliga a maquina" },
    Entry { name: b"reboot", run: cmd_reboot, help: b"reinicia a maquina" },
];

fn split<'a>(line: &'a [u8], argv: &mut [&'a [u8]; MAX_ARGS]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < line.len() {
        while i < line.len() && (line[i] == b' ' || line[i] == b'\t') { i += 1 }
        let start = i;
        while i < line.len() && line[i] != b' ' && line[i] != b'\t' { i += 1 }
        if start < i && n < MAX_ARGS {
            argv[n] = &line[start..i];
            n += 1;
        }
    }
    n
}

unsafe fn exit(code: i32) -> ! {
    loop {
        unsafe {
            syscall3(SYS_EXIT_GROUP, code as u64, 0, 0);
        }
    }
}

unsafe fn idle_exit() -> ! {
    unsafe {
        write_all(1, b"\nferrite-init: sem entrada; saindo\n");
        exit(0)
    }
}

// The kernel's exec path does not guarantee a 16-byte aligned RSP, which Rust
// prologues assume (SSE spills); align it before any Rust frame is built.
core::arch::global_asm!(r#"
.text
.globl _start
_start:
    and $-16, %rsp
    call init_main
1:  jmp 1b
.section .note.GNU-stack,"",@progbits
"#, options(att_syntax));

#[unsafe(no_mangle)]
pub extern "C" fn init_main() -> ! {
    unsafe {
        // MAP_PRIVATE | MAP_ANONYMOUS, PROT_READ | PROT_WRITE.
        let p = syscall6(SYS_MMAP, 0, 0x40_0000, 3, 0x22, u64::MAX, 0);
        if p > 0 {
            let q = ((p as usize + 0x1F_FFFF) & !0x1F_FFFF) as *mut u8;
            core::ptr::write_volatile(q, 1);
        }

        // procfs is not mounted by the kernel for init; commands such as free,
        // ps and kmsg need it. Best effort: the shell still works without it.
        let _ = mount_fs(b"proc", b"/proc", b"proc");
        let _ = set_path(DEFAULT_PATH);

        write_all(1, b"ferrite-init: hello from Linux ABI\n");
        write_all(1, b"ferrite-init: digite 'help' para os comandos\n");

        let line = line_buf();
        loop {
            write_all(1, b"ferrite-init> ");
            let mut fds = [PollFd { fd: 0, events: POLLIN, revents: 0 }];
            if syscall3(SYS_POLL, fds.as_mut_ptr() as u64, 1, IDLE_MS as u64) <= 0 {
                idle_exit();
            }
            if (*fds.as_ptr()).revents & POLLIN == 0 { continue }
            let n = syscall3(SYS_READ, 0, line.as_mut_ptr() as u64, LINE_MAX as u64);
            if n <= 0 { exit(0) }
            let mut len = n as usize;
            while len > 0 && (line[len - 1] == b'\n' || line[len - 1] == b'\r') { len -= 1 }
            let mut argv: [&[u8]; MAX_ARGS] = [EMPTY; MAX_ARGS];
            let argc = split(&line[..len], &mut argv);
            if argc == 0 { continue }
            if eq(argv[0], b"q") || eq(argv[0], b"exit") { exit(0) }
            let mut known = false;
            let mut i = 0;
            while i < CMDS.len() {
                if eq(argv[0], CMDS[i].name) {
                    (CMDS[i].run)(&argv[..argc]);
                    known = true;
                    break;
                }
                i += 1;
            }
            if !known {
                // Not a built-in: look it up along PATH and run it as a child.
                if let Some(prog) = resolve(argv[0]) {
                    run_program(prog, &argv[..argc]);
                } else {
                    out(argv[0]);
                    out(b": comando nao encontrado (digite 'help')\n");
                }
            }
        }
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    unsafe { exit(1) }
}

// libcore is linked with --gc-sections for the panic entries the compiler
// still emits (bounds/slice checks); its objects reference an unwinder that
// never runs because the crate is built with panic=abort.
#[unsafe(no_mangle)]
pub extern "C" fn rust_eh_personality() -> i32 {
    0
}

// The static link has no libc; rustc may still emit calls to these.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(d: *mut core::ffi::c_void, s: *const core::ffi::c_void, n: usize) -> *mut core::ffi::c_void {
    let d = d as *mut u8;
    let s = s as *const u8;
    let mut i = 0;
    while i < n { unsafe { *d.add(i) = *s.add(i) }; i += 1; }
    d as *mut core::ffi::c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(d: *mut core::ffi::c_void, s: *const core::ffi::c_void, n: usize) -> *mut core::ffi::c_void {
    let d = d as *mut u8;
    let s = s as *const u8;
    // Overlapping copies must run away from the overlap: backwards when the
    // destination is below the source, forwards otherwise.
    if (d as usize) < (s as usize) {
        let mut i = n;
        while i > 0 { i -= 1; unsafe { *d.add(i) = *s.add(i) }; }
    } else {
        let mut i = 0;
        while i < n { unsafe { *d.add(i) = *s.add(i) }; i += 1; }
    }
    d as *mut core::ffi::c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(d: *mut core::ffi::c_void, v: i32, n: usize) -> *mut core::ffi::c_void {
    let d = d as *mut u8;
    let mut i = 0;
    while i < n { unsafe { *d.add(i) = v as u8 }; i += 1; }
    d as *mut core::ffi::c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(a: *const core::ffi::c_void, b: *const core::ffi::c_void, n: usize) -> i32 {
    let a = a as *const u8;
    let b = b as *const u8;
    let mut i = 0;
    while i < n {
        let (x, y) = unsafe { (*a.add(i), *b.add(i)) };
        if x != y { return x as i32 - y as i32 }
        i += 1;
    }
    0
}