# The vDSO: a small shared library in every program's address space, whose
# functions answer without a system call. One page, a complete ELF file;
# the page before it is what vdso.rs keeps up to date (`Data` there).
#
# Position-independent: the image is copied as it stands.

.section .rodata.vdso, "a"
.balign 4096
.global vdso_image
.global vdso_image_end

.set vdso_data, vdso_image - 4096
.set d_hz, vdso_data
.set d_boot, vdso_data + 8
.set d_slept, vdso_data + 16
.set d_frozen, vdso_data + 24
.set d_real, vdso_data + 32

vdso_image:
    # Elf64_Ehdr
    .byte 0x7f, 'E', 'L', 'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0
    .short 3, 62                    # ET_DYN, x86-64
    .long 1
    .quad 0                         # no entry point
    .quad vd_phdrs - vdso_image
    .quad 0                         # no sections
    .long 0
    .short 64, 56, 2, 64, 0, 0
vd_phdrs:
    .long 1, 5                      # PT_LOAD, R+X: all of it
    .quad 0, 0, 0
    .quad vdso_image_end - vdso_image, vdso_image_end - vdso_image, 4096
    .long 2, 4                      # PT_DYNAMIC, R
    .quad vd_dynamic - vdso_image, vd_dynamic - vdso_image, vd_dynamic - vdso_image
    .quad vd_dynamic_end - vd_dynamic, vd_dynamic_end - vd_dynamic, 8

vd_dynamic:
    .quad 14, vs_soname - vd_strtab # DT_SONAME
    .quad 4, vd_hash - vdso_image   # DT_HASH
    .quad 5, vd_strtab - vdso_image # DT_STRTAB
    .quad 6, vd_symtab - vdso_image # DT_SYMTAB
    .quad 10, vd_strtab_end - vd_strtab # DT_STRSZ
    .quad 11, 24                    # DT_SYMENT
    .quad 0x6ffffffc, vd_verdef - vdso_image # DT_VERDEF
    .quad 0x6ffffffd, 2             # DT_VERDEFNUM
    .quad 0x6ffffff0, vd_versym - vdso_image # DT_VERSYM
    .quad 0, 0
vd_dynamic_end:

.macro vd_sym name, func
    .long \name - vd_strtab
    .byte 0x12, 0                   # global function
    .short 1
    .quad \func - vdso_image
    .quad \func\()_end - \func
.endm
vd_symtab:
    .zero 24
    vd_sym vs_gettime, vd_clock_gettime
    vd_sym vs_timeofday, vd_gettimeofday
    vd_sym vs_time, vd_time

# Right after the symbols, as in Linux's image: some take that for their end.
vd_strtab:
    .byte 0
vs_soname:
    .asciz "linux-vdso.so.1"
vs_version:
    .asciz "LINUX_2.6"
vs_gettime:
    .asciz "__vdso_clock_gettime"
vs_timeofday:
    .asciz "__vdso_gettimeofday"
vs_time:
    .asciz "__vdso_time"
vd_strtab_end:

    .balign 8
# One bucket: the symbols one after another.
vd_hash:
    .long 1, 4
    .long 1
    .long 0, 2, 3, 0

vd_versym:
    .short 0, 2, 2, 2

    .balign 8
vd_verdef:
    .short 1, 1, 1, 1               # the library itself
    .long 0xdeebfa1, 20, 28
    .long vs_soname - vd_strtab, 0
    .short 1, 0, 2, 1               # LINUX_2.6
    .long 0x3ae75f6, 20, 0
    .long vs_version - vd_strtab, 0

# rax = ns since boot, r11 = ns of them suspended, as time::boot_ns has it;
# to `ask` if only the kernel can tell now. Uses rcx, rdx and r10.
.macro vd_boot_ns ask
70:
    mov r10, [rip + d_hz]
    test r10, r10
    jz \ask
    mov r11, [rip + d_slept]
    cmp qword ptr [rip + d_frozen], 0
    jne \ask
    lfence
    rdtsc
    shl rdx, 32
    or rax, rdx
    # Suspended in between: the time read belongs to another `slept`.
    cmp r11, [rip + d_slept]
    jne 70b
    sub rax, [rip + d_boot]
    jae 71f
    xor eax, eax
71:
    mov ecx, 1000000000
    mul rcx
    div r10
.endm

    .balign 16
vd_clock_gettime:
    cmp edi, 7
    ja 9f
    mov ecx, edi
    mov r8d, 1
    shl r8d, cl
    test r8d, 0xf3                  # not the clocks of CPU time
    jz 9f
    vd_boot_ns 9f
    test r8d, 0x52                  # the monotonic ones
    jz 2f
    sub rax, r11
    jae 3f
    xor eax, eax
    jmp 3f
2:
    test r8d, 0x21                  # the time of day
    jz 3f
    add rax, [rip + d_real]
3:
    xor edx, edx
    div rcx
    mov [rsi], rax
    mov [rsi + 8], rdx
    xor eax, eax
    ret
9:
    mov eax, 228
    syscall
    ret
vd_clock_gettime_end:

    .balign 16
vd_gettimeofday:
    test rdi, rdi
    jz 9f
    vd_boot_ns 9f
    test rsi, rsi
    jz 5f
    mov qword ptr [rsi], 0          # the time zone: UTC
5:
    add rax, [rip + d_real]
    xor edx, edx
    div rcx
    mov [rdi], rax
    mov eax, edx
    mov ecx, 1000
    xor edx, edx
    div ecx
    mov [rdi + 8], rax
    xor eax, eax
    ret
9:
    mov eax, 96
    syscall
    ret
vd_gettimeofday_end:

    .balign 16
vd_time:
    vd_boot_ns 9f
    add rax, [rip + d_real]
    xor edx, edx
    div rcx
    test rdi, rdi
    jz 4f
    mov [rdi], rax
4:
    ret
9:
    mov eax, 201
    syscall
    ret
vd_time_end:
vdso_image_end:
.text
