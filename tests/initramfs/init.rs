#![no_std]
#![no_main]

// Minimal static /init for the Ivy Bridge bring-up (see
// docs/superpowers/plans/2026-12-12-ivybridge-port.md, Task 5/6).
//
// It deliberately touches the two paths that #UD on x86-64-v1/v2 CPUs:
//   1. writing to the 2 MiB-aligned block of a fresh 4 MiB anonymous mmap
//      forces `alloc_huge_at` -> `zero_huge_hybrid` (AVX2 vmovntdq path);
//   2. `write(2)` forces `uaccess_copy` (stac/clac path).
// If either guard is missing the kernel dies with #UD before the marker
// below reaches the serial; with the guards, the marker prints and the
// kernel powers off with status 0 (QEMU_EXIT=1 via isa-debug-exit).
use core::arch::global_asm;

global_asm!(r#"
.text
.globl _start
_start:
    /* mmap(0, 4 MiB, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0) */
    xor %edi, %edi
    mov $0x400000, %esi
    mov $3, %edx
    mov $0x22, %r10d
    mov $-1, %r8
    xor %r9d, %r9d
    mov $9, %eax
    syscall
    test %rax, %rax
    js 1f
    /* first byte of the 2 MiB-aligned block inside the mapping */
    mov %rax, %rcx
    add $0x1fffff, %rcx
    and $-0x200000, %rcx
    movb $1, (%rcx)
1:
    /* write(1, msg, len) */
    mov $1, %edi
    lea msg(%rip), %rsi
    mov $msg_len, %edx
    mov $1, %eax
    syscall
    /* nanosleep(2 seconds): keep the screen up long enough for the harness
       screendump (init otherwise powers off within ~30 ms of USERSPACE). */
    lea ts(%rip), %rdi
    xor %esi, %esi
    mov $35, %eax
    syscall
    /* exit_group(0) */
    xor %edi, %edi
    mov $231, %eax
    syscall
2:  jmp 2b
.section .rodata
.align 8
ts: .quad 2
    .quad 0
msg: .ascii "ferrite-init: hello from Linux ABI\n"
.set msg_len, . - msg
.section .note.GNU-stack,"",@progbits
"#, options(att_syntax));
