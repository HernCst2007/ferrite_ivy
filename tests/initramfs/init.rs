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
const SYS_DUP3: u64 = 292;
const SYS_PIPE2: u64 = 293;
const SYS_IOCTL: u64 = 16;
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
const SYS_FCHMODAT: u64 = 268;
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
const O_TRUNC: u32 = 0o1000;
const O_APPEND: u32 = 0o2000;
const O_MODE: u32 = 0o644;
const MAX_STAGES: usize = 4;

const POLLIN: i16 = 1;
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TIOCGWINSZ: u64 = 0x5413;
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

// Home of the interactive user: created at boot with the usual subdirectories.
const HOME_DIR: &[u8] = b"/home/user";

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

static mut OUT_FD: i64 = 1;

fn set_out_fd(fd: i64) {
    unsafe { *core::ptr::addr_of_mut!(OUT_FD) = fd }
}

fn out(bytes: &[u8]) {
    let fd = unsafe { *core::ptr::addr_of!(OUT_FD) };
    unsafe { write_all(fd as i32, bytes) }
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

/// Octal mode (chmod 755) only when every byte is 0..7.
fn parse_octal(s: &[u8]) -> Option<u32> {
    if s.is_empty() { return None }
    let mut v = 0u32;
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c < b'0' || c > b'7' { return None }
        v = v * 8 + (c - b'0') as u32;
        i += 1;
    }
    Some(v)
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
/// A leading `~` expands to HOME_DIR, so `cat ~/Downloads/x` works.
fn fill<'a>(dst: &'a mut [u8], s: &[u8]) -> Option<*const u8> {
    let mut base = 0usize;
    if !s.is_empty() && s[0] == b'~' {
        if HOME_DIR.len() >= dst.len() { return None }
        let mut i = 0;
        while i < HOME_DIR.len() {
            dst[i] = HOME_DIR[i];
            i += 1;
        }
        base = HOME_DIR.len();
    }
    let rest = &s[base..];
    if base + rest.len() >= dst.len() { return None }
    let mut i = 0;
    while i < rest.len() {
        dst[base + i] = rest[i];
        i += 1;
    }
    dst[base + rest.len()] = 0;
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

// ---------------------------------------------------------------------------
// Line parsing, redirection and pipelines
// ---------------------------------------------------------------------------
#[derive(Clone, Copy)]
struct Stage<'a> {
    words: [&'a [u8]; MAX_ARGS],
    n: usize,
    infile: Option<&'a [u8]>,
    outfile: Option<&'a [u8]>,
    append: bool,
}

fn new_stage<'a>() -> Stage<'a> {
    Stage { words: [EMPTY; MAX_ARGS], n: 0, infile: None, outfile: None, append: false }
}

/// Splits a line into pipeline stages. Recognises |, >, >> and < both as
/// separate words and attached to the file name (>out). No quoting yet.
fn parse_line<'a>(line: &'a [u8], stages: &mut [Stage<'a>; MAX_STAGES]) -> usize {
    let mut ns = 1usize;
    let mut i = 0usize;
    let mut pending = 0u8; // 1 = truncate, 2 = append, 3 = stdin
    while i < line.len() {
        while i < line.len() && (line[i] == b' ' || line[i] == b'\t') { i += 1 }
        if i >= line.len() { break }
        let start = i;
        while i < line.len() && line[i] != b' ' && line[i] != b'\t' { i += 1 }
        let w = &line[start..i];
        if pending != 0 {
            set_redir(&mut stages[ns - 1], pending, w);
            pending = 0;
            continue;
        }
        if eq(w, b"|") {
            if ns < MAX_STAGES {
                stages[ns] = new_stage();
                ns += 1;
            }
        } else if eq(w, b">") {
            pending = 1;
        } else if eq(w, b">>") {
            pending = 2;
        } else if eq(w, b"<") {
            pending = 3;
        } else if w[0] == b'>' {
            if w.len() > 1 && w[1] == b'>' {
                set_redir(&mut stages[ns - 1], 2, &w[2..]);
            } else {
                set_redir(&mut stages[ns - 1], 1, &w[1..]);
            }
        } else if w[0] == b'<' {
            set_redir(&mut stages[ns - 1], 3, &w[1..]);
        } else {
            let s = &mut stages[ns - 1];
            if s.n < MAX_ARGS {
                s.words[s.n] = w;
                s.n += 1;
            }
        }
    }
    ns
}

fn set_redir<'a>(s: &mut Stage<'a>, kind: u8, f: &'a [u8]) {
    if f.is_empty() { return }
    if kind == 3 {
        s.infile = Some(f);
    } else {
        s.outfile = Some(f);
        s.append = kind == 2;
    }
}

fn open_fd(path: &[u8], flags: u32) -> i64 {
    let p = match fill(path_a(), path) {
        Some(p) => p,
        None => return -36,
    };
    unsafe {
        syscall6(SYS_OPENAT, AT_FDCWD as u64, p as u64, flags as u64, O_MODE as u64, 0, 0)
    }
}

/// Creates a directory and every missing parent (mkdir -p). Returns the
/// last errno, 0 when the tree exists.
fn mkdir_p(path: &[u8]) -> i64 {
    let b = path_a();
    let mut i = 0usize;
    let mut last = 0i64;
    while i < path.len() {
        while i < path.len() && path[i] == b'/' { i += 1 }
        let start = i;
        while i < path.len() && path[i] != b'/' { i += 1 }
        if i == start { break }
        if i >= b.len() { return -36 }
        let mut k = 0;
        while k < i {
            b[k] = path[k];
            k += 1;
        }
        b[k] = 0;
        last = unsafe { syscall3(SYS_MKDIRAT, AT_FDCWD as u64, b.as_ptr() as u64, 0o755) };
        if last < 0 && last != -17 { return last }
    }
    0
}

