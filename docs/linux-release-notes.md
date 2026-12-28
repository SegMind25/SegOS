SegOS is a light Linux system: KDE's windows, with a taskbar and tools of its
own in Rust, on the **Linux zen kernel** with the packages of
[Artix Linux](https://artixlinux.org).

**Download `segos-linux.iso`**, write it to a USB stick or start it in a
virtual machine, and choose *Install SegOS* in the taskbar or the menu to put
it on a disk.

- 64-bit PC with UEFI, Secure Boot off; 4 GB of memory; a disk of at least
  20 GB to install on.
- Linux's drivers: Wi-Fi, Bluetooth, sound, and Intel's, AMD's and NVIDIA's
  graphics with Mesa's open drivers.
- On the disc: SegOS Light, KDE Plasma and its programs, Firefox, Steam. More with
  `sudo pacman -S NAME`.
- Updates: the message when there are some, *Update SegOS* in the menu, or
  `segos-update`: Artix's packages, the AUR's, and SegOS itself.
- Tuned for quick answers: compressed swap, BBR for the network, GameMode,
  and a gaming mode the installer offers.
- It installs next to Windows or another Linux, into free space on the
  disk, or takes a whole disk and erases it.
- Tested in virtual machines, **on few real PCs**: try it from the USB
  stick first, and make a backup before you install it.
- Other desktops (COSMIC, Hyprland, niri, Xfce, LXQt, GNOME, Sway) can be
  added in SegOS Settings.
  That is new and was not tried on real PCs yet.
- X11 programs, Steam and most games among them, run on **Xwayland**, as on
  other Linux systems. *Steam (full screen)* on the login screen starts games
  as on a Steam Deck. Not every game runs on Linux:
  [protondb.com](https://www.protondb.com) and
  [areweanticheatyet.com](https://areweanticheatyet.com) tell which.

### New in 0.4.3

- **SegOS's own file manager is new, and the usual one now**: it opens from the
  taskbar, Super+E and other programs. In Rust, about 14 MB of memory. It has
  tabs, two folders beside each other (F3), pictures of pictures, a panel that
  tells about files and shows the start of texts (space bar), a search in all
  folders below (Ctrl+F), disks and sticks at the side, a menu for the right
  button, dragging, Ctrl+Z, and a trash that puts things back where they were.
  Large copies show how far they are and can be stopped. Files are copied and
  pasted between it and other programs. Not yet: dragging files into other
  programs' windows, and folders on the network.
- **Dolphin stays installed**: *SegOS Settings*, *Desktops*, *File manager*
  chooses between them.
- **Fixed: in SegOS Light, KDE's and other programs were bright beside a dark
  taskbar.** They follow the look now, from the first start, icons too.
- **Fixed: a look chosen in *SegOS Settings* changed only SegOS's own
  programs.** Window title bars, KDE's programs and browsers follow at once.
- SegOS Settings no longer says "That did not work" when a choice did work.
- Files open with the program that you chose for them in KDE's settings or
  elsewhere; Flatpak's programs are offered, too.
- Long messages in SegOS's programs are no longer cut off.

### New in 0.4.2

- **SegOS Light is the desktop it starts with**, for about 200 MB more free
  memory. It has no icons on the desktop itself: programs are in the menu and
  the taskbar. The whole KDE Plasma is still there: *Desktop*, bottom left of
  the login screen, or SegOS Settings, *Desktops*. Whoever chose a desktop
  there before keeps it.
- **Icons of all kinds of programs** in Light's taskbar, menu and tray: from
  the icon theme you choose, from Flatpak, AppImages and old X11 programs, and
  a window's own picture when a program has no other, as many games and
  Windows programs do. One that brings none at all has its first letter.
- A program you just installed is in the menu the next time you open it, not up
  to a minute later.
- No more lines of text on the screen between the start and the desktop
  (ModemManager's; they are in `/var/log/ModemManager.log`).
- The installer's progress no longer jumps to 93 % at the beginning.
- Turning the computer off during its very first start no longer waits for
  pacman's keys to be made: the next start makes them.

### New in 0.4.1

- **Fixed: SegOS Light kept one processor core busy all the time**, which
  warmed the computer and slowed games. Now its taskbar rests while nothing
  happens. If you use Light, take this version.
- **Tray icons of old programs** (X11's, as Wine's are) are in SegOS Light,
  with left and right click.
- **Sharp on enlarged screens** (125 %, 150 %, ...): Light's taskbar and menu,
  and SegOS's own programs in Plasma, too: terminal, files, settings, editor.
- A screenshot of an enlarged screen has all of its pixels.

### New in 0.4.0

- **SegOS Light, a second desktop that takes about 200 MB less memory.** KDE's
  windows, games and settings as before, with a taskbar of our own in Rust in
  place of Plasma's: menu with search, pinned programs, tray, quick settings,
  calendar, notifications, screenshots. Choose it on the login screen, bottom
  left (*Desktop*), or in SegOS Settings, *Desktops*. The whole Plasma stays
  the one it starts with.
- **No more KDE wallet.** Browsers, Discord and KDE's programs save their
  accounts in a keyring that opens with your login password, so no window asks
  for a second one. An old wallet's accounts are moved: its password is asked
  for that once. SegOS Settings, *Saved accounts* shows them and forgets them.
- **A smaller download:** SegOS's own terminal, editor, image viewer,
  archives, calculator, monitor and screenshots instead of KDE's beside them,
  and the compilers are fetched when you first want a program of the AUR.
- Fixed: after `passwd`, the login screen did not take the new password.
- Fixed: the clock was UTC's. The installer asks for the nearest big city, and
  SegOS Settings, *Date and time* changes it.
- The whole Plasma takes less memory, too: one helper less.

### New in 0.3.0

- **KDE Plasma is the desktop.** SegOS's own is no longer offered; the login
  screen, the installer and the tools in Rust stay. Updating from an older
  SegOS brings Plasma along (about 400 MB), and keeps your files.
- **Sound and microphone in every desktop.** Artix starts neither with a
  session, and SegOS only did in its own desktop: in Plasma, Xfce and others
  there was none. Now `segos-session`, in Rust, starts them before the desktop
  and again if they end. New loudspeakers start at 70 %, not at 40.
- **Light:** no blur, no splash screen, no program that reads all files; short
  animations, and none on small computers. Whatever you change in System
  Settings counts instead.
- SegOS's seven looks for Plasma, light and dark, with their wallpapers.
- Sound goes before busy programs (rtkit), so that it does not crackle.
- `segos-check` also looks at the loudspeakers and the microphone.
- COSMIC, a whole desktop written in Rust, in *SegOS Settings*, Desktops.
- SegOS's own programs in Rust (files, text editor, image viewer, calculator,
  archives, system monitor, terminal) are in the menu beside KDE's.
- SegOS's own programs, and the installer, no longer stand still in Plasma
  after their first picture.
- *SegOS Settings* has gaming mode, swap, hardware and other desktops.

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

0.1.0 to 0.2.5 update Artix's packages only. Once, by hand (the checksum is that in
this release's `SHA256SUMS`):

```bash
sudo pacman -Syu
curl -LO https://github.com/SegMind25/SegOS/releases/download/linux-v0.3.0/segos-linux-0.3.0-1-x86_64.pkg.tar.zst
sha256sum segos-linux-0.3.0-1-x86_64.pkg.tar.zst
sudo pacman -U ./segos-linux-0.3.0-1-x86_64.pkg.tar.zst
```

Then restart. The first line is needed: without it `pacman -U` asks for
packages that the mirrors no longer have.

`SHA256SUMS` has the checksum: `sha256sum -c SHA256SUMS`.

The disc contains unmodified packages from Artix Linux (sources:
https://gitea.artixlinux.org/packages) under their own licences.
