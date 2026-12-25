# Builds the system of SegOS's Linux edition (see linux.rs): run by root in
# mount and process name spaces of its own, as `sh linux.sh WORK REPO OUR
# LEVEL PACKAGE...`. WORK/boot is a pacman, unpacked; OUR is our own
# package. Makes WORK/root.sqfs and WORK/start/.
set -e
work=$1 repo=$2 our=$3 level=$4
shift 4
boot=$work/boot
new=$boot/new
mkdir -p "$boot/repo" "$new"
mount --bind "$repo" "$boot/repo"
for r in "$boot" "$new"; do
	mkdir -p "$r/proc" "$r/dev" "$r/tmp" "$r/sys" "$r/run"
	mount -t proc proc "$r/proc"
	mount --rbind /dev "$r/dev"
	mount -t tmpfs tmpfs "$r/tmp"
	mount -t tmpfs tmpfs "$r/run"
done
cp "$our" "$boot/our.pkg.tar.zst"
in_boot() {
	chroot "$boot" /usr/bin/env -i PATH=/usr/bin HOME=/root LANG=C "$@"
}
in_new() {
	chroot "$new" /usr/bin/env -i PATH=/usr/bin HOME=/root LANG=C "$@"
}
in_boot ldconfig
in_boot pacman-key --init
in_boot pacman-key --populate artix
skip='usr/share/man/* usr/share/info/* usr/share/doc/* usr/share/gtk-doc/* usr/share/locale/* !usr/share/locale/locale.alias usr/share/wallpapers/Next/*'
cat > "$boot/etc/segos-build.conf" <<END
[options]
Architecture = x86_64
SigLevel = Required DatabaseOptional
LocalFileSigLevel = Optional
DisableSandbox
NoExtract = $skip
$(for r in system world galaxy lib32; do printf '[%s]\nServer = file:///repo/%s/os/x86_64\n' $r $r; done)
END
mkdir -p "$new/var/lib/pacman"
pac() {
	in_boot pacman -r /new --config /etc/segos-build.conf --gpgdir /etc/pacman.d/gnupg \
		$(for r in system world galaxy lib32; do echo "--cachedir /repo/$r/os/x86_64"; done) \
		--noconfirm --noprogressbar "$@"
}
# Ours first, with what it needs: kernels ask for a maker of initramfs, and
# it is one.
pac -Sy filesystem bash coreutils
pac -U /our.pkg.tar.zst
pac -S --needed --ask 4 "$@"

# This system's name.
rm -f "$new/etc/os-release"
cat > "$new/etc/os-release" <<END
NAME="SegOS Linux"
PRETTY_NAME="SegOS Linux"
ID=segos
ID_LIKE="artix arch"
BUILD_ID=rolling
HOME_URL="https://seglinux.vercel.app"
END
echo segos > "$new/etc/hostname"
printf '127.0.0.1\tlocalhost\n::1\t\tlocalhost\n127.0.1.1\tsegos\n' > "$new/etc/hosts"
echo LANG=C.UTF-8 > "$new/etc/locale.conf"
sed -i "s|^#NoExtract.*|# No manuals and translations, to stay small: delete this for them.\nNoExtract = $skip|; s|^#ParallelDownloads.*|ParallelDownloads = 5|" \
	"$new/etc/pacman.conf"
grep -q '^NoExtract' "$new/etc/pacman.conf"
sed -i '/^#\[lib32\]$/,/^#Include/s/^#//' "$new/etc/pacman.conf"
grep -q '^\[lib32\]' "$new/etc/pacman.conf"
# (The desktop is on 7; two for when it does not work.)
sed -i 's|^ACTIVE_CONSOLES=.*|ACTIVE_CONSOLES="/dev/tty[1-2]"|' "$new/etc/dinit.d/config/console.conf"
mkdir -p "$new/etc/dinit.d/boot.d"
# (Ours has links for the two that are started for all.)
for s in iwd chronyd; do
	[ -e "$new/etc/dinit.d/$s" ] || [ -e "$new/usr/lib/dinit.d/$s" ]
done
for s in NetworkManager bluetoothd; do
	[ -e "$new/etc/dinit.d/$s" ]
	ln -sf "../$s" "$new/etc/dinit.d/boot.d/$s"
done
[ -e "$new/usr/bin/init" ] || ln -s dinit-init "$new/usr/bin/init"
# How names are looked up.
in_new /usr/lib/segos/names
grep -q '^hosts: files dns$' "$new/etc/nsswitch.conf"
# The users and groups that packages ask for.
in_new esysusers
in_new passwd -l root

# The live system: a user without a password, who may do everything.
echo "SegOS live system" > "$new/etc/segos-live"
in_new useradd -m -s /bin/bash -c "SegOS live" -G wheel,audio,video,input,render segos
in_new passwd -d segos
echo segos > "$new/etc/segdesk/autologin"
echo 'segos ALL=(ALL:ALL) NOPASSWD: ALL' > "$new/etc/sudoers.d/segos-live"
chmod 0440 "$new/etc/sudoers.d/segos-live"
# (In the user's own folders, which are not installed. Plasma starts what is
# on the desktop without asking if it may be run.)
for d in Desktop .local/share/applications; do
	mkdir -p "$new/home/segos/$d"
	cat > "$new/home/segos/$d/seginstall.desktop" <<END
[Desktop Entry]
Type=Application
Name=Install SegOS
Comment=Put SegOS on this computer
Exec=sudo --preserve-env=WAYLAND_DISPLAY,XDG_RUNTIME_DIR seginstall
Icon=system-software-install
Categories=System;
StartupWMClass=seginstall
END
	chmod 755 "$new/home/segos/$d/seginstall.desktop"
done
in_new chown -R segos:segos /home/segos

in_new segos-initramfs
rm -rf "$work/start"
mkdir -p "$work/start"
mv "$new/boot/linux" "$work/start/linux"
cp "$new/usr/share/segos/BOOTX64.EFI" "$work/start/"
in_new pacman -Q > "$work/packages.txt"

for r in "$new" "$boot"; do
	umount "$r/proc" "$r/tmp" "$r/run"
	umount -l "$r/dev"
done
chmod 1777 "$new/tmp"
chmod 555 "$new/proc" "$new/sys"
rm -rf "$new/var/lib/pacman/sync" "$new/etc/pacman.d/gnupg" "$new/var/log/pacman.log" \
	"$new/etc/machine-id" "$new/var/cache/ldconfig" "$new/var/cache/fontconfig"
: > "$new/etc/machine-id"
echo "bytes $(du -s --block-size=1 --one-file-system "$new" | cut -f 1)" >> "$new/etc/segos-live"
# As small as can be: read once, from a slow stick.
rm -f "$work/root.sqfs"
mount -t tmpfs tmpfs "$boot/tmp"
mount -t proc proc "$boot/proc"
in_boot mksquashfs /new /root.sqfs -comp zstd -Xcompression-level "$level" -b 512K \
	-noappend -no-progress -quiet
umount "$boot/tmp" "$boot/proc"
mv "$boot/root.sqfs" "$work/root.sqfs"
chmod -R a+rX "$work/start" "$work/root.sqfs" "$work/packages.txt"
