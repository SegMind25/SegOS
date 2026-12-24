#!/bin/bash
# Builds SegOS's discs, keeps them in one folder, and copies them to USB
# sticks. One script for all of it:
#
#   scripts/discs.sh [own|linux|both] [options]
#
#   own     SegOS's own kernel (target/segos.iso)
#   linux   the Linux edition, Linux and Artix's packages (target/segos-linux.iso)
#   both    the two (the default)
#
# Options:
#   --out DIR        where the discs are kept (default: ~/SegOS-ISOs)
#   --ventoy         copy them to every Ventoy stick plugged in (found by its
#                    partition's label, "Ventoy"), and check each copy
#   --usb DEVICE     write one disc straight to DEVICE instead (erases it:
#                    asks first); needs exactly one of own or linux
#   --no-build       use the discs already in --out
#   --no-firefox     leave Firefox off the own-kernel disc (a smaller download)
#   --qemu-read      let your user read the Ventoy sticks (read only, until
#                    they are unplugged), to try them in QEMU without root
#   --checksums      also keep a .sha256 file next to each disc
#   -h, --help       this text
#
# Both discs take root for one step (pacman in a chroot): sudo asks for the
# password once and is kept unlocked until the script ends. After a crash,
# run it again: what was downloaded is kept.
set -euo pipefail

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }

REPO=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
WHAT=both OUT="$HOME/SegOS-ISOs" VENTOY=0 USB= BUILD=1 QEMU_READ=0 SUMS=0
declare -a ENVS=(SEGOS_NO_ARCH=1)
while [ $# -gt 0 ]; do
    case $1 in
        own|linux|both) WHAT=$1 ;;
        --out) OUT=$2; shift ;;
        --ventoy) VENTOY=1 ;;
        --usb) USB=$2; shift ;;
        --no-build) BUILD=0 ;;
        --no-firefox) ENVS+=(SEGOS_NO_FIREFOX=1) ;;
        --qemu-read) QEMU_READ=1 ;;
        --checksums) SUMS=1 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown: $1 (see --help)" >&2; exit 2 ;;
    esac
    shift
done
case $WHAT in
    own) EDITIONS=(own) ;;
    linux) EDITIONS=(linux) ;;
    both) EDITIONS=(own linux) ;;
esac
if [ -n "$USB" ] && [ ${#EDITIONS[@]} != 1 ]; then
    echo "--usb writes one disc: say own or linux" >&2
    exit 2
fi

# Each edition: its name in OUT, the file xtask makes, xtask's command.
name() { [ "$1" = own ] && echo SegOS-own-kernel.iso || echo SegOS-Linux.iso; }
built() { [ "$1" = own ] && echo target/segos.iso || echo target/segos-linux.iso; }
command() { [ "$1" = own ] && echo "iso --release" || echo "linux-iso"; }

say() { printf '\n== %s ==\n' "$*"; }

need_root() {
    [ "$(id -u)" = 0 ] && return
    if [ -z "${KEEP:-}" ]; then
        say "sudo: type your password"
        sudo -v
        ( while true; do sudo -n -v 2>/dev/null; sleep 50; done ) &
        KEEP=$!
        trap 'kill $KEEP 2>/dev/null' EXIT
    fi
}

mkdir -p "$OUT"
cd "$REPO"

if [ $BUILD = 1 ]; then
    need_root
    for e in "${EDITIONS[@]}"; do
        say "building $(name "$e")"
        # Half-downloaded packages from before a crash.
        find target/cache/artix/repo -name '*.part' -delete 2>/dev/null || true
        log="target/$e-build.log"
        # shellcheck disable=SC2046
        env "${ENVS[@]}" cargo xtask $(command "$e") 2>&1 | tee "$log" | grep --line-buffered -v "is not installed"
        [ "${PIPESTATUS[0]}" = 0 ] || { say "FAILED: $(name "$e") (see $REPO/$log)"; exit 1; }
        cp "$(built "$e")" "$OUT/$(name "$e")"
        if [ $SUMS = 1 ]; then
            (cd "$OUT" && sha256sum "$(name "$e")" > "$(name "$e").sha256")
        fi
        sync
        say "saved $OUT/$(name "$e")"
    done
fi

for e in "${EDITIONS[@]}"; do
    [ -f "$OUT/$(name "$e")" ] || { say "no $OUT/$(name "$e"): build it first"; exit 1; }
done

if [ $VENTOY = 1 ]; then
    mapfile -t parts < <(lsblk -rpno NAME,LABEL | awk '$2 == "Ventoy" { print $1 }')
    [ ${#parts[@]} -gt 0 ] || { say "no Ventoy stick plugged in"; exit 1; }
    for part in "${parts[@]}"; do
        mounted=$(lsblk -no MOUNTPOINT "$part" | head -1)
        if [ -z "$mounted" ]; then
            udisksctl mount -b "$part" >/dev/null
            mounted=$(lsblk -no MOUNTPOINT "$part" | head -1)
        fi
        say "copying to the Ventoy stick $part ($mounted)"
        for e in "${EDITIONS[@]}"; do
            n=$(name "$e")
            cp "$OUT/$n" "$mounted/"
            if [ -f "$OUT/$n.sha256" ]; then
                cp "$OUT/$n.sha256" "$mounted/"
            fi
        done
        sync
        # Each copy, read back, against the disc it was copied from.
        for e in "${EDITIONS[@]}"; do
            n=$(name "$e")
            if cmp -s "$OUT/$n" "$mounted/$n"; then
                echo "$n: the copy is the same"
            else
                say "$n: the copy on $part differs: copy it again"
                exit 1
            fi
        done
        if [ $QEMU_READ = 1 ]; then
            need_root
            disk=/dev/$(lsblk -no PKNAME "$part")
            udisksctl unmount -b "$part" >/dev/null
            sudo setfacl -m "u:$USER:r" "$disk"
            say "$disk is readable by $USER until it is unplugged"
        fi
    done
fi

if [ -n "$USB" ]; then
    n=$(name "${EDITIONS[0]}")
    lsblk -o NAME,SIZE,TRAN,MODEL,LABEL "$USB"
    [ "$(lsblk -dno TRAN "$USB")" = usb ] || { say "$USB is not a USB disk: stopped"; exit 1; }
    read -r -p "Erase everything on $USB and write $n to it? Type yes: " answer
    [ "$answer" = yes ] || { say "nothing written"; exit 1; }
    need_root
    for p in $(lsblk -rpno NAME "$USB" | tail -n +2); do
        udisksctl unmount -b "$p" >/dev/null 2>&1 || true
    done
    sudo dd if="$OUT/$n" of="$USB" bs=4M conv=fsync status=progress
    say "$n is on $USB"
fi
say "FINISHED"
