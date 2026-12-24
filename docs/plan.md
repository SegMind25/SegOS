# SegOS: a from-scratch operating system in Rust (plan)

Status: **Phases 0 to 7 done; Phases 8, 9 and 10 well under way**
(sections 14 to 16 say what works and what does not yet). SegOS boots on UEFI with its own
bootloader, segboot, mounts a read-write ext4 root from disk, and runs
**unmodified, dynamically linked Linux programs**: Ubuntu's bash, Python,
gcc, curl, ssh, weston, Firefox and LibreOffice, and Arch Linux's pacman in
a chroot. Ordinary 64-bit Windows programs run beside them through
SegOS's own Windows layer. It has its own desktop and an install disc. Twenty-two conformance
tests print byte for byte what they print on Linux; 55 kernel tests pass
in QEMU on 4 CPUs (debug and release); CI types commands into the shell
over the serial port and installs from the disc. No third-party crates.

## 1. The goal, stated precisely

"Run every application" decides the whole design. The applications people
use (Steam, Firefox, Chromium, Discord, Blender, LibreOffice, Wine/Proton for
Windows games) exist as **Linux x86-64 binaries**. Nobody will port them to a
new OS. So the new kernel must be **binary-compatible with Linux**: it loads
the same ELF files, answers the same system calls with the same numbers,
structures and error codes, and provides the same `/proc`, `/sys` and `/dev`
files those programs read.

That is the approach of gVisor, Asterinas, Kerla and Maestro, and of
FreeBSD's and Windows' (WSL1) Linux layers. It is the only realistic route
to "every application" for a new kernel.

Windows programs run through a layer of SegOS's own, `segwin`: it loads
them into an ordinary process and gives them Windows' library functions,
written in Rust (section 16). Wine and Proton are Linux programs and are
not part of SegOS.

Non-goals (at least for the first years): running Linux kernel modules,
NVIDIA's proprietary driver, a Secure Boot signature by Microsoft, legacy BIOS
boot (every PC since about 2012 has UEFI), 32-bit-only hardware,
architectures other than x86-64 (aarch64 later).

## 2. Architecture

```
 ┌──────────────────────────────────────────────────────────────┐
 │ Unmodified Linux apps: bash, coreutils, Mesa, Firefox, Steam │
 │ SegOS's own: segdesk (desktop, apps), segwin (Windows apps)  │
 ├──────────────────────────────────────────────────────────────┤
 │ glibc / musl (unmodified)                                    │
 ╞══════════════════════ syscall boundary (Linux ABI) ══════════╡
 │ segkernel (Rust, no_std)                                     │
 │  linux-abi: syscall table, errno, struct layouts, ioctls     │
 │  process:  tasks, threads, signals, futex, ptrace, cgroups*  │
 │  mm:       paging, mmap, COW fork, page cache, swap*         │
 │  vfs:      dentries, mounts, ext4, tmpfs, procfs, sysfs, dev │
 │  net:      sockets, unix, TCP/IP (smoltcp first), netlink    │
 │  drivers:  virtio, NVMe, AHCI, xHCI/USB HID, e1000, DRM/KMS  │
 │  sched:    SMP, per-CPU run queues, preemption               │
 ├──────────────────────────────────────────────────────────────┤
 │ segkernel-hal: x86-64 only (the one place for `unsafe` asm)  │
 │  GDT/IDT, APIC/x2APIC, HPET/TSC, ACPI, PCI(e), IOMMU*        │
 ╞══════════════════════════════════════════════════════════════╡
 │ segboot: our own UEFI bootloader (bootinfo protocol)         │
 └──────────────────────────────────────────────────────────────┘
        * later phases
```

Design decisions:

- **Monolithic kernel with a small unsafe core** ("framekernel", as in
  Asterinas). All `unsafe` code lives in `segkernel-hal` and a few audited
  modules; everything else is `#![forbid(unsafe_code)]`. This keeps Linux-like
  performance (no IPC per syscall, which a microkernel would pay on every
  `read()` from a game) while getting most of Rust's safety.
- **Linux ABI is the native ABI**, not an emulation layer. There is no
  second "own" syscall interface to maintain.
- **Drivers expose Linux's userspace interfaces**: DRM/KMS ioctls, evdev
  (`/dev/input/event*`), ALSA. Then Mesa, libinput, PipeWire and SegLinux's
  existing Smithay compositor work without changes.
- **Own bootloader, segboot** (UEFI only). It was Limine during Phases 0
  and 1; segboot replaced it so that every line of code SegOS runs is in
  this repository. It loads the kernel ELF, builds the first page tables,
  passes a memory map, the framebuffer and the ACPI RSDP in a small
  `BootInfo` structure (the `bootinfo` crate), and jumps to the kernel. The
  kernel starts the other CPUs itself from the ACPI MADT.
- **No third-party crates.** The kernel, segboot and xtask depend only on
  Rust's `core`, `alloc` and `std` (xtask). Things a crate would give us
  (x86 structures, page tables, the heap allocator, the console font, the
  FAT32 and GPT writers) are written here, small and fitted to SegOS. A
  crate is only worth adding if writing it would cost months (TCP/IP may
  be one; that is decided in Phase 6).
- **Toolchain**: stable Rust pinned in `rust-toolchain.toml`, built-in target
  `x86_64-unknown-none`, built with `cargo xtask` (build, run in QEMU, test).

## 3. Repository layout (target)

Today the kernel is one `kernel` crate with `hal/`, `mm/`, `task/`,
`proc/`, `fs/` and `syscall/` modules; they move into the crates below as
they grow.

```
Cargo.toml              workspace
rust-toolchain.toml
xtask/                  cargo xtask build|run|test|image; GPT, FAT32, cpio writers
boot/                   segboot, the UEFI bootloader
bootinfo/               the boot protocol shared by segboot and the kernel
kernel/
  hal/                  x86-64: boot entry, interrupts, paging, APIC, ACPI
  mm/                   frame allocator, page tables, VMAs, page cache
  sched/                tasks, SMP scheduler, timers
  vfs/                  VFS + tmpfs, devfs, procfs, sysfs, ext4, fat32
  net/                  socket layer, unix sockets, TCP/IP
  linux-abi/            syscall dispatch, every syscall in its own module
  drivers/              virtio-*, nvme, ahci, xhci, hid, e1000, gpu
  kernel/               the binary that ties it together
userland/
  hello/                the Phase 2 demo, /init today (C, built with musl-gcc)
  init/                 segos-init, PID 1, later
  tests/                syscall conformance tests (run on Linux AND SegOS)
docs/
```

The rootfs is not written from scratch: it uses unmodified binaries
(BusyBox/musl first, then a glibc-based distribution root such as Artix or
Alpine) so every phase is measured against real software.

## 4. Roadmap

Each phase ends with a demo that must work in QEMU and in CI.

