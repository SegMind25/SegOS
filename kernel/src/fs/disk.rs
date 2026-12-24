//! Disk file systems, mounted from block devices, and the root file
//! system on disk.

use super::Inode;
use super::mount;
use crate::abi::KResult;
use crate::block::BlockDevice;
use alloc::format;
use alloc::sync::Arc;
use alloc::vec::Vec;
use bootinfo::{BootFrom, BootInfo};

/// Mounts the ext2/3/4 file system on `dev`: its root and statfs info.
pub fn mount_ext4(dev: Arc<dyn BlockDevice>) -> KResult<mount::Mounted> {
    let id = dev.rdev();
    let fs = super::ext4::Ext4Fs::mount(dev, id)?;
    Ok((fs.root(), Some(Arc::new(Ext4Info(fs)))))
}

struct Ext4Info(Arc<super::ext4::Ext4Fs>);

impl mount::FsInfo for Ext4Info {
    fn magic(&self) -> u64 {
        0xef53
    }
    fn stats(&self) -> (u64, u64, u64, u64, u64) {
        self.0.stats()
    }
    fn read_only(&self) -> bool {
        !self.0.writable()
    }
    fn unmounted(&self) {
        self.0.forget_dirs();
    }
}

/// Mounts the FAT12/16/32 file system on `dev`.
pub fn mount_fat(dev: Arc<dyn BlockDevice>) -> KResult<mount::Mounted> {
    let id = dev.rdev();
    let fs = super::fat::FatFs::mount(dev, id)?;
    Ok((fs.root(), Some(fs)))
}

/// Whether an ext4 file system on `dev` has SegOS's label. Mounting
/// changes a file system: another system's is left alone, not tried.
fn is_ours(dev: &Arc<dyn BlockDevice>) -> bool {
    const LABEL: &[u8] = b"segos-root\0";
    // The superblock's magic number, and its label.
    let mut sb = [0u8; 1024];
    crate::block::read_bytes(dev.as_ref(), 1024, &mut sb).is_ok()
        && sb[0x38..0x3a] == [0x53, 0xef]
        && sb[0x78..].starts_with(LABEL)
}

/// The devices that may hold the root file system, the likeliest first.
/// SegOS may be there more than once (installed, and on the USB stick one
/// starts from): the one segboot came from has its root behind its boot
/// partition. If that disk has none, or the firmware did not say which it
/// is, any other will do.
fn candidates(boot: &BootInfo, ventoy: bool) -> Vec<Arc<dyn BlockDevice>> {
    let mut all: Vec<_> = crate::block::all().into_iter().filter(is_ours).collect();
    if ventoy {
        // Started from Ventoy: the disc in the file on its stick.
        all.sort_by_key(|d| {
            d.part()
                .is_none_or(|p| p.disk != crate::block::ventoy::NAME)
        });
        return all;
    }
    match boot.boot_from {
        BootFrom::Partition => {
            let from = crate::block::all().into_iter().find(|d| {
                d.part().is_some_and(|p| p.guid == boot.boot_partition)
                    && !d.name().starts_with("sr")
            });
            if let Some(from) = from.as_ref().and_then(|d| d.part()) {
                all.sort_by_key(|d| match d.part() {
                    Some(p) if p.disk == from.disk && p.start > from.start => p.start,
                    _ => u64::MAX,
                });
            }
        }
        BootFrom::Disc => all.sort_by_key(|d| !d.name().starts_with("sr")),
        BootFrom::Unknown => {}
    }
    all
}

/// Waits, 10 seconds at most, for the disk segboot came from: a USB
/// stick may take a while to answer.
fn wait_for_boot_disk(boot: &BootInfo) {
    let there = || match boot.boot_from {
        BootFrom::Partition => crate::block::all()
            .iter()
            .any(|d| d.part().is_some_and(|p| p.guid == boot.boot_partition)),
        BootFrom::Disc => crate::block::all()
            .iter()
            .any(|d| d.name().starts_with("sr")),
        BootFrom::Unknown => crate::block::all().iter().any(is_ours),
    };
    if there() {
        return;
    }
    crate::info!("root: waiting for the disk SegOS was started from");
    for _ in 0..100 {
        crate::time::sleep_ms(100);
        if there() {
            // Its other partitions are registered right after.
            crate::time::sleep_ms(100);
            return;
        }
    }
    crate::warn!("root: no driver found the disk SegOS was started from");
}

/// Looks for a partition holding a root file system (ext4 with `/init`)
/// and mounts it on "/", as Linux does with `root=`. Then mounts what the
/// system needs on it: /dev, /proc, /sys, tmpfs on /tmp and /run, and on /root while disk
/// file systems are read-only. Returns the device used.
pub fn mount_root(boot: &BootInfo) -> Option<alloc::string::String> {
    let ventoy = crate::block::ventoy::find();
    if !ventoy {
        wait_for_boot_disk(boot);
    }
    for dev in candidates(boot, ventoy) {
        let Ok((root, info)) = mount_ext4(dev.clone()) else {
            continue;
        };
        let read_only = info.as_ref().is_none_or(|i| i.read_only());
        if root.lookup("init").is_err() {
            continue;
        }
        let source = format!("/dev/{}", dev.name());
        if mount::add(
            super::root(),
            root.clone(),
            &source,
            "ext4",
            "/",
            read_only,
            info,
        )
        .is_err()
        {
            continue;
        }
        let mut extra: alloc::vec::Vec<(&str, &str, Arc<dyn Inode>)> = alloc::vec![
            ("dev", "devtmpfs", super::dev_dir()),
            (
                "proc",
                "proc",
                super::procfs::root(&root, crate::proc::ns::PidNs::initial())
            ),
            ("tmp", "tmpfs", super::tmpfs::Dir::new_root(0o1777)),
            ("run", "tmpfs", super::tmpfs::Dir::new_root(0o755)),
            ("sys", "sysfs", super::sysfs::create()),
        ];
        if read_only {
            // Somewhere to write a shell history and the like.
            extra.push(("root", "tmpfs", super::tmpfs::Dir::new_root(0o700)));
        }
        for (dir, fstype, fsroot) in extra {
            let path = format!("/{dir}");
            match super::lookup(&super::root(), &path) {
                Ok(point) => {
                    let _ = mount::add(point, fsroot, fstype, fstype, &path, false, None);
                }
                Err(_) => crate::warn!("root: no /{dir} on {source}"),
            }
        }
        // cgroup v2's unified hierarchy where systemd and others look.
        if let Ok(point) = super::lookup(&super::root(), "/sys/fs/cgroup") {
            let _ = mount::add(
                point,
                super::cgroup::mount_root(),
                "cgroup2",
                "cgroup2",
                "/sys/fs/cgroup",
                false,
                None,
            );
        }
        return Some(source);
    }
    None
}