/// The user filesystem: home with the usual folders plus the system dirs the
/// shell and the kernel expect (/etc for resolv.conf, /tmp, /var, ...).
fn setup_user_fs() {
    let dirs: [&[u8]; 20] = [
        b"/home",
        b"/home/user",
        b"/home/user/Downloads",
        b"/home/user/Documents",
        b"/home/user/Desktop",
        b"/home/user/Pictures",
        b"/home/user/Music",
        b"/home/user/Videos",
        b"/home/user/Templates",
        b"/home/user/Public",
        b"/home/user/.config",
        b"/etc",
        b"/var",
        b"/var/tmp",
        b"/var/log",
        b"/tmp",
        b"/run",
        b"/opt",
        b"/mnt",
        b"/srv",
    ];
    let mut i = 0;
    while i < dirs.len() {
        mkdir_p(dirs[i]);
        i += 1;
    }
}

fn builtin_index(name: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < CMDS.len() {
        if eq(name, CMDS[i].name) { return Some(i) }
        i += 1;
    }
    None
}

// Pipe ends created for the pipeline being spawned; every child closes them
// after dup3 so that no stage keeps another stage's end alive.
static mut PIPE_FDS: [i64; MAX_STAGES * 2] = [-1; MAX_STAGES * 2];
static mut PIPE_N: usize = 0;

fn record_pipe(fd: i64) {
    unsafe {
        let n = *core::ptr::addr_of!(PIPE_N);
        if n < MAX_STAGES * 2 {
            *core::ptr::addr_of_mut!(PIPE_N) = n + 1;
            let p = core::ptr::addr_of_mut!(PIPE_FDS) as *mut i64;
            *p.add(n) = fd;
        }
    }
}

fn close_pipes() {
    unsafe {
        let n = *core::ptr::addr_of!(PIPE_N);
        let p = core::ptr::addr_of!(PIPE_FDS) as *const i64;
        let mut i = 0;
        while i < n {
            let fd = *p.add(i);
            if fd >= 0 { close_fd(fd) }
            i += 1;
        }
    }
}

fn dup_onto(fd: i64, to: i64) {
    if fd < 0 || fd == to { return }
    unsafe { syscall3(SYS_DUP3, fd as u64, to as u64, 0) };
    if fd >= 2 { close_fd(fd) }
}

/// Builds argv/envp and execve's in this process; never returns.
fn exec_now(path: &[u8], args: &[&[u8]]) -> ! {
    let pathp = match fill(path_a(), path) {
        Some(p) => p,
        None => {
            err(b"exec", path, -36);
            unsafe { exit(126) }
        }
    };
    let ab = arg_buf();
    let argv = argv_ptrs();
    let mut pos = 0;
    let mut i = 0;
    while i < args.len() && i < MAX_ARGS {
        argv[i] = unsafe { ab.as_mut_ptr().add(pos) } as u64;
        if !push_bytes(ab, &mut pos, args[i]) { unsafe { exit(126) } }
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
                    unsafe { exit(126) }
                }
            }
            1 => {
                if !push_bytes(eb, &mut epos, b"HOME=") || !push_bytes(eb, &mut epos, HOME_DIR) {
                    unsafe { exit(126) }
                }
            }
            _ => {
                if !push_bytes(eb, &mut epos, b"TERM=linux") { unsafe { exit(126) } }
            }
        }
        eb[epos] = 0;
        epos += 1;
        e += 1;
    }
    envp[3] = 0;

    unsafe {
        syscall3(SYS_EXECVE, pathp as u64, argv.as_ptr() as u64, envp.as_ptr() as u64);
    }
    out(b"exec: falhou: ");
    out(path);
    out(b"\n");
    unsafe { exit(127) }
}

fn wait_pid(pid: i64, name: &[u8]) -> i32 {
    let mut r;
    loop {
        r = unsafe {
            syscall6(SYS_WAIT4, pid as u64, core::ptr::addr_of_mut!(WAIT_STATUS) as u64, 0, 0, 0, 0)
        };
        if r >= 0 || r != -EINTR { break }
    }
    if r < 0 {
        err(b"wait", name, r);
        return 1;
    }
    let st = unsafe { *core::ptr::addr_of!(WAIT_STATUS) };
    if st & 0x7f == 0 { (st >> 8) & 0xff } else { 128 + (st & 0x7f) }
}

/// Forks one pipeline stage: the child applies its fds, then either runs the
/// built-in in-process or execve's the program found on PATH.
fn spawn_stage(st: &Stage, in_fd: i64, out_fd: i64) -> i64 {
    let pid = unsafe { syscall6(SYS_CLONE, SIGCHLD, 0, 0, 0, 0, 0) };
    if pid != 0 { return pid }
    dup_onto(in_fd, 0);
    dup_onto(out_fd, 1);
    close_pipes();
    let w0 = st.words[0];
    let args = &st.words[..st.n];
    if let Some(i) = builtin_index(w0) {
        let r = (CMDS[i].run)(args);
        unsafe { exit(r) }
    }
    if let Some(prog) = resolve(w0) {
        exec_now(prog, args);
    }
    out(w0);
    out(b": comando nao encontrado (digite 'help')\n");
    unsafe { exit(127) }
}

/// fork + execve + wait4. Returns the child's exit status (or 1 on failure).
fn run_program(path: &[u8], args: &[&[u8]]) -> i32 {
    let pid = unsafe { syscall6(SYS_CLONE, SIGCHLD, 0, 0, 0, 0, 0) };
    if pid < 0 {
        err(b"exec", path, pid);
        return 1;
    }
    if pid == 0 { exec_now(path, args) }
    wait_pid(pid, path)
}

