SegOS Linux is SegOS's desktop, written in Rust, on the **Linux kernel**
with the packages of [Artix Linux](https://artixlinux.org). It is apart from
SegOS itself, which has a kernel of its own (`segos.iso`).

**Download `segos-linux.iso`**, write it to a USB stick or start it in a
virtual machine, and choose *Install SegOS* in the launcher to put it on a
disk.

- 64-bit PC with UEFI, Secure Boot off; 2 GB of memory; a disk of at least
  8 GB to install on.
- Linux's drivers: Wi-Fi, Bluetooth, sound, and Intel's, AMD's and NVIDIA's
  graphics with Mesa's open drivers.
- On the disc: SegOS's desktop and its programs, Firefox, Steam. More with
  `sudo pacman -S NAME`.
- Updates: *Update SegOS* in the launcher, or `segos-update`. They bring
  Artix's packages. SegOS's own desktop comes with a new disc for now.
- Tuned for quick answers: compressed swap, BBR for the network, GameMode,
  and a gaming mode the installer offers.
- It installs next to Windows or another Linux, into free space on the
  disk, or takes a whole disk and erases it.
- Tested in virtual machines, **not yet on real PCs**: try it from the USB
  stick first, and make a backup before you install it.
- **Not there yet: games with 3D graphics.** Most of them, and all that
  Steam's Proton runs, draw through X11, and SegOS's X11 server does not
  hand their pictures from the graphics card yet. Wayland programs already
  draw with the graphics card. This comes next.

`SHA256SUMS` has the checksum: `sha256sum -c SHA256SUMS`.

The disc contains unmodified packages from Artix Linux (sources:
https://gitea.artixlinux.org/packages) under their own licences.
