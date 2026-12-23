# Builds /artix (see artix.rs): run by root in mount and process name
# spaces of its own, as `sh artix.sh WORK REPO PACKAGE...`. WORK/boot has
# the packages of a pacman unpacked, which installs the packages into
# WORK/boot/new, checking their signatures.
set -e
work=$1 repo=$2
shift 2
boot=$work/boot
mkdir -p "$boot/repo" "$boot/new"
mount --bind "$repo" "$boot/repo"
for r in "$boot" "$boot/new"; do
	mkdir -p "$r/proc" "$r/dev" "$r/tmp"
	mount -t proc proc "$r/proc"
	mount --rbind /dev "$r/dev"
	mount -t tmpfs tmpfs "$r/tmp"
done
in_boot() {
	chroot "$boot" /usr/bin/env -i PATH=/usr/bin HOME=/root LANG=C "$@"
}
in_boot ldconfig
in_boot pacman-key --init
in_boot pacman-key --populate artix
skip='usr/share/man/* usr/share/info/* usr/share/doc/* usr/share/gtk-doc/* usr/share/locale/*'
cat > "$boot/etc/segos-build.conf" <<END
[options]
Architecture = x86_64
SigLevel = Required DatabaseOptional
DisableSandbox
NoExtract = $skip
$(for r in system world galaxy lib32; do printf '[%s]\nServer = file:///repo/%s/os/x86_64\n' $r $r; done)
END
mkdir -p "$boot/new/var/lib/pacman" "$boot/packages"
in_boot pacman -r /new --config /etc/segos-build.conf --gpgdir /etc/pacman.d/gnupg \
	--cachedir /packages --noconfirm --noprogressbar -Sy "$@"
new=$boot/new
mkdir -p "$new/usr/share/segos"
in_boot pacman -r /new --config /etc/segos-build.conf -Qq > "$new/usr/share/segos/base"
sed -i "s|^#NoExtract.*|# No manuals and translations, to stay small: delete this for them.\nNoExtract = $skip|" \
	"$new/etc/pacman.conf"
grep -q '^NoExtract' "$new/etc/pacman.conf"
# 32-bit programs too.
sed -i '/^#\[lib32\]$/,/^#Include/s/^#//' "$new/etc/pacman.conf"
grep -q '^\[lib32\]' "$new/etc/pacman.conf"
# PulseAudio, if it is installed: nothing here tells it of sound cards.
mkdir -p "$new/etc/pulse/default.pa.d"
cat > "$new/etc/pulse/default.pa.d/segos.pa" <<END
# SegOS has no udev: ALSA's default sound card.
.nofail
load-module module-alsa-sink device=default sink_name=speakers
load-module module-alsa-source device=default source_name=microphone
END
umount "$new/proc" "$new/tmp"
umount -l "$new/dev"
rm -rf "$new/var/lib/pacman/sync" "$new/etc/pacman.d/gnupg" "$new/var/log/pacman.log" \
	"$new/etc/machine-id" "$new/var/cache/ldconfig"
for d in proc sys dev run tmp home mnt; do
	mkdir -p "$new/$d"
	find "$new/$d" -xdev -mindepth 1 -delete
done