/// Runs a line: cd/export stay in this process so they change shell state;
/// everything else runs as a child so redirections and forks are uniform.
fn run_line(line: &[u8]) -> i32 {
    let mut st: [Stage; MAX_STAGES] = [new_stage(); MAX_STAGES];
    let ns = parse_line(line, &mut st);
    if ns == 0 || st[0].n == 0 { return 0 }
    let w0 = st[0].words[0];
    if ns == 1 && (eq(w0, b"cd") || eq(w0, b"export")) {
        if let Some(i) = builtin_index(w0) {
            return (CMDS[i].run)(&st[0].words[..st[0].n]);
        }
    }
    unsafe {
        *core::ptr::addr_of_mut!(PIPE_N) = 0;
    }
    let mut pids = [-1i64; MAX_STAGES];
    let mut np = 0usize;
    let mut prev_read = -1i64;
    let mut status = 0i32;
    let mut k = 0usize;
    let mut failed = false;
    while k < ns {
        if st[k].n == 0 { break }
        let last = k + 1 == ns || st[k + 1].n == 0;
        let mut in_fd = -1i64;
        if prev_read >= 0 {
            in_fd = prev_read;
        } else if let Some(f) = st[k].infile {
            in_fd = open_fd(f, O_RDONLY);
            if in_fd < 0 {
                err(b"sh", f, in_fd);
                status = 1;
                failed = true;
                break;
            }
        }
        let mut out_fd = -1i64;
        let mut next_read = -1i64;
        if !last {
            // pipe2 writes two i32 fds, not two i64.
            let mut fds = [0i32; 2];
            if unsafe { syscall3(SYS_PIPE2, fds.as_mut_ptr() as u64, 0, 0) } < 0 {
                out(b"sh: pipe falhou\n");
                status = 1;
                failed = true;
                break;
            }
            record_pipe(fds[0] as i64);
            record_pipe(fds[1] as i64);
            out_fd = fds[1] as i64;
            next_read = fds[0] as i64;
        } else if let Some(f) = st[k].outfile {
            let flags = if st[k].append { O_WRONLY | O_CREAT | O_APPEND } else { O_WRONLY | O_CREAT | O_TRUNC };
            out_fd = open_fd(f, flags);
            if out_fd < 0 {
                err(b"sh", f, out_fd);
                status = 1;
                failed = true;
                break;
            }
        }
        let pid = spawn_stage(&st[k], in_fd, out_fd);
        if pid < 0 {
            out(b"sh: fork falhou\n");
            status = 1;
            failed = true;
            close_pipes();
            if out_fd >= 0 { close_fd(out_fd) }
            if in_fd >= 0 { close_fd(in_fd) }
            break;
        }
        pids[np] = pid;
        np += 1;
        if out_fd >= 0 { close_fd(out_fd) }
        if in_fd >= 0 { close_fd(in_fd) }
        prev_read = next_read;
        k += 1;
    }
    close_pipes();
    unsafe {
        *core::ptr::addr_of_mut!(PIPE_N) = 0;
    }
    let _ = failed;
    let mut i = 0;
    while i < np {
        let s = wait_pid(pids[i], b"");
        if i + 1 == np { status = s }
        i += 1;
    }
    status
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
// Line editor: raw console, cursor at the end of the line, history recall
// ---------------------------------------------------------------------------
fn write_prompt() {
    out(b"ferrite-init ");
    let buf = path_b();
    let r = unsafe { syscall3(SYS_GETCWD, buf.as_mut_ptr() as u64, buf.len() as u64, 0) };
    if r > 0 {
        let mut n = r as usize;
        if n > buf.len() { n = buf.len() }
        while n > 0 && buf[n - 1] == 0 { n -= 1 }
        out(&buf[..n]);
    }
    out(b"> ");
}
const HIST_ENTRIES: usize = 8;
const HIST_BYTES: usize = 128;
const ESC_TIMEOUT_MS: i64 = 50;

#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
}

struct Hist {
    n: usize,
    next: usize,
    lines: [[u8; HIST_BYTES]; HIST_ENTRIES],
    lens: [usize; HIST_ENTRIES],
}

static mut HIST: Hist = Hist {
    n: 0,
    next: 0,
    lines: [[0; HIST_BYTES]; HIST_ENTRIES],
    lens: [0; HIST_ENTRIES],
};

fn hist() -> &'static mut Hist {
    unsafe { &mut *core::ptr::addr_of_mut!(HIST) }
}

fn hist_push(line: &[u8]) {
    if line.is_empty() { return }
    let h = hist();
    let last = (h.next + HIST_ENTRIES - 1) % HIST_ENTRIES;
    if h.n > 0 && h.lens[last] == line.len() && eq(&h.lines[last][..line.len()], line) {
        return;
    }
    let n = line.len().min(HIST_BYTES);
    let slot = h.next;
    let mut i = 0;
    while i < n {
        h.lines[slot][i] = line[i];
        i += 1;
    }
    h.lens[slot] = n;
    h.next = (slot + 1) % HIST_ENTRIES;
    if h.n < HIST_ENTRIES { h.n += 1 }
}

/// Copy the k-th most recent entry (1 = last) into dst; returns its length.
fn hist_load(k: usize, dst: &mut [u8; LINE_MAX]) -> usize {
    let h = hist();
    if k == 0 || k > h.n { return 0 }
    let slot = (h.next + HIST_ENTRIES - k) % HIST_ENTRIES;
    let n = h.lens[slot].min(dst.len() - 1);
    let mut i = 0;
    while i < n {
        dst[i] = h.lines[slot][i];
        i += 1;
    }
    n
}

/// The shell edits and echoes the line itself, so the line discipline must not:
/// no canonical buffering, no echo, no ISIG (Ctrl-C is the editor cancel).
fn set_raw_mode() -> bool {
    let mut t = Termios { iflag: 0, oflag: 0, cflag: 0, lflag: 0, line: 0, cc: [0; 19] };
    if unsafe { syscall3(SYS_IOCTL, 0, TCGETS, &mut t as *mut Termios as u64) } < 0 {
        return false;
    }
    t.lflag = 0;
    unsafe { syscall3(SYS_IOCTL, 0, TCSETS, &t as *const Termios as u64) >= 0 }
}

fn read_byte(timeout_ms: i64) -> i32 {
    let mut fds = [PollFd { fd: 0, events: POLLIN, revents: 0 }];
    if unsafe { syscall3(SYS_POLL, fds.as_mut_ptr() as u64, 1, timeout_ms as u64) } <= 0 {
        return -1;
    }
    if unsafe { (*fds.as_ptr()).revents } & POLLIN == 0 { return -1 }
    let mut b = 0u8;
    if unsafe { syscall3(SYS_READ, 0, &mut b as *mut u8 as u64, 1) } <= 0 { return -1 }
    b as i32
}

