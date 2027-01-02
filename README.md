# SegOS

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/plasma-dark.png">
  <img src="docs/images/plasma-light.png" alt="SegOS: one light Linux, made to play, talk and work. KDE Plasma in its pixel-art look.">
</picture>

A light Linux system: **KDE's windows** with a **taskbar and tools of its own
in Rust**, in a pixel-art look, on the Linux zen kernel, dinit and the packages
of [Artix Linux](https://artixlinux.org).

[Website](https://seglinux.vercel.app) ·
[Download the ISO](https://github.com/SegMind25/SegOS/releases) (the newest
`linux-v` release) · [Roadmap](https://seglinux.vercel.app/roadmap)

- **SegOS Light**, the desktop it starts with: KDE's windows with a taskbar of
  our own in Rust (`userland/segdesk/src/bar`), for about 200 MB less memory
  than Plasma.
- **KDE Plasma, made light**, to choose on the login screen: no blur, splash
  screen or file indexer; seven looks, light and dark.
- **Its own tools in Rust** (`userland/segdesk`): login screen, installer,
  what starts sound and the microphone, *SegOS Settings*, and light programs
  in place of KDE's (files, text editor, image viewer, archives, calculator,
  system monitor, terminal). No third-party crates.
- **SegOS Files**, its own file manager in Rust
  (`userland/segdesk/src/files`), opens folders by default: tabs, two folders
  beside each other, previews, search, disks, undo, for about 14 MB of memory.
  Dolphin can be chosen in *SegOS Settings*.
- **Copy and paste** everywhere with Ctrl+C and Ctrl+V (in the terminal
  Ctrl+Shift+C and Ctrl+Shift+V); what is selected is also pasted with the
  middle button.
- **Linux's drivers and programs**: `pacman`, Steam, Firefox, and
  `segos-get` for Artix and the AUR.
- **`fastfetch`** in the terminal shows the computer beside SegOS's logo.
- **One update** for all of it: `segos-update`, or the button.
- **Other desktops** from SegOS Settings: COSMIC (written in Rust), Hyprland,
  niri, Xfce, LXQt, GNOME, Sway.

SegOS is young. It is tested in virtual machines and has run on few real PCs.

```bash
cargo xtask linux-iso     # target/segos-linux.iso (as root, or with sudo)
cargo xtask test-linux    # that, and start it, install from it in QEMU
cargo xtask bench --release   # how fast it is, and SegOS with its own kernel
cargo xtask key FILE      # once: the secret key that updates are signed with
SEGOS_UPDATE_KEY=FILE cargo xtask linux-update   # target/linux-update
```

The workflow "Linux edition" does the same and releases it. It signs with the
repository's secret `SEGOS_UPDATE_KEY`, which holds what is in FILE; without
it, installed systems get Artix's updates but not SegOS's own.

## The Rust kernel

The repository also holds an operating system without Linux: SegOS's own
kernel, bootloader and Windows layer, with a desktop of its own in Rust
(`segos.iso`).
The rest of this file is about that one. It has no drivers for Wi-Fi nor for
AMD's and NVIDIA's graphics cards.

## How SegOS works

### The idea: speak Linux, run everything

Firefox, LibreOffice, Blender and thousands of others are already built as
Linux programs. Nobody will rewrite them for a new OS, so SegOS does the opposite:
its kernel answers the **same system calls as Linux** (same numbers, same
data structures, same error codes) and provides the same `/proc`, `/sys` and
`/dev` files. A program cannot tell it is not on Linux, so it runs
unmodified.

### Try it in VirtualBox

Make a machine of type *Other Linux (64-bit)* with 4 GB of memory and
2 processors or more, turn **EFI** on in *Settings, System* and leave
**Secure Boot** off, and put `segos.iso` in its CD-ROM drive.

### What is in this computer

```bash
segos-hardware
```

names the processor, memory, screen, graphics card, drives, what is plugged
into USB and the battery, and says what has a driver (`--all`: the insides
too). Settings
and the installer have a page with the same. A graphics card without a
driver still shows the picture, set up by the firmware; 3D graphics are
then drawn by the processor.

### Install programs with pacman

The disc has Artix Linux's `pacman`. In the Terminal:

```bash
sudo pacman -S htop
```

```bash
htop
```

The first time it makes this computer's keyring and fetches the list of
packages; every package's signature is checked. `sudo pacman -Syu` updates
them, `pacman -Ss WORD` looks for some, `sudo pacman -Rs NAME` removes one.
Programs for the terminal such as `htop`, `git`, `python` and `nano` work.
Programs with windows appear in the launcher: `mousepad`,
`gnome-calculator`, `featherpad` and `foot` (GTK 3, GTK 4, Qt 6 and plain
Wayland) were tried. X11 programs open in windows next to them: SegOS has an
X11 server of its own, also in Rust (`userland/segdesk/src/x`), which starts
when the first of them does. `xterm` and `glxgears` were tried.

Artix's files are in `/artix`, apart from SegOS's own, so neither can break
the other. An installed program runs with `/artix` as its root directory
and SegOS's `/home`, `/tmp`, `/dev`, `/proc`, `/sys`, `/run` and `/mnt` in
it, as the user who starts it: it sees your files, but its `/etc` and `/usr`
are Artix's. `artix` alone opens a shell in there. Background services
(daemons started at boot) are not set up. On the live disc,
what you install is in memory (have 2 GB or more) and gone when the computer
goes off.

### Opening any app: `.deb`, `.rpm`, AppImage, `.exe`

Double-click the file, or in the Terminal:

```bash
segopen FILE
```

SegOS looks at what the file is, not at its name. Programs of Linux and
Windows and AppImages start; documents open with an installed program that
says it can; a `.deb` or `.rpm` is turned into a package of pacman's and
installed. What it needs is worked out from the libraries its programs load,
and comes from Artix. Debian's `galculator` was tried; an `.rpm` and a real
AppImage were not yet. The scripts in such packages are not run, so programs
that set up services with them may miss something. For what cannot run (32-bit
Windows programs, .NET, MSI) it says why.

An AppImage unpacks itself each time it starts, as SegOS has no FUSE.

### The AUR

As on Arch, with Artix's tools:

```bash
sudo pacman -S binutils fakeroot make gcc git
```

`artix` opens a shell in which `makepkg -si` builds a package, run as
yourself. Files in `/home` are seen from there.

### Steam

```bash
sudo pacman -S steam vulkan-swrast lib32-vulkan-swrast lib32-libxrandr
```

`steam` then fetches its client (0.5 GB) and opens its sign-in window. That
far it was tried; signing in and games were not. SegOS draws on the processor, so
expect only simple games to be fast enough.

### Discord

Open its `.deb`. It ran up to the sign-in window; nobody has signed in yet.
Voice needs a sound server too:

```bash
sudo pacman -S pulseaudio
```

### Windows programs

`segwin` does for Windows programs what the C library does for Linux ones.
It loads the `.exe` into an ordinary SegOS process, where its code runs
directly on the processor, and gives it the functions of Windows'
libraries (files, threads, windows, menus, dialogs, drawing, the registry,
sockets, the C runtime), written in Rust in
[`userland/segdesk/src/win`](userland/segdesk/src/win). Its windows are
Wayland windows like any other program's. Open an `.exe` from Files, or
start it from the terminal by its name:

```bash
./program.exe
```

```mermaid
flowchart TB
    apps["<b>Unmodified Linux apps</b><br/>bash · Firefox · LibreOffice · segwin"]
    libc["<b>glibc / musl</b><br/>the normal C libraries, unmodified"]
    abi{{"Linux system call interface"}}
    kernel["<b>segkernel</b>, Rust, written from scratch<br/>processes · memory · files · network · drivers"]
    hal["<b>hardware layer</b><br/>CPU tables · interrupts · APIC · paging<br/>the only place for low-level unsafe code"]
    hw[("PC hardware")]
    boot["<b>segboot</b>, our UEFI bootloader"]

    apps --> libc --> abi --> kernel --> hal --> hw
    boot -. loads .-> kernel
    style abi fill:#fff3e0,stroke:#e8590c,color:#000
    style kernel fill:#e7f5ff,stroke:#1c7ed6,color:#000
    style boot fill:#e7f5ff,stroke:#1c7ed6,color:#000
```

### What happens when it boots

```mermaid
flowchart LR
    A["Power on<br/>UEFI firmware"] --> B["segboot loads<br/>the kernel,<br/>builds page tables"]
    B --> C["CPU setup<br/>serial log<br/>GDT · TSS · IDT"]
    C --> D["Memory<br/>frames · paging<br/>heap"]
    D --> E["Screen console<br/>APIC timer"]
    E --> F["All CPUs start<br/>scheduler runs"]
    F --> G["initramfs<br/>unpacked to tmpfs"]
    G --> H["/init: a shell script,<br/>BusyBox sh"]
```

segboot is a UEFI application (`EFI/BOOT/BOOTX64.EFI` on the disk). It
reads `\boot\segkernel` from the same partition, copies its ELF segments
into memory, builds the kernel's first page tables, picks a framebuffer,
finds the ACPI tables, exits the firmware's boot services and jumps to the
kernel with a [`BootInfo`](bootinfo/src/lib.rs) describing the machine.
The kernel then starts the other CPUs itself, from the ACPI processor list.

Every step logs to the serial port, so if something fails early you still
see how far it got. A crash prints the faulting address, all registers and
a backtrace.

### How it runs many threads at once

Every CPU that has work has a timer that fires 100 times a second. (One with
nothing to do sleeps; it is called when there is new work, or when a sleep
that began on it ends.) Each tick, the
scheduler may take the CPU from the running thread and give it to the next
one waiting in line. This is preemption: a thread that never stops cannot
freeze the system.

```mermaid
sequenceDiagram
    participant T as APIC timer
    participant CPU as CPU 2
    participant S as Scheduler
    participant Q as Run queue
    CPU->>CPU: running thread A
    T->>CPU: tick (every 10 ms)
    CPU->>S: interrupt: schedule()
    S->>Q: put A at the back
    Q-->>S: B is next
    S->>CPU: save A's registers, load B's
    CPU->>CPU: running thread B
    Note over S,Q: Threads that wait (for a lock, or another<br/>thread to finish) sleep in a wait queue<br/>and use no CPU until they are woken.
```

### How a Linux program runs

`/init` is an ordinary static Linux executable. The kernel reads its ELF
headers, creates an address space, maps its segments, and builds the stack
exactly as Linux does (`argc`, `argv`, `envp`, the auxiliary vector), then
drops to ring 3 at its entry point. From there the C library talks to the
kernel only through the `syscall` instruction:

```mermaid
sequenceDiagram
    participant P as hello (musl, unmodified)
    participant E as syscall entry
    participant D as dispatcher
    participant F as files / memory
    P->>E: syscall: rax = 20 (writev), rdi = 1, ...
    E->>E: swapgs, switch to the thread's kernel stack, save registers
    E->>D: Linux number 20
    D->>F: fd 1 → /dev/console, copy the buffers in
    F-->>D: 14 bytes written
    D-->>E: rax = 14 (or -errno)
    E-->>P: iretq back to ring 3
```

Memory is mapped lazily: the program's regions (code, data, heap, stack,
`mmap`) are recorded, and the first touch of a page faults and gets a
zeroed frame. A touch outside every region is SIGSEGV, as on Linux: the
program's handler runs if it has one, otherwise it dies and the kernel
carries on. Unknown system calls return `ENOSYS` and are logged once,
which is the to-do list for what comes next.

### How the shell runs `ls | grep | wc`

```mermaid
sequenceDiagram
    participant S as sh (BusyBox)
    participant K as kernel
    participant L as ls
    participant G as grep, wc
    S->>K: pipe2 ×2, then fork ×3
    Note over K: fork copies nothing: every page is shared<br/>read-only, and copied on the first write
    K-->>L: child: dup2 pipe → stdout, runs ls
    K-->>G: children: execve("/proc/self/exe", ["grep", ...])
    L->>K: write → pipe (sleeps when full)
    G->>K: read ← pipe (sleeps when empty, EOF when the writer exits)
    K-->>S: SIGCHLD (the shell's handler runs), wait4 → exit statuses
```

BusyBox is one binary with a symbolic link per command (`/bin/ls →
/bin/busybox`); it runs its own commands by executing `/proc/self/exe`.
Signals are delivered the way Linux does it, down to the byte layout of the
frame built on the program's stack, so the C library's handlers and
`sigreturn` work unchanged; a system call interrupted by a signal is
restarted or fails with EINTR, as SA_RESTART says. The terminal does
Linux's line discipline: editing keys, echo, and `^C`/`^Z` becoming
SIGINT/SIGTSTP for the foreground process group.

### Where things live in memory

| Virtual address | What |
|---|---|
| `0xffff_8000_0000_0000` | all physical memory, mapped directly (set up by segboot) |
| `0xffff_c000_0000_0000` | kernel heap: starts at 4 MiB, grows on demand |
| `0xffff_d800_0000_0000` | kernel thread stacks, 64 KiB each, with an unmapped guard page below |
| `0xffff_e000_0000_0000` | device registers (local APIC) |
| `0xffff_ffff_8000_0000` | the kernel itself |

The lower half (below `0x0000_8000_0000_0000`) belongs to each program,
laid out as on Linux:

| Virtual address | What |
|---|---|
| `0x0000_0000_0040_0000` | a static executable's code and data (`0x5555_5555_4000` for a static PIE) |
| just above it | `brk` heap |
| below `0x0000_7f00_0000_0000` | `mmap` regions, allocated downwards |
| `0x0000_7fff_ff7f_f000`–`0x0000_7fff_ffff_f000` | the main thread's 8 MiB stack |

## The plan

Eleven phases. Each one ends with a demo that has to pass in QEMU and in CI
before the next starts. The goal at the end: install SegOS like any OS and
use it every day.

```mermaid
flowchart TB
    subgraph F["Foundation"]
        direction LR
        P0["0 · Bring-up<br/>boot, console, memory"]:::done --> P1["1 · Multitasking<br/>timer, threads, all CPUs"]:::done --> P2["2 · First program<br/>user mode, ELF, syscalls"]:::done --> P3["3 · A shell<br/>fork, exec, pipes"]:::done
    end
    subgraph L["Linux userland"]
        direction LR
        P4["4 · Real disks<br/>NVMe, SATA, ext4"]:::done --> P5["5 · Full userland<br/>glibc: bash, python, gcc"]:::done --> P6["6 · Networking<br/>TCP/IP: curl, ssh"]:::done
    end
    subgraph D["Desktop and games"]
        direction LR
        P7["7 · Graphics, input<br/>a desktop"]:::done -->  P8["8 · Desktop apps<br/>Firefox, LibreOffice"]:::next --> P9["9 · Windows programs,<br/>games"]:::next --> P10["10 · Release<br/>installer, updates"]:::next
    end
    F --> L --> D
    classDef done fill:#1f6f43,stroke:#2ea043,color:#fff
    classDef next fill:#9a6700,stroke:#d4a72c,color:#fff
```

Green is done, amber is under way.

How progress is measured: small test programs whose output is recorded on
real Linux and compared on SegOS (`userland/tests/`, see below); a
published table of which Linux system calls work; and a ladder of real
applications run in CI, from BusyBox up to Firefox and a Windows program.

Drivers for real graphics cards are the
hardest part, as they were for every new OS. The details, phase by phase,
are in [docs/plan.md](docs/plan.md).

## The website

The project site (`site/`, deployed by Vercel) explains the project and
tracks the roadmap.

![The SegOS website](docs/images/website.png)

## Build and run

Needs Rust (the version is pinned in `rust-toolchain.toml`), QEMU, OVMF
(UEFI firmware for QEMU) and musl-gcc (for the Linux test programs). On
Debian/Ubuntu:

```bash
sudo apt install qemu-system-x86 ovmf musl-tools git
```

On Artix/Arch:

```bash
sudo pacman -S rustup qemu-system-x86 qemu-hw-display-virtio-gpu qemu-hw-display-virtio-gpu-pci edk2-ovmf musl e2fsprogs openssh python openssl git curl tar zstd
```

The first image build also fetches Ubuntu's `busybox-static` package with
`apt-get download` (no root needed) into `target/busybox`. On Artix/Arch,
where apt-get is not available, it downloads Arch Linux's static `busybox`
package instead. Elsewhere, set `BUSYBOX` to any statically linked x86-64
busybox.

```bash
cargo xtask run          # build the disk image and boot it in QEMU: a shell
```

```bash
cargo xtask test         # userland tests on Linux, kernel tests, a scripted shell session
cargo xtask test-install # install from the disc on an empty disk in QEMU, check it, boot it, update it
cargo xtask test-secure-boot # firmware with Secure Boot starts what is signed, and nothing else
```

```bash
cargo xtask image        # target/segos.img
```

`target/segos.img` is a GPT disk with one FAT32 EFI system partition,
written by `xtask` itself: segboot, the kernel and the initramfs (a `newc`
cpio archive of `userland/rootfs`, BusyBox with its applet links, and the
test programs). In QEMU the shell is on the window and on the terminal you
started it from (serial); type `poweroff -f` to turn it off. To boot a
real PC from a USB stick (UEFI only, Secure Boot off or
[set up](#secure-boot); this erases the stick):

```bash
sudo dd if=target/segos.img of=/dev/sdX bs=4M conv=fsync
```

### The install disc

```bash
cargo xtask iso          # target/segos.iso: the live and install disc
```

`target/segos.iso` boots on a UEFI PC (or in QEMU) from a CD/DVD drive,
or from a USB stick it was written to with `dd`: one file is both an ISO
9660 disc with an El Torito EFI boot entry and a GPT disk. It starts the
SegOS desktop with **Install SegOS**, an installer laid out like other
systems' (welcome, the disk, your name and the computer's, gaming mode,
the desktop's look, a summary, a progress bar, restart). The installed SegOS starts its desktop at boot.

SegOS can go **next to Windows or another Linux**, into free space on the
disk; nothing that is there changes. Make the space first: in Windows, open
Disk Management, right-click `C:`, choose *Shrink Volume* and give it
20000 MB or more; on Linux, shrink a partition with a program such as
GParted. The installer then offers "Free space on …". Each start asks which
system you want, and starts SegOS after 5 seconds. The other choice, a whole
disk, erases it, and asks you to confirm that first.

Before installing next to something you need, make a backup, and try SegOS
from the USB stick: that changes nothing on the computer.

For the network, plug in a cable (Intel's or Realtek's cards) or a USB network adapter,
or connect a phone with its USB cable and turn on USB tethering. The adapter
or phone has to speak CDC-ECM, CDC-NCM or RNDIS, as Android phones and many
adapters do; iPhones do not.

![The live disc's installer](docs/screenshots/01-installer-welcome.png)

To try it in QEMU with an empty 8 GB disk to install on:

```bash
truncate -s 8G disk.img
```

```bash
qemu-system-x86_64 -M q35 -m 3G -smp 4 -bios /usr/share/ovmf/OVMF.fd -cdrom target/segos.iso -drive file=disk.img,format=raw,if=none,id=d -device ide-hd,drive=d -device qemu-xhci -device usb-kbd -device usb-mouse
```

### Secure Boot

PCs come with Microsoft's keys, and SegOS is not signed with those: turn
Secure Boot off, or give the PC your own key as well. Make the key once and
keep it to yourself:

```bash
cargo xtask boot-key ~/segos-boot.key
```

```bash
SEGOS_BOOT_KEY=~/segos-boot.key cargo xtask iso
```

The disc's boot partition then has the key's certificate, `segos.cer`. In
the PC's firmware setup, look for Secure Boot's custom or key management
page and add that file to the allowed signatures (`db`); keep the keys that
are there. From then on the firmware starts only signed bootloaders, and
SegOS's starts only a kernel and an initramfs signed with your key. The
root file system is not checked at start-up, and updates have to be signed
with the same key. Tried in QEMU with OVMF, not on real PCs yet.

### Updates

When there is a newer SegOS, an **Update** button appears next to the clock.
**Update SegOS** in the launcher looks for one at once, as this does:

```bash
segos-update --apps
```

It downloads only the files that changed, checks that they are signed, keeps
your settings and files, and finishes at the next start if the power went.
With `--apps` it then updates the programs installed with `pacman` too;
`--check` only looks. To make releases, first make the key that signs
them, once, and keep it to yourself:

```bash
cargo xtask key ~/segos-update.key
```

```bash
SEGOS_UPDATE_KEY=~/segos-update.key cargo xtask release
```

On GitHub, a push to `main` with a new version in the file `VERSION` does the
same and publishes it once every check is green (or **Actions > Release > Run
workflow** by hand), with the key from the repository's secret
`SEGOS_UPDATE_KEY`.

`target/release-files` then has the disc, `segos.iso`, and the update's
files, for a GitHub release or any HTTPS server
(`/etc/segos/update.url` is where a system looks).

### Gaming mode

`segos-gamemode on` (or the installer's switch, for every start-up)
turns on SegOS's low-latency profile: the timer runs at 1000 Hz instead of
100 Hz, so a thread that waits behind busy ones has its turn sooner. Sleeps
and timers end on time in both.
Always on: real-time threads (`SCHED_FIFO`, `SCHED_RR`, which games' audio
and render threads ask for) run before all others, with Linux's 5% reserve
for the rest, `SCHED_IDLE` work only runs when nothing else would, and
`futex_waitv`, which waits on many objects at once, is there. `segos-gamemode run GAME` turns it on for one
program.

### Themes

The desktop's default look is **pixel art**: a 16-colour palette, a
sunset over a lake drawn in big pixels, bevelled windows with hard
shadows, and SegOS's own 8x16 bitmap font. Six other themes take their
colours from Linux desktops people know: SegOS's own smooth look, and
looks after Ubuntu, Fedora, Linux Mint, Arch and Debian. Change it with
the launcher's **Theme** button (each click moves to the next), on the
installer's Appearance page, or from a terminal; the desktop redraws at
once.

```bash
segos-theme list
```

```bash
segos-theme ubuntu
```

![Settings, the system monitor and the calculator](docs/screenshots/42-apps.png)

The other looks: [Ubuntu](docs/screenshots/20-theme-ubuntu.png),
[Fedora](docs/screenshots/20-theme-fedora.png),
[Mint](docs/screenshots/20-theme-mint.png),
[Arch](docs/screenshots/20-theme-arch.png),
[Debian](docs/screenshots/20-theme-debian.png),
[SegOS](docs/screenshots/20-theme-segos.png). The installer, page by
page, and Firefox on the desktop are in [docs/screenshots](docs/screenshots).

Set `OVMF=/path/to/OVMF.fd` if your distribution keeps it elsewhere than
Ubuntu and Arch do, and `MUSL_GCC` if musl's compiler has another
name.

### Testing against Linux

Every test in `userland/tests/` (C programs and shell scripts) has a
`.expected` file: its exact output. `cargo xtask test` first runs each one
**on the Linux machine doing the build** (scripts with the same BusyBox)
and fails if Linux does not print exactly that, so the expectations are
Linux's behaviour, not SegOS's. Then it boots SegOS, where the kernel
test suite runs each one again and compares. Finally it boots SegOS
normally, types commands into the shell over the serial port as a user
would, checks what they print, and turns the machine off with
`poweroff -f`.

| Test | What it covers |
|---|---|
| `basics.c` | arguments and auxv, `brk`/`mmap`/`mprotect`, files and directories, time, randomness |
| `vdso.rs` | reading the clocks without a system call: agreement with the kernel's, never backwards on any processor |
| `process.c` | `fork`, copy-on-write, pipes, `poll`, signal handlers, SA_RESTART, SIGSEGV handlers, stop/continue, `sigsuspend`, `execve`, `vfork`, `posix_spawn`, close-on-exec, process groups, `process_vm_readv`/`writev`, pidfds |
| `ptrace.c` | `ptrace`: TRACEME, system call stops (changed and skipped calls), PEEK/POKE, signals seen first, `int3` and single steps, fork/exec/exit events, ATTACH/DETACH, SEIZE/INTERRUPT, TracerPid |
| `shell.sh` | BusyBox: pipelines, redirection, exit statuses, subshells, jobs, `trap`, links, `chmod`, `find`, here-documents, `/proc` |

To add a C test, write it, run it on Linux, and save its output:

```bash
musl-gcc -static -O2 -o /tmp/t userland/tests/NAME.c && /tmp/t > userland/tests/NAME.expected
```

## Layout

| Path | What |
|---|---|
| `boot/` | segboot, the UEFI bootloader: loads the kernel ELF, page tables, memory map, framebuffer |
| `bootinfo/` | the boot protocol: what segboot hands the kernel |
| `sign/` | SHA-512, Ed25519 and the signature of the boot files: used by the bootloader, updates and accounts |
| `kernel/src/hal/` | x86-64: instructions, serial, GDT/TSS, IDT and the trap path, `syscall` entry, ACPI tables (CPUs, I/O APIC, power off), local APIC and timer, I/O APIC, RTC, per-CPU data, starting CPUs |
| `kernel/src/mm/` | frame allocator with reference counts, page tables, kernel heap allocator, process address spaces with copy-on-write (`vm.rs`) |
| `kernel/src/proc/` | processes: `fork`/`clone`, `execve` (with `#!`), exit and `wait4`, process groups and sessions, signals, the ELF loader, user faults, namespaces (user, PID, mount, network, UTS, IPC, cgroup), `ptrace`, `process_vm_*`, pidfds |
| `kernel/src/ipc/` | System V IPC: shared memory, semaphore sets and message queues, one set of tables per IPC namespace |
| `linux/` | SegOS Linux: its boot loader, its `/init`, and the settings of its system |
| `kernel/src/syscall/` | the Linux system calls, by Linux number |
| `kernel/src/fs/` | the VFS with symbolic links, tmpfs, `/dev` devices, pipes, `/proc`, cgroup v2 (`/sys/fs/cgroup`), the initramfs (cpio) unpacker |
| `kernel/src/vdso.rs`, `vdso.s` | the clocks without a system call: a page of code that every program shares |
| `kernel/src/tty.rs` | the console terminal: line discipline, termios, job control |
| `intelgpu/` | Intel's graphics processors: contexts, address spaces, the command ring, and a model of one in software for the tests |
| `kernel/src/drivers/` | PCI and MSI, virtio (block, network, GPU), Intel graphics (`i915.rs`), Intel network cards, NVMe, AHCI, IDE, Intel HD Audio and AC97, xHCI with USB hubs, HID keyboards, mice and tablets, mass storage and network cards, UEFI variables, PS/2 keyboard |
| `kernel/src/abi.rs` | Linux's error numbers, flags and structure layouts |
| `kernel/src/task/` | kernel threads, scheduler and context switch, wait queues |
| `kernel/src/sync.rs` | interrupt-safe spinlock, sleeping mutex |
| `kernel/src/time.rs` | TSC clock, wall-clock time from the RTC, sleeping |
| `kernel/src/console.rs` | framebuffer text console with VT100/ANSI escape sequences |
| `kernel/src/font.rs` | the console's 8×16 bitmap font |
| `kernel/src/klog.rs` | kernel log levels and macros |
| `kernel/src/ktest.rs` | in-kernel tests |
| `xtask/` | build tool: builds segboot, the kernel and `userland/`, writes the initramfs and the GPT/FAT32 disk image, runs QEMU |
| `userland/` | what SegOS runs: `rootfs/` (`/init`, `/etc`), `hello/` (the Phase 2 demo, `/usr/bin/hello`) and `tests/` (conformance tests with their Linux output) |
| `site/` | the website, deployed by Vercel (`vercel.json`) |

Subsystems become their own crates once they grow (see the plan).

## Licence

MIT or Apache-2.0, at your option.

The disk image also contains programs that are not part of this repository,
unmodified and under their own licences: BusyBox (GPL-2.0) and other
packages from Ubuntu 24.04, whose sources `apt-get source PACKAGE` gets
from Ubuntu, from Artix Linux (sources: https://gitea.artixlinux.org/packages), and Firefox from Mozilla (MPL-2.0).

The Linux distribution that was in this repository before SegOS, SegLinux,
is in the git history up to commit
[`fededbe`](https://github.com/SegMind25/SegOS/commit/fededbe1b8a5d5d58cc89a27f7e7852b27409f80).
