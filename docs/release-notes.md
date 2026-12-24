SegOS is a light operating system written from scratch in Rust. Linux
programs and ordinary 64-bit Windows programs run on it side by side.

New in 0.1.4: SegOS's own driver for the 3D graphics in **Intel's fifth
generation Core processors** (Broadwell: HD 5300 to 6300, Iris 6100 and
6200), under Mesa's OpenGL. It has run on a model of the chip in software,
**not yet on a real PC**. If the PC stops while it is tried for the first
time, SegOS starts without it the next time; `sudo segos-hardware --3d off`
and `on` choose by hand.

Also new: X11 programs draw with the graphics card too, as Wayland ones
did; the Print, Pause and Menu keys work on USB keyboards, and the keys for
the volume.

**Download `segos.iso`**, write it to a USB stick or start it in a virtual
machine, and choose *Install SegOS* in the launcher to put it on a disk.

- 64-bit PC with UEFI, Secure Boot off (or with
  your own key, see the README); 1 GB of memory (2 GB or more for
  Firefox); a disk of at least 4 GB to install on.
- On the disc: SegOS's desktop and its programs, Firefox, LibreOffice,
  bash, Python and gcc.
- More programs from Artix Linux in the Terminal: `sudo pacman -S NAME`.
  Wayland programs were tried (GNOME's Mines and Chess, KDE's KPatience and
  KMines, the space shooter `chromium-bsu`), and X11 ones (`xterm`,
  `glxgears`), which SegOS shows with its own X11 server. A double click
  installs a `.deb` or `.rpm`, with what it needs. Steam and Discord open as
  far as their sign-in windows; games were not tried.
- It installs next to Windows or another Linux, into free space on the
  disk, and asks at each start which one you want. To make space in Windows:
  Disk Management, right-click `C:`, *Shrink Volume*. Or it takes a whole
  disk and erases it.
- Network through a cable (Intel's and Realtek's cards; most Realtek
  ones not yet tried on a real PC), a USB network adapter, or an
  Android phone with USB tethering.
- The battery's charge is next to the clock, and an *Update* button when
  there is a newer SegOS.
- Tested in virtual machines, **not yet on real PCs**: try it from the USB
  stick first, and make a backup before you install it.
- Not there yet: drivers for AMD's, NVIDIA's and Intel's other graphics,
  Wi-Fi, games with 3D graphics, 32-bit Windows programs, .NET.

`SHA256SUMS` has the checksum: `sha256sum -c SHA256SUMS --ignore-missing`.

The disc also contains unmodified packages from Ubuntu 24.04 (sources:
`apt-get source PACKAGE`), Artix Linux (sources:
https://gitea.artixlinux.org/packages) and Firefox from Mozilla, under
their own licences.