fn erase_cells(n: usize) {
    let mut i = 0;
    while i < n {
        out(b"\x08 \x08");
        i += 1;
    }
}

/// Clearing by scrolling: no escape sequence ever reaches the serial log.
fn clear_screen() {
    let mut ws = [0u16; 4];
    let r = unsafe { syscall3(SYS_IOCTL, 0, TIOCGWINSZ, ws.as_mut_ptr() as u64) };
    let n = if r == 0 && ws[0] > 0 { ws[0] as usize } else { 24 };
    let mut i = 0;
    while i < n {
        out(b"\n");
        i += 1;
    }
}

/// Replace the text after the prompt: erase what was shown, write the new line
/// and leave the cursor at `cur`. Only \b moves left, so no escape sequence
/// reaches the serial log.
fn redraw_at(line: &[u8], shown: usize, len: usize, cur: usize) {
    erase_cells(shown);
    out(&line[..len]);
    move_left(len - cur);
}

fn move_left(n: usize) {
    let mut i = 0;
    while i < n {
        out(b"\x08");
        i += 1;
    }
}

/// Reads the rest of a CSI sequence (ESC [ already consumed); returns the
/// final byte and the first numeric parameter (0 when absent).
fn read_csi() -> (u8, u32) {
    let mut p = 0u32;
    loop {
        let d = read_byte(ESC_TIMEOUT_MS);
        if d < 0 { return (0, 0) }
        let b = d as u8;
        if b >= b'0' && b <= b'9' {
            if p < 100000 { p = p * 10 + (b - b'0') as u32; }
        } else if b == b';' {
            p = 0;
        } else {
            return (b, p);
        }
    }
}

