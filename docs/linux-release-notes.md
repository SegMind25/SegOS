SegOS is a light Linux system with its own retro desktop, written in Rust,
on the **Linux zen kernel** with the packages of
[Artix Linux](https://artixlinux.org).

**Download `segos-linux.iso`**, write it to a USB stick or start it in a
virtual machine, and choose *Install SegOS* in the launcher to put it on a
disk.

- 64-bit PC with UEFI, Secure Boot off; 2 GB of memory; a disk of at least
  8 GB to install on.
- Linux's drivers: Wi-Fi, Bluetooth, sound, and Intel's, AMD's and NVIDIA's
  graphics with Mesa's open drivers.
- On the disc: SegOS's desktop and its programs, Firefox, Steam. More with
  `sudo pacman -S NAME`.
- Updates: the *Update* button, *Update SegOS* in the launcher, or
  `segos-update`: Artix's packages, the AUR's, and SegOS's own desktop.
- Tuned for quick answers: compressed swap, BBR for the network, GameMode,
  and a gaming mode the installer offers.
- It installs next to Windows or another Linux, into free space on the
  disk, or takes a whole disk and erases it.
- Tested in virtual machines, **on few real PCs**: try it from the USB
  stick first, and make a backup before you install it.
- Other desktops (Hyprland, niri, Plasma, Xfce, LXQt, GNOME, Sway) can be added in Settings.
  That is new and was not tried on real PCs yet.
- X11 programs, Steam and most games among them, run on **Xwayland**, as on
  other Linux systems. *Steam (full screen)* on the login screen starts games
  as on a Steam Deck. Not every game runs on Linux:
  [protondb.com](https://www.protondb.com) and
  [areweanticheatyet.com](https://areweanticheatyet.com) tell which.

### New in 0.2.5

- Hyprland, and niri (written in Rust), in Settings, Desktops: with a bar, a
  menu, sound and the keyboard layouts you chose, ready to use.
- Every window can be minimized: those of a fixed size, those of programs
  with title bars of their own (Firefox, Steam), and full-screen games with
  Super+M. Alt+Tab brings the last one back.
- SegOS's own programs type with the right keyboard layout in other desktops.

### New in 0.2.4

- `segos-check` in the terminal looks through the whole system (graphics,
  games, heat, memory, services, packages) and says what is wrong.
- Gaming mode no longer takes the power that Intel graphics in the processor
  need: turning it on could make games slower there.
- Full-screen games that draw a smaller picture have it made larger by the
  graphics card, not by the processor.
- Settings that CachyOS has, too: no waiting for large pages, no watchdogs,
  ntsync always there, and memory is not compressed twice.
- Fixed: after a change of the swap's size, its quick part was gone until the
  next start.

### New in 0.2.3

- Games run smoother: the pictures of a full-screen game go straight to the
  screen. Before, each was copied several times on its way.
- The desktop draws in step with the screen, at its own rate (also above
  60 Hz), without tearing.
- Games at a lower resolution than the screen cost less to show, and Intel's
  cards may draw in the way that is fastest for them.
- An older SegOS that is updated gets the programs for games that newer
  discs have (`vulkaninfo`, gamescope and what Steam's messages need).

### New in 0.2.2

- The screen, or one window, can be shared: in calls in the browser, Discord
  and recorders. SegOS asks what a program may see, and a red camera on the
  bar shows while one looks.
- `segos-get discord` installs Discord (two to choose from), and common names
  work: `brave`, `chrome`, `vscode`, `minecraft`, `teams`, `slack`.

### New in 0.2.1

- What a program puts on top of its window (*Restore pages?* in Brave and
  Chromium) gets its clicks.
- The microphone: how loud, and off, in the quick panel (click the clock), in
  *Settings, Sound* and with the keyboard's key. With several speakers,
  headsets or microphones, *Settings, Sound* chooses which.
- 8 GB of swap: compressed memory first, then a file on the disk.
  *Settings, Memory* changes how much, from none to 32 GB.
- A program shows on the bar with its own icon while it starts, and more
  windows find theirs.
- The System Monitor shows the swap.

### New in 0.2.0

- Wi-Fi: iwd is started at boot. The clock is set over the network.
- pacman's keys are made completely at the first start, or by the installer.
- Copying text no longer ends Firefox.
- Windows snap to halves and quarters, and maximize and restore.
- A launcher with search and pins, light and dark mode, a quick panel with
  sound, light, Wi-Fi and Bluetooth, notifications, clipboard history,
  keyboard layouts, pictures of a part of the screen.
- X11 programs run on Xwayland instead of SegOS's own X server, which is
  still there where Xwayland is not.
- Menus open upwards where there is no room below.
- Archives; *Get Programs* for Artix and the AUR.
- A program that waits for the graphics card no longer holds up the desktop.

### From an older one

0.1.0 to 0.2.4 update Artix's packages only. Once, by hand (the checksum is that in
this release's `SHA256SUMS`):

```bash
sudo pacman -Syu
curl -LO https://github.com/SegMind25/SegOS/releases/download/linux-v0.2.5/segos-linux-0.2.5-1-x86_64.pkg.tar.zst
sha256sum segos-linux-0.2.5-1-x86_64.pkg.tar.zst
sudo pacman -U ./segos-linux-0.2.5-1-x86_64.pkg.tar.zst
sudo mv /etc/segdesk/apps.pacnew /etc/segdesk/apps
```

The last line gives the launcher its new list of programs (not if you changed
that file yourself). Then restart.

`SHA256SUMS` has the checksum: `sha256sum -c SHA256SUMS`.

The disc contains unmodified packages from Artix Linux (sources:
https://gitea.artixlinux.org/packages) under their own licences.