| Phase | What gets built | Done when | Rough effort* |
|---|---|---|---|
| 0. Bring-up | Workspace, xtask, own UEFI bootloader (segboot), serial + framebuffer console, GDT/IDT, exceptions, physical frame allocator, kernel heap, paging | Kernel prints "SegOS" in QEMU, panics show a backtrace, CI boots it | 2–4 weeks |
| 1. Multitasking | APIC timer, kernel threads, preemptive scheduler, SMP bring-up, spinlocks/mutexes | 4 CPUs run kernel threads in parallel | 1–2 months |
| 2. First user process | Ring 3, `syscall`/`sysret`, ELF loader, address spaces, initramfs (cpio), tmpfs, ~40 syscalls (`read`, `write`, `mmap`, `brk`, `exit`, …) | A static musl "hello world" built on Linux runs unmodified | 1–2 months |
| 3. A shell | `fork` with copy-on-write, `execve`, `wait4`, pipes, signals, TTY + line discipline, `ioctl(TCGETS…)`, devfs, procfs basics | BusyBox `sh` runs; `ls \| grep \| wc` works | 2–3 months |
| 4. Real storage | PCI, virtio-blk, NVMe, AHCI, page cache, ext4 (read, then write), fat32 for the EFI partition | Boots from a disk with a full rootfs | 2–3 months |
| 5. glibc and dynamic linking | `ld-linux.so`, threads (`clone` flags, TLS, `futex`, `set_robust_list`), `epoll`, `eventfd`, `timerfd`, `signalfd`, `poll/select`, `/proc/self/*` | Unmodified Debian/Artix userland: bash, coreutils, python3, gcc compiling a program | 3–4 months |
| 6. Networking | virtio-net, e1000, TCP/IP (smoltcp, later own), unix sockets incl. `SCM_RIGHTS`, netlink (route, uevent) | `curl https://…` and `ssh` work | 2–3 months |
| 7. Graphics and input | DRM/KMS on virtio-gpu (then simple-framebuffer, then AMD/Intel), evdev, xHCI + USB HID, `memfd`, dma-buf | SegLinux's Rust compositor and shell run unchanged on SegOS | 4–6 months |
| 8. Desktop apps | Sound (virtio-snd, Intel HDA → ALSA interface), `inotify`, `fanotify`, seccomp, namespaces (for Flatpak/Chromium sandbox), `io_uring` subset | Firefox, Chromium, LibreOffice, Discord run | 6+ months |
| 9. Games | Mesa radv/iris on real AMD/Intel GPUs (amdgpu-compatible DRM is the largest single task), `ptrace`, cgroups v2 subset, Wine/Proton | Steam installs; a Proton game runs | 1 year+ |
| 10. Release | Installer (reuse SegLinux Setup's design), updates, real-hardware testing, power management | Installable ISO | ongoing |

\* For one or two experienced developers. Honest expectation: a shell in
3–6 months, a desktop with a browser in 2–3 years, Steam games longer. GPU
drivers for real hardware are the hardest part, as they were for every other
new OS.

## 5. How compatibility is measured

- **Syscall conformance suite** (`userland/tests`): small programs whose
  output is recorded on real Linux and compared on SegOS. Plus imported
  suites: LTP (Linux Test Project), gVisor's syscall tests, musl's libc-test.
- **Syscall coverage table** generated from the source: implemented /
  partial / `ENOSYS` for all ~360 x86-64 syscalls, published in `docs/`.
- **Application ladder** run in CI nightly: BusyBox → bash → coreutils →
  python → gcc → curl → weston → SegLinux compositor → Firefox → Steam.
- **`strace` on Linux** to find which syscalls an application needs before
  working on it.

## 6. What SegLinux keeps

Deleting the tree is not throwing it away; the userland pieces come back on
top of SegOS once Phase 7 is reached, because they are Linux programs:

- `seglinux-compositor` (Smithay) and `seglinux-shell` — the desktop.
- `seglinux-installer` / `seglinux-setup` — the installer design.
- `seglinux-pe`, `segrun` — Windows program support via Wine.
- `docs/gaming.md`, tuning knowledge — scheduler and latency targets.

They stay available in git history (`git show fededbe:crates/...`, the
SegLinux 1.0.0 tree) and can be
restored into `userland/` when needed.

## 7. Risks

| Risk | Mitigation |
|---|---|
| Scope is enormous | Strict phase gates; every phase ends in a working demo; never start a phase before the previous one passes CI |
| Linux ABI has many undocumented behaviours | Compare against real Linux with the conformance suite; read Linux source for semantics (not copying code: GPL) |
| GPU drivers | Start with virtio-gpu and simple-framebuffer; AMD first on real hardware because its documentation and Mesa driver are open |
| Licensing | Kernel code original under MIT/Apache-2.0; no code copied from Linux (GPL-2.0); rootfs binaries keep their own licences |
| `unsafe` bugs | Confine to `hal` and audited modules, `#![forbid(unsafe_code)]` elsewhere, Miri for pure logic, KASAN-like checks in debug builds |

## 8. Phase 2, as built

The demo: a static "hello world" built with musl on Linux, copied
unchanged into SegOS's initramfs, runs as `/init` and its output appears on
the console. What it took:

- **Address spaces** (`mm/vm.rs`): a page table per process, sharing the
  kernel half (all its top-level entries are created at boot). Regions
  record what each part of the lower half is; pages are mapped on first
  touch. The kernel copies to and from user memory through the direct map
  after checking the regions, so a bad pointer is `EFAULT`, never a kernel
  fault. PROT_NONE pages are kept present but kernel-only.
- **Ring 3** (`hal/syscall.rs`, `hal/user.rs`): `syscall` entry with
  `swapgs` and a per-thread kernel stack, one `iretq` exit shared with
  interrupts; FS/GS base and `fxsave` state switched with the thread.
- **ELF loader** (`proc/elf.rs`): `ET_EXEC` and static-PIE, the Linux
  initial stack with the auxiliary vector.
- **initramfs**: segboot loads `\boot\initramfs` (newc cpio, written by
  xtask); the kernel unpacks it into tmpfs. `/dev` has null, zero, full,
  random, urandom, tty and console.
- **79 system call numbers** (`syscall/`): files and directories, memory,
  identity, time, limits, signal bookkeeping (delivery is Phase 3).
- **Tests**: 24 in-kernel tests, including hand-made ELF programs that
  fault (SIGSEGV, SIGILL) without hurting the kernel, `/init` with its
  output captured, and `userland/tests/basics.c` (about 90 checks) whose
  output must match what it prints on Linux; xtask checks that on the build
  machine's Linux first.

## 9. Phase 3, as built

The demo: BusyBox `sh` runs and `ls | grep | wc` works. The BusyBox is
Ubuntu's `busybox-static` package (statically linked with glibc), copied
unchanged into the initramfs with a symbolic link per applet. What it took:

- **Copy-on-write `fork`** (`mm/vm.rs`, `mm/frame.rs`): every frame has a
  reference count; `fork` shares all pages read-only with a software COW
  bit, and the first write copies (or, for the last holder, just takes
  the page back). Kernel writes to user memory break COW first.
- **Processes** (`proc/`): a process table, parent and children, zombies
  and `wait4`/`waitid`, orphans handed to init, process groups and
  sessions, `clone` for processes (`fork`, `vfork`, `posix_spawn`'s
  `CLONE_VM | CLONE_VFORK`), `execve` with `#!` scripts. New threads
  start from a saved register frame, so `fork` children, `exec` and
  `/init` share one path into user mode.
- **Signals** (`proc/signal.rs`): delivery on every return to user mode,
  Linux's exact `rt_sigframe` (siginfo, ucontext, FPU state), `rt_sigreturn`,
  SA_RESTART, SA_RESETHAND, SA_NODEFER, alternate stacks, `sigsuspend`,
  default actions including stop and continue (and `WUNTRACED`), faults
  in user mode as SIGSEGV/SIGILL/SIGFPE to the program's handler.
  Blocking waits are interruptible: a signal kicks the sleeper, which
  returns `ERESTARTSYS`, turned into a restart or EINTR on the way out.
- **Files** (`fs/`): symbolic links (followed in lookups, 40 at most),
  canonical paths, `rename`, hard links, `chmod`, timestamps, FIFOs,
  pipes with PIPE_BUF atomicity and SIGPIPE, `poll`/`ppoll`/`select`/
  `pselect6`, `/proc` (`self`, `<pid>/{stat,status,cmdline,comm,exe,cwd,fd}`,
  `meminfo`, `uptime`, `mounts`, `cpuinfo`, `version`, `stat`), one
  `st_dev` per file system.
- **A terminal** (`tty.rs`, `drivers/`, `hal/ioapic.rs`): the I/O APIC
  routes the PS/2 keyboard and serial interrupts; the line discipline
  does canonical editing, echo, raw mode with VMIN/VTIME, `^C`/`^\`/`^Z`
  to the foreground group, termios, window size and the controlling
  terminal. The screen console understands the VT100/ANSI sequences line
  editors and `vi` use.
- **140 system call numbers**, `reboot` (ACPI power off from `\_S5_`, or
  a reset), `sysinfo`, `prctl`, a minimal `futex`.
- **Tests**: `userland/tests/process.c` and `shell.sh` join `basics.c`,
  each checked on Linux by xtask before SegOS runs it; and `cargo xtask
  test` ends by booting SegOS, typing commands into the shell over the
  serial port, checking their output and powering the machine off.

Two bugs found on the way, both now covered by tests: Phase 2's `TCGETS`
wrote 60 bytes (the C library's termios) where the kernel's struct is 36,
which would have corrupted a glibc program's stack; and naming a process
after its resolved executable instead of the path it was started by,
which stops BusyBox (it checks for "exe") from naming its applets.

## 10. Phase 4, as built

The demo: SegOS boots from a disk holding a full root file system. When a
partition has ext4 with `/init` on it, the kernel mounts it on `/` (as
Linux does with `root=`), adds `/dev`, `/proc` and a tmpfs `/tmp`, and
starts `/init` from the disk; the initramfs is only the fallback. `cargo
xtask` builds that disk (GPT, ext4 made by e2fsprogs' `mke2fs` from the
same tree as the initramfs) and every test run boots from it.

- **PCI** (`drivers/pci.rs`): every bus, device and function through the
  configuration ports; BARs sized and mapped uncached into a device
  window; bus mastering. (ECAM and MSI-X come with interrupt-driven I/O.)
- **Drivers**, polled, one request at a time, data through bounce pages:
  **virtio-blk** (virtio 1.x over PCI), **NVMe** (admin and one I/O queue
  pair, PRP lists, 512-byte and 4 KiB LBA namespaces), **AHCI** (SATA,
  READ/WRITE DMA EXT, FLUSH CACHE EXT).
- **Block layer** (`block/`): one interface for disks and partitions,
  `/dev` nodes with Linux's device numbers (`vda1`, `nvme0n1p1`, `sda1`),
  **GPT** partitions, and a **write-back block cache** under every disk
  (4 KiB blocks, LRU, merged writes), flushed by `sync`, `fsync`,
  `umount`, power-off and every 5 seconds.
- **File systems**: **ext2/3/4** (`fs/ext4/`): extents, indirect maps,
  64-bit, flex_bg, meta_bg, htree directories read linearly, inline
  data, fast and slow symlinks, devices and FIFOs; checked file by file
  against 21 `mke2fs` images. And **read-write**: block and inode
  allocation (bitmaps, group and superblock counts, uninitialised
  groups), extent trees grown and split, indirect maps, truncate, hard
  and symbolic links, rename, `chmod`, timestamps, checksums under
  `metadata_csum` or `gdt_csum`, the orphan list, and **jbd2 journal
  replay** at mount. Writes go in place with the journal kept empty, and
  leave a file system Linux's `e2fsck -fn` passes. A file system with a
  feature the writer does not handle mounts read-only. **FAT12/16/32**
  (`fs/fat.rs`), read-write with long names, checked with `fsck.fat` and
  `mtools`.
- **Mounts** (`fs/mount.rs`): a mount table crossed by path lookup in
  both directions, `mount` (tmpfs, proc, devtmpfs, ext2/3/4, vfat, bind,
  `--move`, read-only remount), `umount2`, `/proc/mounts`, `statfs`/`df`
  from the mounted file system, EXDEV across file systems, EROFS and
  EEXIST as Linux orders them.
- **Page cache** (`fs/pagecache.rs`): real **`MAP_SHARED`** file mappings.
  Pages are shared by every mapping, `read` and `write`, kept shared by
  `fork`, and written back on `msync`, `munmap`, `fsync`, `sync` and by
  the periodic flush. Shared anonymous memory is shared across `fork`.
- **Tests**: `userland/tests/mapping.c` (shared mappings, fork, msync,
  coherence), recorded on Linux like the others; the kernel tests and the
  serial-port shell session now run on the ext4 root.

## 11. Phase 5, as built

The demo: Ubuntu's own bash, coreutils, Python and gcc, dynamically
linked against glibc and unmodified, run on SegOS from its ext4 root; gcc
compiles and links a program there, and it runs. `cargo xtask` copies the
packages (and every library `ldd` finds) from the build machine onto the
root disk; they are guest software on the test disk, not part of SegOS.

- **Dynamic linking** (`proc/elf.rs`, `proc/exec.rs`): the program's
  `PT_INTERP` (`ld-linux-x86-64.so.2`) is loaded below the mmap area and
  started with `AT_BASE`/`AT_ENTRY`/`AT_PHDR`; glibc's loader does the rest.
- **Threads** (`proc/`): a process is a thread group; `clone` with
  `CLONE_THREAD` and the flags glibc and musl pass, TLS, set/clear tid,
  robust lists, `exit` per thread and `exit_group`, `execve` from a
  threaded process, process- and thread-directed signals (`tgkill`),
  `rt_sigtimedwait`, `/proc/<pid>/task`.
- **futex** (`proc/futex.rs`): wait/wake with exact counts, bitsets,
  requeue, WAKE_OP, absolute and relative timeouts, shared futexes keyed
  by physical page (PI later).
- **Event descriptors** (`fs/event.rs`): epoll (level, edge, one-shot,
  nested), eventfd, timerfd, signalfd, and inotify descriptors that never
  report (yet).
- **Waking only who waits**: each pipe, socket, event and timer
  descriptor has a key; an event wakes the pollers of that key, not every
  sleeper in `poll` and `epoll_wait`.
- **vDSO** (`vdso.rs`): `clock_gettime`, `gettimeofday` and `time` read the
  TSC in the program itself. Two thirds of the system calls Firefox made
  while starting were these.
- **Interrupt-driven disks** (`drivers/msi.rs`): virtio-blk and NVMe
  complete through MSI-X; waiting threads sleep. Python starts in 1.4 s
  instead of 3.3 s.
- **Smaller**: `statx`, extended-attribute calls answering as a file
  system without attributes, sockets refused as on a Linux without
  networking, a minimal `/sys` (CPU counts), `getcpu`.
- **Tests**: `userland/tests/threads.c` (86 checks) and `events.c` (129),
  recorded on Linux; the shell session runs bash, GNU `seq`, python3 (an
  8-thread pool) and gcc.

## 12. Phase 6, as built

The demo: on SegOS, Ubuntu's `curl` downloads over HTTPS from a server on
another machine (certificate verified, 4 MiB with a matching md5) and
`ssh` logs in to it with a key and runs a command. In CI the other
machine is the build machine: `cargo xtask test` starts a Python HTTPS
server and an unprivileged sshd there, which SegOS reaches through QEMU's
user network (10.0.2.2, `segos-host` in `/etc/hosts`).

- **The drivers' list** (`drivers/mod.rs`): a PCI driver is a value that says
  which devices it takes and how one starts. What none takes is told at
  start-up: `dmesg | grep "no driver"`.
- **virtio-net** (`drivers/virtio_net.rs`): receive and transmit
  virtqueues, a page per frame, no offloads; received frames raise MSI-X.
- **Realtek's wired cards** (`drivers/realtek.rs`): RTL8168, 8111, 8101
  to 8107, 8169 and the 8139C+, which share their rings of descriptors.
  Tested on QEMU's 8139C+ only. Not there: the 2.5-gigabit 8125, and
  Realtek's corrections for the PHYs.
- **Intel's gigabit cards** (`drivers/e1000.rs`): 8254x, 8257x, the I217
  to I219 in Intel's chipsets, 82576, I350, I210 and I211; MSI
  (`drivers/msi.rs`). Tested on the three QEMU emulates (82540EM, 82574L,
  82576), not yet on a real PC.
- **The stack** (`net/`), written for SegOS: interfaces `lo` and `ethN`,
  Ethernet and ARP (queueing until the answer), routing (subnet, default
  gateway, local addresses through loopback), IPv4 with fragments,
  ICMP (echo replies; raw and ping sockets), UDP, and TCP: three-way
  handshake both ways, listen backlog, retransmission timed by the
  measured round trip, scaled windows (1 MiB buffers), selective
  acknowledgements, fast retransmit and Reno's congestion control,
  zero-window probes, half-close, RST, TIME_WAIT. A network thread runs input and the timers.
- **DHCP** client on every interface, renewing its lease; `/proc/net/pnp`
  lists the DNS servers and `/etc/resolv.conf` links to it, as with
  Linux's kernel autoconfig.
- **Sockets**: AF_INET stream, datagram and ICMP; options (`SO_ERROR`
  for non-blocking connect, `TCP_NODELAY`, `SO_REUSEADDR`, ...);
  `SIOCGIF*` ioctls; NETLINK_ROUTE dumps of links, addresses and routes,
  and changes to them (`ip addr add`, `ip route add default`, `ip link
  set up`); `sendmmsg`/`recvmmsg` for glibc's resolver; `/proc/net/dev`,
  `route`, `tcp`.
- **Smaller**: `close_range`, `alarm`/`setitimer`/`getitimer` (ping's
  interval timer).
- **Tests**: `userland/tests/inet.c` (TCP and UDP over loopback, 68
  checks, recorded on Linux); the shell session checks DHCP, `ping`,
  `curl` over HTTPS and `ssh`, and `ping` through two of Intel's cards;
  kernel tests send 2 MiB over a network that loses 3% and reorders 3%.

- **IPv6** (`net/ip6.rs`): neighbour discovery, addresses, the default
  route and DNS servers from router announcements, ICMPv6, fragments and
  "packet too big". TCP and UDP are the same code for both: inside, every
  address has 128 bits, IPv4's as `::ffff:a.b.c.d`. AF_INET6 sockets take
  IPv4 clients too unless `IPV6_V6ONLY`; `/proc/net/tcp6`, `if_inet6`;
  `ip -6 addr` and `ip -6 route` show and change them
  (`userland/tests/inet6.c`). Not yet: DHCPv6, multicast groups, options
  as control messages (`IPV6_PKTINFO`, hop limits).

USB network cards are in section 14 with USB. Not yet: drivers for Realtek's
cards on PCI and for Wi-Fi.

## 13. Phase 7, as built

The demo: Ubuntu's unmodified weston 13 (DRM backend, pixman renderer)
runs on SegOS with kiosk and desktop shells; `weston-simple-shm` draws in
it; keyboard and mouse work through libinput. `cargo xtask test` checks
it on QEMU's screen (QMP screendumps): the client's picture, Esc
reaching the client, and the console back after weston exits.

- **DRM/KMS** (`drm.rs`), as Linux's simpledrm: `/dev/dri/card0` on the
  firmware framebuffer, one CRTC, primary plane, encoder and connector;
  dumb buffers mapped with `mmap`, ADDFB/ADDFB2, SETCRTC, PAGE_FLIP with
  events, DIRTYFB. The console steps aside while a program shows a
  picture. `userland/drm/drmtest.c` checks it pixel by pixel. **Atomic
  KMS**: `SET_CLIENT_CAP(ATOMIC)` is accepted, CRTC/connector/plane have
  `ACTIVE`, `MODE_ID`, `CRTC_ID`, `FB_ID` and the source/destination
  rectangle properties (with `DRM_MODE_PROP_ATOMIC`), blob properties can
  be created/read/destroyed, `OBJ_SETPROPERTY` stores values, and the
  `MODE_ATOMIC` ioctl validates a whole transaction (including TEST_ONLY)
  before applying it and queueing a flip event; legacy and atomic paths
  share one scanout state. `drmtest` checks the properties, a mode blob,
  TEST_ONLY, COMMIT and GETCRTC after the commit. **Hardware cursors**:
  a cursor plane with `CRTC_X`/`CRTC_Y` properties and the `MODE_CURSOR`
  and `MODE_CURSOR2` ioctls (with a hotspot); a 64x64 ARGB8888 image is
  alpha-blended onto the scanout in software (the firmware framebuffer
  has no hardware cursor), move and hide clear it, and the plane is
  cleared when its owner closes the device. `drmtest` checks the plane
  metadata and the set/move/hide ioctls; the QEMU session checks the red
  cursor appears over the green screen at the centre sample point and
  disappears after it is hidden.
- **Input** (`input.rs`): evdev `/dev/input/event0` (keyboard, Linux key
  codes) and `event1` (a new PS/2 mouse driver with wheel), the evdev
  ioctls, EVIOCGRAB; terminal KD/VT ioctls (graphics mode, keyboard off).
- **What weston, libudev and libinput needed**: `/sys` laid out as udev
  expects (class and dev links, `uevent`, `subsystem`), the udev database
  in `/run/udev/data`, tmpfs on `/run`, `memfd_create` with seals,
  `mremap` (grow, shrink, move; wl_shm pools), `flock`,
  record locks (`F_SETLK`, `F_OFD_SETLK`), `fallocate`,
  `O_PATH` on symbolic links, `statx` mount ids, SYSFS_MAGIC.

Intel's Broadwell graphics have a driver (item 18 below). Not yet: AMD's and
NVIDIA's cards, and Intel's other generations.

## 14. Next concrete steps (Phase 8: desktop applications)

The demo: Firefox and Chromium run on the Wayland desktop.

1. **GPU** (`drivers/virtio_gpu.rs` + `drm.rs`, 2D done): 2D scanout on
   virtio-gpu — the driver takes the device through the virtio 1.x PCI
   handshake, sets up the control and cursor queues, and turns a dumb
   buffer into a resource with its physical frames as backing
   (`RESOURCE_CREATE_2D`, `RESOURCE_ATTACH_BACKING`, `SET_SCANOUT`,
   `TRANSFER_TO_HOST_2D`, `RESOURCE_FLUSH`). Every command starts with the
   24-byte `virtio_gpu_ctrl_hdr`; QEMU silently drops a command with a
   shorter header, which is what kept the first version from ever getting
   an answer. `drm.rs` uses it as the present backend when the device
   exists, falling back to the firmware framebuffer otherwise; on a
   machine whose only display is virtio-gpu (OVMF then offers no linear
   framebuffer) `/dev/dri/card0` takes the GPU's mode. The DRM cursor
   plane goes to the device's cursor queue (`UPDATE_CURSOR`, `MOVE_CURSOR`)
   and the text console stays on screen as a resource while no DRM program
   shows a picture. `cargo xtask test` boots SegOS once with
   `-vga none -device virtio-gpu-pci`, checks drmtest's frame with a
   screendump and the cursor with QEMU's `virtio_gpu_update_cursor` trace.
   With a virtio-gpu that draws in 3D (`virtio-vga-gl`) the driver also
   speaks virgl: contexts, 3D resources, command submission and fences
   behind the DRM render node `/dev/dri/renderD128`, with dma-bufs, so
   Ubuntu's Mesa runs OpenGL ES 3.2 on the host's card. A second boot
   checks that an OpenGL program's drawing reaches the card. Not yet:
   real AMD/Intel GPUs.
2. **What browsers need**: seccomp-BPF, `inotify`, user, PID, network,
   mount, UTS and IPC namespaces, `/dev/shm` and System V shared memory,
   fontconfig, a D-Bus session bus, `chroot` and CLONE_FS (all done,
   below).

   *Done so far.* Firefox renders a page headless (a screenshot), and
   the shell session has a step that runs it on weston (it runs where
   Firefox can be downloaded). **User and PID namespaces**
   (`proc/ns.rs`): `clone` and `unshare` with CLONE_NEWUSER and
   CLONE_NEWPID; `/proc/<pid>/uid_map`, `gid_map` and `setgroups`, with
   Linux's rules for who may write what, from inside or from the parent;
   ids, file owners, `chown` and the setuid family as the namespace sees
   them (65534 when unmapped); `/proc/<pid>/ns/{user,pid,pid_for_children}`.
   A PID namespace numbers its processes and threads from 1; its init
   reaps its orphans, ignores default-action signals (but SIGKILL and
   SIGSTOP from above), and takes the namespace with it when it exits
   (then `fork` there is ENOMEM). getpid, getppid, gettid, wait,
   kill/tkill/tgkill, process groups and sessions, SIGCHLD and the
   `set_tid_address`/`CLONE_*SETTID` values are translated.
   `userland/tests/namespaces.c` prints the same on Linux, as root or
   not, and on SegOS. **Mount namespaces** (`proc/ns.rs`, `fs/mount.rs`):
   `clone` and `unshare` with CLONE_NEWNS give the caller a private copy
   of the mount table, so mounts and unmounts there do not affect other
   namespaces (CLONE_NEWNS with CLONE_FS or CLONE_THREAD is EINVAL, as on
   Linux); `/proc/<pid>/ns/mnt`, the caller's `/proc/mounts` and
   `/proc/<pid>/mounts` show the right table. `tests/namespaces` mounts a
   tmpfs in one namespace and checks it is invisible in the parent's.
   **UTS and IPC namespaces** (CLONE_NEWUTS, CLONE_NEWIPC): a new UTS
   namespace starts with its parent's names; `sethostname` and
   `setdomainname` change only it (`uname`, `/proc/sys/kernel/hostname`
   and `domainname`) and need privilege over the user namespace that owns
   it, as on Linux. A new IPC namespace has its own, empty set of
   System V objects; `/proc/<pid>/ns/{uts,ipc}` name them. **System V
   shared memory** (`ipc/shm.rs`, `syscall/ipc.rs`): `shmget` (keys,
   IPC_PRIVATE, IPC_CREAT/IPC_EXCL), `shmat` (anywhere or at an address,
   SHM_RND, SHM_REMAP, SHM_RDONLY), `shmdt` and `shmctl` (IPC_STAT,
   IPC_SET, IPC_RMID, IPC_INFO, SHM_INFO, SHM_STAT, SHM_LOCK). A
   segment is an unnamed tmpfs file mapped shared, so `fork` shares it;
   the attach count is counted from the live address spaces, so `fork`,
   `munmap` and exit change it as on Linux; IPC_RMID frees the key at
   once and the memory after the last detach. Ids are allocated as Linux
   6.x does (cyclic indexes, a sequence number that moves on when an
   index is reused); `/proc/sysvipc/shm` and `/proc/sys/kernel/shm*`
   are there. **System V semaphores** (`ipc/sem.rs`): `semget`,
   `semop` and `semtimedop` (all operations of a call happen at once or
   not at all, waiting for a value or for zero, IPC_NOWAIT, timeouts,
   EIDRM when the set goes away, EINTR on a signal), SEM_UNDO with undo
   lists that CLONE_SYSVSEM shares and exit or `unshare` applies, and
   `semctl` (GETVAL/SETVAL, GETALL/SETALL, GETPID, GETNCNT/GETZCNT,
   IPC_STAT/SET/RMID/INFO, SEM_STAT, SEM_INFO). **Message queues**
   (`ipc/msg.rs`): `msgget`, `msgsnd` (waiting while the queue is full),
   `msgrcv` (any type, one type, MSG_EXCEPT, the lowest type at or below,
   MSG_NOERROR, MSG_COPY) and `msgctl`. `/proc/sysvipc/{sem,msg}` and
   `/proc/sys/kernel/{sem,msgmax,msgmnb,msgmni}` are there.
   `userland/tests/sysvipc.c` prints the same on Linux, as root or not,
   and on SegOS. **`setns` and namespace files** (`fs/nsfs.rs`): the
   `/proc/<pid>/ns/*` links lead to files of their own (regular, 0444,
   on nsfs, inode number the namespace's), which `setns` joins with
   Linux's rules (privilege over the owner, a user namespace never one's
   own, a PID namespace only at or below one's own, a mount namespace
   moving the root and working directory to its root) and which answer
   NS_GET_USERNS, NS_GET_PARENT, NS_GET_NSTYPE and NS_GET_OWNER_UID.
   **Cgroup namespaces** (CLONE_NEWCGROUP): the namespace is rooted at
   the creator's cgroup, and `/proc/<pid>/cgroup` shows paths from
   there (see section 15). **`/proc` per PID namespace**: a
   proc mount shows the mounter's PID namespace: only its processes,
   numbered (directory names, `self`, `task/`, the ids in `stat` and
   `status`) as there, as `unshare -pf --mount-proc` expects.
   `tests/namespaces` covers all three. Namespaces belong to processes
   here, not threads. **Capabilities** (`proc/cred.rs`): every thread has
   Linux's five sets; `capget` and `capset` (versions 1 to 3, the subset
   rules), PR_CAPBSET_READ/DROP, PR_CAP_AMBIENT, keepcaps and securebits,
   the `Cap*` lines of `/proc/<pid>/status` and
   `/proc/sys/kernel/cap_last_cap`. A capability counts in one's own user
   namespace when it is effective, and below it always; entering a user
   namespace gives every capability, and execve recomputes the sets as
   for root (or keeps only the ambient set where uid 0 is not mapped).
   New namespaces, `setns`, `mount`, `chroot`, `sethostname`, SysV IPC
   overrides and seccomp filters without no_new_privs check them.
   `userland/tests/caps.c` prints the same on Linux and SegOS. **Real
   user and group ids** (`proc/cred.rs`, `fs/perm.rs`): every thread has
   real, effective, saved and file-system uids and gids and supplementary
   groups, which `fork` copies. The set*id family (`setuid`, `setreuid`,
   `setresuid`, `setfsuid` and the gid calls, `setgroups`) follows
   Linux's rules for who may become whom, and root's capabilities follow
   the uid changes (lost with uid 0, kept as permitted with keepcaps,
   effective ones back with `seteuid(0)`). `execve` of a set-user-ID or
   set-group-ID file changes the effective ids (not under no_new_privs
   or when the owner is not mapped), sets AT_SECURE and computes the
   capability sets as Linux's `cap_bprm_creds_from_file` does; the
   auxiliary vector has the real ids. Files and directories have owners
   (ext4 keeps them on disk; tmpfs, the initramfs and socket names in
   memory; `/proc/<pid>` is the process's); new files get the creator's
   fs uid and its fs gid, or a set-group-ID directory's group. Every
   lookup, open, exec, create, remove, rename, link, `chmod`, `chown`,
   `utimes` and `truncate` checks Linux's `generic_permission` (owner,
   group, others, CAP_DAC_OVERRIDE, CAP_DAC_READ_SEARCH, CAP_FOWNER over
   mapped owners), sticky directories and protected hardlinks; `chown`
   drops set-user-ID; `access` and `faccessat` (AT_EACCESS) use the real
   or effective ids. `kill` and friends reach only one's own processes
   without CAP_KILL. `/proc/<pid>/status` shows `Uid`, `Gid` and
   `Groups`. A user namespace has an owner: unprivileged, one maps only
   one's own uid and gid (`setgroups` denied first); with CAP_SETUID over
   the parent, any of its ids. `userland/tests/ids.c` (run as an ordinary
   user; as root it becomes nobody first) prints the same on Linux and
   SegOS, and `userland/idtest/idtest.c` (set-user-ID programs, keepcaps,
   sticky `/tmp`, signals between users, a privileged map; checked as
   root on Linux) runs in the shell session. **`/dev/shm`**, **fontconfig**
   and **D-Bus**: the shell session creates POSIX shared memory from
   Python, `fc-match` finds DejaVu Sans, and `dbus-run-session` starts
   Ubuntu's `dbus-daemon`, which answers `dbus-send`. **Network
   namespaces** (CLONE_NEWNET): AF_INET there reaches nothing
   (ENETUNREACH), abstract AF_UNIX names are the namespace's own.
   **`chroot`** and **CLONE_FS** (root, working directory and umask
   shared), and `/proc/<pid>/fdinfo`, whose lookups fail with ESRCH once
   the process is gone: Chromium's way to chroot its sandbox into an
   empty directory, which `tests/namespaces` repeats. **fanotify**
   (`fs/event.rs`, `syscall/event.rs`): `fanotify_init` (CAP_SYS_ADMIN)
   and `fanotify_mark` (ADD/REMOVE/FLUSH, DONT_FOLLOW, ONLYDIR and
   ignored masks; an add adds to a mark's mask). File-system events reuse
   inotify's mask bits; reads return `struct fanotify_event_metadata`
   with a descriptor for the file (opened with `event_f_flags` in the
   reader; its use reports nothing) and the acting process's pid.
   CONTENT and PRE_CONTENT groups get **permission events**:
   FAN_OPEN_PERM, FAN_ACCESS_PERM and FAN_OPEN_EXEC_PERM make the opener,
   reader or execve wait for a `struct fanotify_response`, and FAN_DENY
   fails it with EPERM; requests nobody answered are allowed when the
   group goes away. Kernel tests cover marks, the event layout,
   child/ignored masks and responses; `userland/fanotify/fantest.c`
   (checked as root on Linux; it needs CAP_SYS_ADMIN, so it is not a
   conformance test) runs in the shell session. **`io_uring` subset**
   (`syscall/uring.rs`): `io_uring_setup` (sizes rounded to powers of
   two, CQSIZE and CLAMP; the rings and the SQE array are mapped at
   Linux's offsets, one region for both rings), `io_uring_enter`
   (GETEVENTS waits for completions) and `io_uring_register` (PROBE).
   Each submitted entry runs synchronously when it is consumed: NOP,
   READ/WRITE and READV/WRITEV (at an offset or at the file position),
   FSYNC, OPENAT, CLOSE, STATX, FADVISE, MADVISE, RENAMEAT, UNLINKAT,
   MKDIRAT, SYMLINKAT and LINKAT, the file operations libuv sends.
   Errors come back in the completion, IOSQE_IO_LINK chains are
   cancelled after a failure (ECANCELED), IOSQE_CQE_SKIP_SUCCESS is
   honoured, completions that do not fit wait in an overflow list
   (FEAT_NODROP), and the descriptor polls readable while completions
   wait. `tests/uring` checks all of it against Linux. **Landlock**
   (`proc/landlock.rs`, ABI 3): `landlock_create_ruleset`,
   `landlock_add_rule` (path-beneath rules for directories and files) and
   `landlock_restrict_self` (no_new_privs or CAP_SYS_ADMIN); a thread's
   domain stacks up to 16 layers, is inherited and survives `execve`, and
   every open, create, remove, rename, link, symlink, `truncate`,
   `execve` and socket bind is checked against it (EACCES, or EXDEV
   without REFER). `tests/landlock` checks it against Linux. Also for
   Arch: `mlock` and friends; paths (`getcwd`, `/proc` links) start at the
   caller's root inside a `chroot`; Unix sockets bind on ext4 (a socket
   inode on disk). **Arch Linux** (`xtask/src/arch.rs`): a second disk
   with Arch's pinned bootstrap root, a mirror and an AUR on the build
   machine; the shell session `chroot`s into it and runs `pacman-key
   --init`/`--populate`, `pacman -Syu base-devel git` (downloads in
   pacman's Landlock sandbox as user `alpm`, signatures checked),
   `makepkg -si` of `yay-bin` as an ordinary user with `sudo`, and
   `yay -S` of a package compiled from source. **Sandboxes** as bubblewrap
   builds them (GTK loads pictures in one): each mount knows the mount it
   sits in (`fs/mount.rs`), hence `/proc/<pid>/mountinfo`, `pivot_root` and
   lazy unmounts; single files mounted, binds read-only on their own,
   `mount_setattr` (only "read-only" is enforced; nosuid, nodev and noexec
   are accepted and mean nothing) and `openat2` with its limits.
3. **Sound** (done): AC97 for older PCs and VirtualBox
   (`drivers/ac97.rs`) and an Intel HD Audio driver (`drivers/hda.rs`:
   CORB/RIRB, codecs set up for playback, the best microphone or line
   input connected to an ADC, one stream each way with an interrupt per
   5.3 ms) behind Linux's ALSA interface (`sound.rs`: `controlC0`,
   `pcmC0D0p`, `pcmC0D0c`; read/write and mapped transfers, mapped status
   and control, pause, rewind, drain, poll). Eight programs can play and
   eight record at once: SegOS mixes them itself, as sound cards that mix
   in hardware do, so libasound's dmix is not needed. Volume and mute of
   playback and capture are mixer controls with a dB scale and change
   events (`amixer`). QEMU records the card's output and gives it a tone
   as input; `cargo xtask test` measures one program's tone, two
   programs' at once, and what `arecord` hears. Not yet: other rates
   and formats than 48 kHz S16_LE stereo in the kernel (libasound
   converts), HDMI sound chosen by hand, headphone detection; only
   tried in QEMU.
4. **USB** (`drivers/xhci.rs`, done): the xHCI controller is taken from
   the firmware, reset, and given a device context array, scratchpads, a
   command ring and an event ring; connected root ports are reset, their
   devices addressed and descriptors read, and HID boot interfaces get
   their interrupt-IN endpoints configured. A polling thread handles the
   reports: keyboard usages become set-1 scan codes for the PS/2 path
   (evdev and the console), mouse motion goes to the evdev mouse.
   Other pointers are read by their report descriptors (`drivers/hid.rs`):
   the USB tablet that virtual machine managers give for a mouse is
   `/dev/input/event2`, with absolute positions.
   **Hubs**: a hub's ports are powered and reset, and the devices behind
   them addressed with a route string (and a transaction translator for
   low- and full-speed devices behind a high-speed hub). **Mass storage**
   (`drivers/usb_storage.rs`): Bulk-Only Transport with SCSI INQUIRY,
   TEST UNIT READY, READ CAPACITY(10), MODE SENSE(6), READ(10),
   WRITE(10) and SYNCHRONIZE CACHE(10); a stall is cleared on both
   sides. The disk becomes `/dev/sdX` (major 8) with its partitions.
   The QEMU test machine has no i8042 (as on most new PCs) and types a
   shell command on the USB keyboard and moves the USB mouse through
   QMP; a USB stick behind a USB hub is read and written from the shell.
   **Coming and going**: every controller has a thread that looks at its
   ports and its hubs' twice a second; a device that is pulled out gives
   its slot back, releases its keys, and its disk or network card goes.
   All of a device's HID interfaces are used (a wireless receiver is a
   keyboard and a mouse). At the start the kernel waits up to 10 s for
   the disk it was started from.
   **Network cards** (`drivers/usb_net.rs`): CDC-ECM, CDC-NCM and RNDIS,
   for USB Ethernet adapters and phones' USB tethering. The tests download
   through a card with RNDIS and pull one out, and get an address through
   one with ECM; NCM is
   only tested without a device, as QEMU has none.
 5. **dma-buf** (`drm.rs`, done): DRM PRIME exports a dumb buffer as an
    anonymous fd (`PRIME_HANDLE_TO_FD`) whose mmap aliases the same pages,
    and imports it back as a new GEM handle (`PRIME_FD_TO_HANDLE`). The fd
    accepts `DMA_BUF_IOCTL_SYNC` as a no-op on coherent x86. This is the
    buffer-sharing path Wayland compositors and GPU drivers use.
6. **The SegOS desktop** (`userland/segdesk`, in progress): SegOS's own
   desktop in Rust, laid out like Plasma but lighter. One small,
   statically linked process (`segdesk`) is the Wayland compositor, the
   window manager and the shell. It drives the screen through legacy
   KMS (dumb buffers, DIRTYFB, the hardware cursor) and grabs the evdev
   devices. It serves `wl_compositor`, `wl_shm`, `wl_seat` (an xkb
   keymap in a memfd), `wl_output`, `xdg_wm_base` (toplevels and
   popups), `wl_subcompositor`, `wl_data_device_manager` and
   `zxdg_decoration_manager_v1`. It draws server-side title bars
   (close, maximise, minimise), a bottom panel with a launcher button,
   task buttons and a clock, and a launcher menu (`/etc/segdesk/apps`;
   the logo key, Esc, arrows, Enter). Alt+Tab, Alt+F4 and
   Ctrl+Alt+Backspace work. Its TrueType rasterizer draws DejaVu fonts.
   **segterm**, the terminal, is the same program under another name: a
   Wayland client around a **pseudo-terminal**, with an xterm-compatible
   screen (`term.rs`: cursor movement, erasing, insert and delete,
   scroll regions, 16/256/true colour, the alternate screen, DEC line
   drawing, status replies, window titles, 2000 lines of scrollback on
   the wheel and Shift+PageUp). **Pseudo-terminals** (`pty.rs`, `tty.rs`):
   `/dev/ptmx` and `/dev/pts/N` (also mountable as devpts). The slave has
   the console's line discipline, with OPOST/ONLCR applied to what the
   master reads. The master supports TIOCGPTN, TIOCSPTLCK and
   TIOCGPTLCK, and the slave is locked until `unlockpt`. Closing the
   master hangs the slave up (SIGHUP; reads return 0, writes EIO), and
   the master reads EIO once every slave is closed. Each process has its
   own controlling terminal, so `/dev/tty` reaches the right pty.
   `TIOCGPTPEER` opens the slave from the master (with its open flags
   and `O_CLOEXEC`), still refusing it until `unlockpt`, as on Linux.
   `userland/tests/pty.c` checks all of this against Linux.

   Its programs are the same binary under other names, drawn with one
   small toolkit (`ui.rs`): `segfiles` (folders, a trash), `segedit`
   (undo, find), `segview` (PNG, JPEG, BMP, PPM), `segcalc`,
   `segmonitor` (programs, processor, memory, network) and `segsettings`
   (look, sound, network, users, power, time zone, about). Copy and paste
   work between them, segterm and every Wayland program (`wl_data_device`);
   programs that draw with OpenGL hand their pictures over as dma-bufs
   (`zwp_linux_dmabuf_v1`). Windows are resized at their edges and tiled
   with Super and the arrow keys; Print takes a screenshot. The launcher
   finds a program by what is typed.

## 15. Phase 9, as begun

1. **ptrace** (`proc/ptrace.rs`, done): TRACEME, ATTACH, SEIZE,
   INTERRUPT, LISTEN, KILL, PEEK/POKE of text, data and the user area,
   GET/SETREGS, GET/SETFPREGS, GET/SETREGSET (NT_PRSTATUS, NT_PRFPREG),
   SETOPTIONS (TRACESYSGOOD, TRACEFORK/VFORK/CLONE/EXEC/VFORKDONE/EXIT,
   EXITKILL), GETEVENTMSG, GET/SETSIGINFO, GET/SETSIGMASK,
   GET_SYSCALL_INFO, CONT, SYSCALL, SINGLESTEP and DETACH. Signal-
   delivery, group, syscall-entry and -exit and event stops follow
   Linux, a tracer's `wait` reports its tracees, `/proc/<pid>/status`
   shows TracerPid, and the tracer's exit detaches them.
   `userland/tests/ptrace.c` checks 78 behaviours against Linux, and the
   shell session runs Ubuntu's `strace` on SegOS. Cross-process memory
   (`process_vm_readv`/`writev`, with the ptrace permission check) and
   process descriptors (`pidfd_open`, `pidfd_send_signal`, pollable for
   exit, `waitid(P_PIDFD)`) are in too; `tests/process` covers them.
2. **cgroup v2** (`fs/cgroup.rs`, done as a subset): the unified
   hierarchy at `/sys/fs/cgroup` (also mountable as `cgroup2`), with
   cgroup.procs, cgroup.threads, cgroup.events, cgroup.type,
   cgroup.controllers, cgroup.subtree_control, cgroup.stat and the
   descendant limits; Linux's rules (no rmdir of a busy cgroup, no
   internal processes once controllers are handed down). The pids
   controller is enforced (`pids.max`, `pids.events`), and so are
   `cpu.max` (throttled when returning to user mode, counted in
   `cpu.stat`), `memory.max` (the largest process is killed, or all with
   `memory.oom.group`), `memory.high` and `cgroup.freeze`. `cgtest`
   checks this as root. Not yet: `cpu.weight` is kept but the scheduler
   shares evenly; tmpfs files and the page cache are not counted as a
   cgroup's memory.
3. **What games ask of the kernel** (`proc/futex.rs`, `task/sched.rs`,
   `gaming.rs`, done): `futex_waitv` (Proton's fsync); scheduling
   classes that the scheduler honours: SCHED_FIFO/SCHED_RR threads run
   first, the highest priority first, with at most 19 real-time picks in
   a row while others wait (Linux's 95%), SCHED_IDLE threads only when
   nothing else is ready; gaming mode (`/proc/sys/kernel/segos_gaming`,
   `segos-gamemode`) switches every CPU's timer between 100 and 1000 Hz
   at run time. `userland/tests/gaming.c` checks futex_waitv and the
   classes against Linux.
4. **Not yet**: Wine/Proton, Steam, and drivers for real AMD and Intel
   GPUs.

## 16. Phase 10, as begun

1. **The install disc** (`xtask/src/iso.rs`, done): `cargo xtask iso`
   writes `target/segos.iso`, an ISO 9660 volume with an El Torito boot
   catalog (platform EFI, no emulation) pointing at the EFI system
   partition's FAT image, and in its system area a protective MBR and
   GPT whose partitions are that image and the live root (ext4), so the
   one file boots as a CD/DVD and as a USB stick. The live root is the
   root disk's tree with `/etc/segos-live`.
2. **CD/DVD drives** (`drivers/ata.rs`, `ahci.rs` and `ide.rs`, done):
   ATAPI devices on AHCI ports and IDE channels become read-only `sr0`, `sr1`, … (SCSI READ CAPACITY and READ(10)
   in PACKET commands, retried through the unit attention after reset),
   their 2048-byte blocks shown as 512-byte sectors so the disc's GPT
   reads as on a disk.
3. **The installer** (`userland/segdesk/src/installer.rs`, done):
   `seginstall`, a Wayland client in segdesk that /init starts on the
   live disc. Pages: welcome, disk (from `/proc/partitions`, not the
   disc), your name and password and the computer's name, gaming mode, appearance (the
   desktop theme), summary, progress,
   finish (restart). It goes on a whole disk (a new GPT), or into the
   largest free space of a disk that has something, whose partitions keep
   their place and contents (`segdesk/src/disk.rs`). The work: an EFI
   system partition of its own and a root partition, both of the disc's
   partitions copied, the partition table written only after that, BLKRRPART, the ext4 grown to fill its partition (e2fsprogs'
   resize2fs), the new root mounted and set up (hostname, hosts, a
   user with a home, the desktop at start, gaming mode, no installer).
   `seginstall --auto DISK` does the same without asking, and `cargo xtask
   test-install` runs that from the disc in QEMU, has Linux's e2fsck check
   the result and boots it; then it installs next to a stand-in for
   Windows and compares every byte of the other partitions. SegOS puts
   itself first in the firmware's list of systems
   (`kernel/src/fs/efivars.rs`: `/sys/firmware/efi/efivars`), and segboot
   asks which system to start if there are others in it; it starts them
   through the firmware (BootNext and a reset), so that BitLocker sees a
   normal start. The kernel
   gained BLKGETSIZE64, BLKSSZGET, BLKRRPART and BLKFLSBUF on block
   devices, and `/proc/partitions`.
4. **Desktop themes** (`userland/segdesk/src/theme.rs`, `look.rs`, done):
   segdesk draws in the theme kept in `/etc/segdesk/theme` (or the user's
   own choice, `~/.config/segdesk/theme`) and redraws
   when it changes (`segos-theme NAME`, the launcher's Theme button, the
   installer's Appearance page). The default, Pixel, is pixel art: the
   Sweetie 16 palette, a procedurally drawn sunset scene at a quarter of
   the screen's resolution scaled up by whole pixels with ordered
   dithering, bevelled frames, hard shadows, a pixel pointer, and the
   kernel console's 8x16 font (shared with `kernel/src/font.rs`). The
   others (SegOS, Ubuntu, Fedora, Mint, Arch, Debian) are smooth, in those
   desktops' colours. segterm uses the pixel font in the pixel theme.
5. **Accounts** (`userland/segauth`, done): an installed SegOS asks who you
   are, on the console and on the desktop's login screen, and programs run
   as you, not as root. `segauth` is one set-user-ID program that is
   `login`, `su`, `sudo`, `passwd`, `adduser` and `deluser`, on the usual
   files (`/etc/passwd`, `/etc/shadow` with SHA-512 crypt hashes,
   `/etc/group`); members of `wheel`, such as the user the installer
   makes, may use `sudo`, and root's own account is locked. The display
   manager is `segdesk --greeter`: root's, it shows the login screen, runs
   the desktop as whoever logs in, and hands it the keyboard and mouse as
   open files that it takes back at log-out (EVIOCREVOKE), so nothing left
   running reads the next user's keys. Super+L locks the desktop. The live
   disc stays root's, without a password.
6. **Power** (`kernel/src/power.rs`, `cpufreq.rs`, `hal/idle.rs`, done):
   suspend is Linux's "s2idle" (`mem` or `freeze` in `/sys/power/state`):
   programs stop where they would return to user mode, the screen goes
   dark, the monotonic clock stands still (CLOCK_BOOTTIME goes on), and
   the CPUs sleep, one waking ten times a second to look at the keyboard,
   until a key, a mouse button, the power button or the alarm
   (`/sys/class/rtc/rtc0/wakealarm`). The desktop suspends from its
   launcher, its login screen and the power button, and locks first.
   Idle CPUs use the deep states MWAIT reaches where the timer keeps
   running in them. CPUs that choose their own frequency (Intel's HWP,
   AMD's CPPC) are told how through
   `/sys/devices/system/cpu/cpu*/cpufreq` (governors `performance` and
   `powersave`, limits); gaming mode asks for full speed. QEMU has neither
   MWAIT states nor these frequency registers, so that part is checked
   only as far as the register values go, not on a real CPU. Not there:
   ACPI's S3, after which a PC's screen stays black without a driver for
   its GPU, and frequency control on CPUs older than HWP and CPPC.
7. **Updates** (`userland/segupdate`, done): `sudo segos-update`, or
   "Update SegOS" in the launcher. A release is a list of every file with
   its SHA-512, an Ed25519 signature of that list, and a pack of the
   files, each compressed by itself; an installed system downloads (over
   HTTPS, with curl) only the parts of the pack it needs. The list must be
   signed with the key whose public half the system was built with, and be
   newer than what is installed. Nothing changes until everything is
   downloaded and checked; then files are renamed into place, the kernel
   last, and if the power goes the next start finishes the job
   (`test-install` cuts it there). Files in `/etc`, `/root` and `/var`
   that were changed on this computer stay, and the new one is put next to
   them as `NAME.new`; `/home` is never touched. `cargo xtask key FILE`
   makes the secret key and `cargo xtask release` the release. Not there:
   going back to the version before.
8. **Windows programs** (`userland/segdesk/src/win`, done for ordinary
   ones): `segwin` loads a 64-bit `.exe` into an ordinary SegOS process
   and gives it the functions of Windows' libraries, written here in Rust
   (kernel32, user32, gdi32, comctl32, comdlg32, advapi32, shell32,
   ws2_32, the C runtime and parts of others; no Wine). The program's own
   code runs directly on the processor. Its windows are Wayland windows
   like any other program's, `C:\` is the root of the file system, and the
   registry is a file in the home folder. The kernel starts an `.exe` by
   its name as it starts a script, and the Files window opens it.
   Structured and C++ exceptions, threads, child programs, menus, dialogs
   and the common controls work: Notepad++, gVim and 7-Zip's file manager
   were tried. Not there: Direct3D and OpenGL, sound, COM servers (OLE,
   shell extensions), GDI+, .NET, 32-bit programs, printing, and drivers,
   so games with 3D graphics, Office or Photoshop do not run.
9. **Light** (done): a program's file is mapped, not read: its pages come
   from the page cache as they are first used, and every process running
   it shares them (so the file may not be written while it runs:
   `ETXTBSY`). With 1280x800 the desktop takes 41 MB of memory with the
   kernel and the network, 51 MB with Files open; 15 MB without a desktop.
   The desktop compares each new picture of a window with the last one
   and draws only what differs, and only those rows go to the screen
   (`DIRTYFB` with rectangles).
10. **Secure Boot** (`xtask/src/secureboot.rs`, `sign/`; done with a key
    of one's own): the bootloader has an Authenticode signature for the
    firmware and checks an Ed25519 signature at the end of the kernel and
    of the initramfs. `cargo xtask test-secure-boot` boots them on OVMF
    with Secure Boot on, and sees each refused when a bit of it changed.
    The root file system is not checked at start-up.
11. **Artix Linux's packages** (`xtask/src/artix.rs`,
    `userland/segauth/src/artix.rs`, done): `/artix` on the disc holds a
    small Artix that its own pacman installed at build time, signatures
    checked. The set-user-ID program `segauth` runs `pacman` and what it
    installs in there, as the caller, with SegOS's /home, /tmp, /dev, /run
    and others mounted in it; links in `/usr/local/artix/bin` and lines in
    the launcher follow each run of pacman. `cargo xtask test-install`
    installs, runs and removes packages on the live disc and on the
    installed system.
12. **X11 programs** (`userland/segdesk/src/x`, done for ordinary ones):
    an X11 server that is a Wayland client of the desktop, a process of its
    own (`segdesk --segx`) that starts when the first X11 program connects.
    Core drawing, RENDER, SHM, XKB, input, the clipboard, GLX for Mesa's
    drawing on the processor, and DRI3 with Present for the graphics card's.
    Pictures come out of the card's memory by a process that has the card
    copy them (`segdesk --copier`, `copier.rs`), unless the processor was
    seen to read the same there and as fast.
13. **Mounts belong to places** (done): a lookup knows the mount it is in
    (`fs::Place`), as do an open file, the working and the root directory.
    What is mounted on a directory is seen where it was mounted, not where
    a bind mount shows the same directory again; `--rbind` copies the
    mounts inside. Containers build their root this way.
14. **Batteries** (`aml/`, `kernel/src/battery.rs`; done, tried with a
    battery of the test machine's only): the firmware's AML is run by an
    interpreter of our own, checked against ACPICA's, for
    `/sys/class/power_supply` and the panel. `_INI` methods are not run, and
    nobody listens to `Notify`: the charge is read every ten seconds.
15. **Opening anything** (`userland/segdesk/src/open/`, done): `segopen` and
    the Files window go by a file's content; foreign packages are repacked,
    and what they need is found through pacman's lists of files.
16. **Wi-Fi** (`wifi/`; the part all cards share is done, no card's driver
    yet): scanning, open and WPA2 networks, CCMP, group keys. Checked
    against the standards' examples and an access point made for the test. A
    driver implements `Radio`: tune, send, receive.
17. **Any processor, any device** (done, tried on QEMU's): the kernel keeps
    each thread's registers with XSAVE, sized by what CPUID says, so AVX and
    AVX-512 work, in signal frames and for debuggers too (`hal/fpu.rs`);
    `/proc/cpuinfo` and `/sys/devices/system/cpu` say what the processor is
    (`cpuinfo.rs`); segboot reads the one microcode update for it from the
    boot partition and every CPU loads it (`microcode/`, `hal/microcode.rs`;
    not in a virtual machine). Every PCI device is in `/sys/bus/pci`
    with its driver, and USB devices are in `/proc/bus/usb/devices`, for
    programs and for `segos-hardware`, whose names come from `pci.ids` and
    `usb.ids`. Without a serial port nothing waits for one:
    `cargo xtask test-install` starts the disc on such a machine, as
    VirtualBox makes them, and looks at its screen.
18. **Intel graphics** (`intelgpu/`, `drivers/i915.rs`, `drm/intel.rs`;
    done, tried on a model only): Broadwell (generation 8). Mesa's `iris`
    sees Linux's i915 interface: buffers, a 48-bit address space for each
    program, contexts, `execbuffer2` with fences and syncobjs. The driver
    runs batches through the chip's execlists, one at a time, and resets the
    engine when one hangs. The screen stays the firmware's: what programs
    draw is copied to it. `intelgpu/src/model.rs` is the chip in software:
    it walks the page tables, follows the commands and says what a real one
    would refuse, but draws nothing; `XTASK_ONLY=intel cargo xtask test`
    runs Mesa on it. The firmware variable `SegosGraphics` remembers whether
    the PC stopped while the driver was new, so that it starts without.
    Next: a real PC; direct scan-out; generation 9.