/// Read one line with echo, cursor movement, history and kill keys; returns
/// its length or -1 when the console stays idle for IDLE_MS.
fn readline(line: &mut [u8; LINE_MAX]) -> i32 {
    let mut len = 0usize;
    let mut cur = 0usize;
    let mut hidx = 0usize;
    write_prompt();
    loop {
        let c = read_byte(IDLE_MS);
        if c < 0 { return -1 }
        match c as u8 {
            b'\n' | b'\r' => {
                out(b"\n");
                hist_push(&line[..len]);
                return len as i32;
            }
            0x7f | 0x08 => {
                if cur > 0 {
                    let mut i = cur - 1;
                    while i + 1 < len { line[i] = line[i + 1]; i += 1 }
                    len -= 1;
                    cur -= 1;
                    redraw_at(line, len + 1, len, cur);
                }
            }
            0x0b => {
                // Ctrl-K: kill from the cursor to the end of the line. Write the
                // tail first so the cursor sits at the end when erasing starts.
                out(&line[cur..len]);
                erase_cells(len - cur);
                len = cur;
            }
            0x15 => {
                // Ctrl-U: kill the whole line.
                out(&line[cur..len]);
                erase_cells(len);
                len = 0;
                cur = 0;
            }
            0x17 => {
                // Ctrl-W: kill the word before the cursor.
                let mut start = cur;
                while start > 0 && line[start - 1] == b' ' { start -= 1 }
                while start > 0 && line[start - 1] != b' ' { start -= 1 }
                if start < cur {
                    let n = cur - start;
                    let mut i = start;
                    while i + n < len { line[i] = line[i + n]; i += 1 }
                    let shown = len;
                    len -= n;
                    cur = start;
                    redraw_at(line, shown, len, cur);
                }
            }
            0x01 => { move_left(cur); cur = 0; }
            0x05 => { out(&line[cur..len]); cur = len; }
            0x03 => {
                out(b"^C\n");
                len = 0;
                cur = 0;
                hidx = 0;
                write_prompt();
            }
            0x04 => {
                if len == 0 {
                    out(b"\n");
                    unsafe { exit(0) }
                }
            }
            0x0c => {
                clear_screen();
                write_prompt();
                out(&line[..len]);
                move_left(len - cur);
            }
            0x1b => {
                if read_byte(ESC_TIMEOUT_MS) != b'[' as i32 { continue }
                let (fin, prm) = read_csi();
                match fin {
                    b'A' => {
                        if hidx < hist().n {
                            let shown = len;
                            hidx += 1;
                            len = hist_load(hidx, line);
                            cur = len;
                            redraw_at(line, shown, len, cur);
                        }
                    }
                    b'B' => {
                        if hidx > 0 {
                            let shown = len;
                            hidx -= 1;
                            len = hist_load(hidx, line);
                            cur = len;
                            redraw_at(line, shown, len, cur);
                        }
                    }
                    b'C' => {
                        if cur < len {
                            out(&line[cur..cur + 1]);
                            cur += 1;
                        }
                    }
                    b'D' => {
                        if cur > 0 {
                            out(b"\x08");
                            cur -= 1;
                        }
                    }
                    b'H' => { move_left(cur); cur = 0; }
                    b'F' => { out(&line[cur..len]); cur = len; }
                    b'~' => {
                        match prm {
                            1 | 7 => { move_left(cur); cur = 0; }
                            4 | 8 => { out(&line[cur..len]); cur = len; }
                            3 => {
                                if cur < len {
                                    let mut i = cur;
                                    while i + 1 < len { line[i] = line[i + 1]; i += 1 }
                                    len -= 1;
                                    redraw_at(line, len + 1, len, cur);
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            c if c >= 0x20 && c < 0x7f => {
                if len < line.len() - 1 {
                    let mut i = len;
                    while i > cur {
                        line[i] = line[i - 1];
                        i -= 1;
                    }
                    line[cur] = c;
                    len += 1;
                    cur += 1;
                    hidx = 0;
                    out(&line[cur - 1..len]);
                    move_left(len - cur);
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// curl: HTTP/1.0 over AF_INET sockets, DNS from /etc/resolv.conf
//
// The kernel already exposes socket/connect/sendto/recvfrom/poll (net/dispatch).
// There is no TLS anywhere in the system yet, so only http:// URLs work.
// ---------------------------------------------------------------------------
const SYS_SOCKET: u64 = 41;
const SYS_CONNECT: u64 = 42;
const SYS_SENDTO: u64 = 44;
const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const NET_TIMEOUT_MS: i64 = 30_000;

#[repr(C)]
struct SockAddrIn {
    family: u16,
    port: u16,
    addr: [u8; 4],
    zero: [u8; 8],
}

static mut DNS_BUF: [u8; 512] = [0; 512];
static mut HDR_BUF: [u8; 4096] = [0; 4096];
static mut LOC_BUF: [u8; 512] = [0; 512];
static mut REQ_BUF: [u8; 1024] = [0; 1024];

fn dns_buf() -> &'static mut [u8; 512] {
    unsafe { &mut *core::ptr::addr_of_mut!(DNS_BUF) }
}
fn hdr_buf() -> &'static mut [u8; 4096] {
    unsafe { &mut *core::ptr::addr_of_mut!(HDR_BUF) }
}
fn loc_buf() -> &'static mut [u8; 512] {
    unsafe { &mut *core::ptr::addr_of_mut!(LOC_BUF) }
}
fn req_buf() -> &'static mut [u8; 1024] {
    unsafe { &mut *core::ptr::addr_of_mut!(REQ_BUF) }
}

fn addr_in(ip: [u8; 4], port: u16) -> SockAddrIn {
    SockAddrIn { family: AF_INET as u16, port: port.to_be(), addr: ip, zero: [0; 8] }
}

fn fd_write(fd: i64, bytes: &[u8]) {
    unsafe { write_all(fd as i32, bytes) }
}

fn socket_new(ty: u64) -> i64 {
    unsafe { syscall3(SYS_SOCKET, AF_INET, ty, 0) }
}

fn poll_fd(fd: i64, events: i16, ms: i64) -> bool {
    let mut fds = [PollFd { fd: fd as i32, events, revents: 0 }];
    let r = unsafe { syscall3(SYS_POLL, fds.as_mut_ptr() as u64, 1, ms as u64) };
    r > 0 && (unsafe { (*fds.as_ptr()).revents } & events) != 0
}

fn read_fd(fd: i64, buf: &mut [u8]) -> i64 {
    unsafe { syscall3(SYS_READ, fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64) }
}

fn strip_prefix<'a>(b: &'a [u8], p: &[u8]) -> Option<&'a [u8]> {
    if b.len() < p.len() || !eq(&b[..p.len()], p) { return None }
    Some(&b[p.len()..])
}

/// Dotted quad only (10.0.2.2); no leading zero rules needed here.
fn parse_ipv4(s: &[u8]) -> Option<[u8; 4]> {
    let mut ip = [0u8; 4];
    let mut n = 0usize;
    let mut v = 0u32;
    let mut digits = 0usize;
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c == b'.' {
            if digits == 0 || n >= 3 || v > 255 { return None }
            ip[n] = v as u8;
            n += 1;
            v = 0;
            digits = 0;
        } else if c.is_ascii_digit() {
            v = v * 10 + (c - b'0') as u32;
            digits += 1;
        } else {
            return None;
        }
        i += 1;
    }
    if digits == 0 || n != 3 || v > 255 { return None }
    ip[3] = v as u8;
    Some(ip)
}

/// First \`nameserver\` of /etc/resolv.conf (written by the kernel from the
/// DHCP lease), else of /proc/net/pnp.
fn dns_nameserver() -> Option<[u8; 4]> {
    let paths: [&[u8]; 2] = [b"/etc/resolv.conf", b"/proc/net/pnp"];
    let io = io_buf();
    let mut k = 0;
    while k < paths.len() {
        let fd = open_read(paths[k]);
        k += 1;
        if fd < 0 { continue }
        let n = read_fd(fd, io);
        close_fd(fd);
        if n <= 0 { continue }
        let n = n as usize;
        let key = b"nameserver";
        let mut i = 0;
        while i + key.len() < n {
            if eq(&io[i..i + key.len()], key) {
                let mut j = i + key.len();
                while j < n && (io[j] == b' ' || io[j] == b'\t') { j += 1 }
                let start = j;
                while j < n && io[j] != b'\n' && io[j] != b'\r' && io[j] != b' ' { j += 1 }
                if let Some(ip) = parse_ipv4(&io[start..j]) { return Some(ip) }
            }
            i += 1;
        }
    }
    None
}

fn rd16(b: &[u8], at: usize) -> u32 {
    ((b[at] as u32) << 8) | b[at + 1] as u32
}

/// Skips a (possibly compressed) DNS name; returns the offset after it.
fn dns_skip_name(b: &[u8], mut p: usize) -> Option<usize> {
    while p < b.len() {
        let l = b[p];
        if l == 0 { return Some(p + 1) }
        if l & 0xc0 == 0xc0 { return if p + 2 <= b.len() { Some(p + 2) } else { None } }
        p += 1 + l as usize;
    }
    None
}

fn dns_parse(b: &[u8]) -> Option<[u8; 4]> {
    if b.len() < 12 { return None }
    let qd = rd16(b, 4);
    let an = rd16(b, 6);
    let mut p = 12usize;
    let mut q = 0;
    while q < qd {
        p = dns_skip_name(b, p)?;
        if p + 4 > b.len() { return None }
        p += 4;
        q += 1;
    }
    let mut a = 0;
    while a < an {
        p = dns_skip_name(b, p)?;
        if p + 10 > b.len() { return None }
        let ty = rd16(b, p);
        let rdlen = rd16(b, p + 8) as usize;
        p += 10;
        if p + rdlen > b.len() { return None }
        if ty == 1 && rdlen == 4 { return Some([b[p], b[p + 1], b[p + 2], b[p + 3]]) }
        p += rdlen;
        a += 1;
    }
    None
}

fn dns_lookup(ns: [u8; 4], name: &[u8]) -> Option<[u8; 4]> {
    let b = dns_buf();
    b[0] = 0x46;
    b[1] = 0x52;
    b[2] = 0x01;
    b[3] = 0x00;
    b[4] = 0;
    b[5] = 1;
    b[6] = 0;
    b[7] = 0;
    b[8] = 0;
    b[9] = 0;
    b[10] = 0;
    b[11] = 0;
    let mut p = 12usize;
    let mut i = 0usize;
    while i < name.len() {
        let start = i;
        while i < name.len() && name[i] != b'.' { i += 1 }
        let l = i - start;
        if l == 0 || l > 63 || p + 1 + l >= 480 { return None }
        b[p] = l as u8;
        p += 1;
        let mut k = 0;
        while k < l {
            b[p] = name[start + k];
            p += 1;
            k += 1;
        }
        if i < name.len() { i += 1 }
    }
    b[p] = 0;
    p += 1;
    b[p] = 0;
    b[p + 1] = 1;
    b[p + 2] = 0;
    b[p + 3] = 1;
    p += 4;

    let fd = socket_new(SOCK_DGRAM);
    if fd < 0 { return None }
    let to = addr_in(ns, 53);
    let r = unsafe {
        syscall6(SYS_SENDTO, fd as u64, b.as_ptr() as u64, p as u64, 0,
                 &to as *const SockAddrIn as u64, 16)
    };
    let mut got = None;
    if r as usize == p && poll_fd(fd, POLLIN, 5000) {
        let n = read_fd(fd, b);
        if n > 12 { got = dns_parse(&b[..n as usize]) }
    }
    close_fd(fd);
    got
}

fn resolve_host(host: &[u8]) -> Option<[u8; 4]> {
    if let Some(ip) = parse_ipv4(host) { return Some(ip) }
    if eq(host, b"localhost") { return Some([127, 0, 0, 1]) }
    dns_lookup(dns_nameserver()?, host)
}

struct Url<'a> {
    host: &'a [u8],
    port: u16,
    path: &'a [u8],
}

fn parse_url(u: &[u8]) -> Option<Url<'_>> {
    let rest = strip_prefix(u, b"http://")?;
    let mut i = 0;
    while i < rest.len() && rest[i] != b'/' && rest[i] != b':' { i += 1 }
    if i == 0 { return None }
    let host = &rest[..i];
    let mut port = 80u16;
    if i < rest.len() && rest[i] == b':' {
        i += 1;
        let start = i;
        let mut v = 0u32;
        while i < rest.len() && rest[i].is_ascii_digit() {
            v = v * 10 + (rest[i] - b'0') as u32;
            if v > 65535 { return None }
            i += 1;
        }
        if i == start || v == 0 { return None }
        port = v as u16;
    }
    let path = if i < rest.len() { &rest[i..] } else { b"/" };
    Some(Url { host, port, path })
}

struct Opts<'a> {
    out_file: Option<&'a [u8]>,
    show_hdr: bool,
    head: bool,
    data: Option<&'a [u8]>,
    method: Option<&'a [u8]>,
    follow: bool,
}

fn req_add(b: &mut [u8], p: &mut usize, s: &[u8]) -> bool {
    if *p + s.len() > b.len() { return false }
    let mut i = 0;
    while i < s.len() {
        b[*p] = s[i];
        *p += 1;
        i += 1;
    }
    true
}

/// First line status code (200, 404, ...), 0 when unparsable.
fn http_status(h: &[u8]) -> i32 {
    let mut i = 0;
    while i < h.len() && h[i] != b' ' { i += 1 }
    if i + 4 > h.len() { return 0 }
    let d = [h[i + 1], h[i + 2], h[i + 3]];
    let mut k = 0;
    while k < 3 {
        if !d[k].is_ascii_digit() { return 0 }
        k += 1;
    }
    ((d[0] - b'0') as i32) * 100 + ((d[1] - b'0') as i32) * 10 + (d[2] - b'0') as i32
}

/// Copies the Location header into LOC_BUF; returns its length (0 if absent).
fn http_location(h: &[u8]) -> usize {
    let key = b"location:";
    let mut i = 0;
    while i + key.len() <= h.len() {
        let mut j = 0;
        let mut hit = true;
        while j < key.len() {
            let c = h[i + j];
            let lc = if c >= b'A' && c <= b'Z' { c + 32 } else { c };
            if lc != key[j] { hit = false; break }
            j += 1;
        }
        if hit {
            let mut k = i + key.len();
            while k < h.len() && (h[k] == b' ' || h[k] == b'\t') { k += 1 }
            let start = k;
            while k < h.len() && h[k] != b'\r' && h[k] != b'\n' { k += 1 }
            let n = k - start;
            if n == 0 || n >= loc_buf().len() { return 0 }
            let lb = loc_buf();
            let mut x = 0;
            while x < n {
                lb[x] = h[start + x];
                x += 1;
            }
            return n;
        }
        i += 1;
    }
    0
}

/// One request/response. Returns (exit code, status, Location length).
fn http_fetch(url: &Url, opts: &Opts, out_fd: i64) -> (i32, i32, usize) {
    let ip = match resolve_host(url.host) {
        Some(ip) => ip,
        None => {
            out(b"curl: nao resolveu ");
            out(url.host);
            out(b"\n");
            return (6, 0, 0);
        }
    };
    let fd = socket_new(SOCK_STREAM);
    if fd < 0 {
        out(b"curl: socket falhou\n");
        return (7, 0, 0);
    }
    let sa = addr_in(ip, url.port);
    if unsafe { syscall3(SYS_CONNECT, fd as u64, &sa as *const SockAddrIn as u64, 16) } < 0 {
        out(b"curl: conexao recusada\n");
        close_fd(fd);
        return (7, 0, 0);
    }

    let rb = req_buf();
    let mut p = 0usize;
    let method: &[u8] = match opts.method {
        Some(m) => m,
        None => if opts.head { b"HEAD" } else if opts.data.is_some() { b"POST" } else { b"GET" },
    };
    let ok = req_add(rb, &mut p, method)
        && req_add(rb, &mut p, b" ")
        && req_add(rb, &mut p, url.path)
        && req_add(rb, &mut p, b" HTTP/1.0\r\nHost: ")
        && req_add(rb, &mut p, url.host);
    if !ok {
        close_fd(fd);
        out(b"curl: URL grande demais\n");
        return (3, 0, 0);
    }
    if url.port != 80 {
        let mut port_buf = [0u8; 6];
        let mut q = 6usize;
        let mut v = url.port as u32;
        loop {
            q -= 1;
            port_buf[q] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 { break }
        }
        if !req_add(rb, &mut p, b":") || !req_add(rb, &mut p, &port_buf[q..]) {
            close_fd(fd);
            return (3, 0, 0);
        }
    }
    if !req_add(rb, &mut p, b"\r\nUser-Agent: ferrite-curl/0.1\r\nAccept: */*\r\nConnection: close\r\n") {
        close_fd(fd);
        out(b"curl: URL grande demais\n");
        return (3, 0, 0);
    }
    if let Some(d) = opts.data {
        let mut len_buf = [0u8; 12];
        let mut q = 12usize;
        let mut v = d.len() as u32;
        loop {
            q -= 1;
            len_buf[q] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 { break }
        }
        if !req_add(rb, &mut p, b"Content-Type: application/x-www-form-urlencoded\r\nContent-Length: ")
            || !req_add(rb, &mut p, &len_buf[q..])
            || !req_add(rb, &mut p, b"\r\n")
        {
            close_fd(fd);
            return (3, 0, 0);
        }
    }
    if !req_add(rb, &mut p, b"\r\n") {
        close_fd(fd);
        return (3, 0, 0);
    }
    if let Some(d) = opts.data {
        if !req_add(rb, &mut p, d) {
            close_fd(fd);
            out(b"curl: corpo grande demais (max 900 bytes)\n");
            return (3, 0, 0);
        }
    }
    fd_write(fd, &rb[..p]);

    let io = io_buf();
    let hb = hdr_buf();
    let mut hlen = 0usize;
    let mut done = false;
    let mut status = 0i32;
    let mut loc = 0usize;
    loop {
        if !poll_fd(fd, POLLIN, NET_TIMEOUT_MS) { break }
        let n = read_fd(fd, io);
        if n <= 0 { break }
        let n = n as usize;
        if done {
            fd_write(out_fd, &io[..n]);
            continue;
        }
        let mut i = 0;
        while i < n {
            if hlen < hb.len() {
                hb[hlen] = io[i];
                hlen += 1;
            }
            i += 1;
            if hlen >= 4 && eq(&hb[hlen - 4..hlen], b"\r\n\r\n") {
                done = true;
                break;
            }
        }
        if done {
            status = http_status(&hb[..hlen]);
            loc = http_location(&hb[..hlen]);
            if opts.show_hdr { fd_write(out_fd, &hb[..hlen]) }
            if i < n { fd_write(out_fd, &io[i..n]) }
        }
    }
    close_fd(fd);
    if !done {
        out(b"curl: resposta sem cabecalho (timeout ou conexao perdida)\n");
        return (8, 0, 0);
    }
    (0, status, loc)
}

fn cmd_curl(a: &[&[u8]]) -> i32 {
    let mut opts = Opts { out_file: None, show_hdr: false, head: false, data: None, method: None, follow: false };
    let mut url: Option<&[u8]> = None;
    let mut i = 1;
    while i < a.len() {
        let w = a[i];
        if eq(w, b"-o") {
            i += 1;
            if i >= a.len() { break }
            opts.out_file = Some(a[i]);
        } else if eq(w, b"-i") {
            opts.show_hdr = true;
        } else if eq(w, b"-I") {
            opts.head = true;
            opts.show_hdr = true;
        } else if eq(w, b"-d") {
            i += 1;
            if i >= a.len() { break }
            opts.data = Some(a[i]);
        } else if eq(w, b"-X") {
            i += 1;
            if i >= a.len() { break }
            opts.method = Some(a[i]);
        } else if eq(w, b"-L") {
            opts.follow = true;
        } else if !w.is_empty() && w[0] == b'-' {
            out(b"curl: opcao desconhecida ");
            out(w);
            out(b"\n");
            return 2;
        } else {
            url = Some(w);
        }
        i += 1;
    }
    let target = match url {
        Some(u) => u,
        None => {
            out(b"uso: curl [opcoes] http://HOST[:PORTA]/CAMINHO\n");
            out(b"  -o ARQ  grava o corpo no arquivo   -i  inclui cabecalhos\n");
            out(b"  -I      HEAD                       -d DADOS  POST\n");
            out(b"  -X MET  metodo                     -L  segue Location\n");
            out(b"sem TLS: https e' o proximo passo (nao ha pilha TLS no kernel)\n");
            return 2;
        }
    };
    let out_fd = match opts.out_file {
        Some(f) => {
            let fd = open_fd(f, O_WRONLY | O_CREAT | O_TRUNC);
            if fd < 0 {
                err(b"curl", f, fd);
                return 23;
            }
            fd
        }
        None => unsafe { *core::ptr::addr_of!(OUT_FD) },
    };
    let mut cur = target;
    let mut depth = 0u8;
    let code = loop {
        let u = match parse_url(cur) {
            Some(u) => u,
            None => {
                out(b"curl: URL invalida (usa http://HOST/caminho)\n");
                break 3;
            }
        };
        let (code, status, loc) = http_fetch(&u, &opts, out_fd);
        if code != 0 { break code }
        if !opts.follow || depth == 3 || loc == 0 || !(300..400).contains(&status) { break 0 }
        let lb = loc_buf();
        if strip_prefix(&lb[..loc], b"http://").is_none() {
            out(b"curl: Location relativo ignorado\n");
            break 0;
        }
        cur = &lb[..loc];
        depth += 1;
    };
    if opts.out_file.is_some() && out_fd != 1 { close_fd(out_fd) }
    code
}

fn cmd_help(_a: &[&[u8]]) -> i32 {
    out(b"operadores: > >> < |  (ex.: ls / | head -n 5, echo oi > /f)\n");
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

fn cmd_clear(_a: &[&[u8]]) -> i32 {
    clear_screen();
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
    let path: &[u8] = if a.len() > 1 { a[1] } else { HOME_DIR };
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

/// Copies everything readable on `fd` to the current output.
fn stream_fd(fd: i64) -> i32 {
    let io = io_buf();
    loop {
        let n = unsafe { syscall3(SYS_READ, fd as u64, io.as_mut_ptr() as u64, io.len() as u64) };
        if n < 0 { return 1 }
        if n == 0 { return 0 }
        out(&io[..n as usize]);
    }
}

/// Copies at most `want` lines of `fd` to the current output.
fn head_fd(fd: i64, want: u64) -> i32 {
    let io = io_buf();
    let mut left = want;
    loop {
        let n = unsafe { syscall3(SYS_READ, fd as u64, io.as_mut_ptr() as u64, io.len() as u64) };
        if n <= 0 { return 0 }
        let n = n as usize;
        let mut cut = 0;
        while cut < n && left > 0 {
            if io[cut] == b'\n' { left -= 1 }
            cut += 1;
        }
        out(&io[..cut]);
        if left == 0 { return 0 }
    }
}

fn cmd_cat(a: &[&[u8]]) -> i32 {
    if a.len() < 2 { return stream_fd(0) }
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
    if start >= a.len() { return head_fd(0, want) }
    let mut i = start;
    while i < a.len() {
        let fd = open_read(a[i]);
        if fd < 0 {
            err(b"head", a[i], fd);
            return 1;
        }
        head_fd(fd, want);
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

fn cmd_chmod(a: &[&[u8]]) -> i32 {
    if a.len() < 3 {
        out(b"uso: chmod MODO ARQUIVO...\n");
        return 1;
    }
    let mode = match parse_octal(a[1]) {
        Some(m) => m,
        None => {
            out(b"chmod: modo octal invalido\n");
            return 1;
        }
    };
    let mut i = 2;
    while i < a.len() {
        let ptr = match fill(path_a(), a[i]) {
            Some(ptr) => ptr,
            None => return 1,
        };
        let r = unsafe { syscall3(SYS_FCHMODAT, AT_FDCWD as u64, ptr as u64, mode as u64) };
        if r < 0 {
            err(b"chmod", a[i], r);
            return 1;
        }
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

/// Shows the keyboard layout the kernel booted with (ferrite.kbd=...).
fn cmd_kbd(_a: &[&[u8]]) -> i32 {
    let fd = open_read(b"/proc/cmdline");
    let io = io_buf();
    let mut layout: &[u8] = b"us";
    if fd >= 0 {
        let n = read_fd(fd, io);
        close_fd(fd);
        if n > 0 {
            let n = n as usize;
            let key = b"ferrite.kbd=";
            let mut i = 0;
            while i + key.len() < n {
                if eq(&io[i..i + key.len()], key) {
                    let mut j = i + key.len();
                    while j < n && io[j] != b' ' && io[j] != b'\n' && io[j] != b'\r' { j += 1 }
                    layout = if j > i + key.len() { &io[i + key.len()..j] } else { b"us" };
                    break;
                }
                i += 1;
            }
        }
    }
    out(b"layout do teclado: ");
    out(layout);
    out(b"\n");
    if eq(layout, b"abnt2") || eq(layout, b"br-abnt2") {
        out(b"(ABNT2: barra, interrogacao, ponto-e-virgula, barra invertida, ^, acentos)\n");
    } else {
        out(b"(US: para ABNT2 use 'ferrite.kbd=abnt2' no CMDLINE.TXT)\n");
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
    Entry { name: b"clear", run: cmd_clear, help: b"limpa a tela (Ctrl-L)" },
    Entry { name: b"ls", run: cmd_ls, help: b"lista diretorio (-l, -a)" },
    Entry { name: b"cd", run: cmd_cd, help: b"muda o diretorio atual" },
    Entry { name: b"pwd", run: cmd_pwd, help: b"diretorio atual" },
    Entry { name: b"cat", run: cmd_cat, help: b"escreve arquivos (ou stdin) na saida" },
    Entry { name: b"head", run: cmd_head, help: b"primeiras linhas (-n N)" },
    Entry { name: b"curl", run: cmd_curl, help: b"baixa http:// (-o, -i, -I, -d, -X, -L)" },
    Entry { name: b"hexdump", run: cmd_hexdump, help: b"bytes em hexadecimal" },
    Entry { name: b"echo", run: cmd_echo, help: b"escreve argumentos (-n)" },
    Entry { name: b"touch", run: cmd_touch, help: b"cria arquivo vazio" },
    Entry { name: b"which", run: cmd_which, help: b"procura comando no PATH" },
    Entry { name: b"export", run: cmd_export, help: b"define PATH (export PATH=DIR:DIR)" },
    Entry { name: b"chmod", run: cmd_chmod, help: b"muda permissoes (chmod 755 ARQ)" },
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
    Entry { name: b"kbd", run: cmd_kbd, help: b"layout do teclado" },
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
        setup_user_fs();
        if let Some(p) = fill(path_a(), HOME_DIR) {
            unsafe { syscall3(SYS_CHDIR, p as u64, 0, 0) };
        }
        let _ = set_path(DEFAULT_PATH);
        let _ = set_raw_mode();

        write_all(1, b"ferrite-init: hello from Linux ABI\n");
        write_all(1, b"ferrite-init: digite 'help' para os comandos\n");

        let line = line_buf();
        loop {
            let n = readline(line);
            if n < 0 { idle_exit() }
            let len = n as usize;
            let mut a = 0usize;
            while a < len && (line[a] == b' ' || line[a] == b'\t') { a += 1 }
            let mut b = len;
            while b > a && (line[b - 1] == b' ' || line[b - 1] == b'\t') { b -= 1 }
            if b == a { continue }
            if eq(&line[a..b], b"q") || eq(&line[a..b], b"exit") { exit(0) }
            run_line(&line[a..b]);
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