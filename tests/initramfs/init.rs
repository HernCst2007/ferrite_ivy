#![no_std]

//! Minimal interactive `/init` for the live initramfs.
//!
//! Reads the console TTY (fds 0/1/2 are `/dev/console`, set up by
//! `start_init`) and prints each line back, so a PS/2 or serial keyboard can be
//! verified end to end. A 30 s idle timeout keeps unattended boots terminating
//! with status 0.
//!
//! The 2 MiB-aligned write after the mmap still exercises the x86-64-v2 guards
//! documented in `docs/HARDWARE.md` (huge-page zeroing path).

use core::arch::asm;
use core::panic::PanicInfo;

const SYS_READ: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_POLL: u64 = 7;
const SYS_MMAP: u64 = 9;
const SYS_EXIT_GROUP: u64 = 231;

const POLLIN: i16 = 1;
const IDLE_MS: i64 = 300_000;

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

unsafe fn exit(code: i32) -> ! {
    loop { unsafe { syscall3(SYS_EXIT_GROUP, code as u64, 0, 0); } }
}

unsafe fn idle_exit() -> ! {
    unsafe {
        write_all(1, b"\nferrite-init: sem entrada; saindo\n");
        exit(0)
    }
}

// The mouse is deliberately not polled here: the console has no line redraw,
// so printing a motion event while a line is being edited breaks the echoed
// line. The mouse stays available as an evdev device for the kernel and the
// GUI.

/// True for a line that is just "q" (optionally CR/LF terminated).
fn is_quit(line: &[u8]) -> bool {
    let mut n = line.len();
    while n > 0 && (line[n - 1] == b'\n' || line[n - 1] == b'\r') { n -= 1; }
    n == 1 && line[0] == b'q'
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

        write_all(1, b"ferrite-init: hello from Linux ABI\n");
        let mut buf = [0u8; 256];
        loop {
            write_all(1, b"ferrite-init> ");
            let mut fds = [PollFd { fd: 0, events: POLLIN, revents: 0 }];
            if syscall3(SYS_POLL, fds.as_mut_ptr() as u64, 1, IDLE_MS as u64) <= 0 {
                idle_exit();
            }
            if (*fds.as_ptr()).revents & POLLIN == 0 { continue }
            let n = syscall3(SYS_READ, 0, buf.as_mut_ptr() as u64, buf.len() as u64);
            if n <= 0 { idle_exit(); }
            let line = core::slice::from_raw_parts(buf.as_ptr(), n as usize);
            write_all(1, b"ferrite-init: got: ");
            write_all(1, line);
            if line.last() != Some(&b'\n') { write_all(1, b"\n"); }
            if is_quit(line) { exit(0) }
        }
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    unsafe { exit(1) }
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