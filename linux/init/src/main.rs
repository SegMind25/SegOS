//! The start of SegOS's Linux edition.
//!
//! As `/init` in the initramfs: finds the system on the computer's disks,
//! mounts it and starts it (`start.rs`). As `segos-initramfs`, in the
//! system: makes that initramfs for each kernel that is installed
//! (`make.rs`).

#[allow(dead_code)]
#[path = "../../../xtask/src/cpio.rs"]
mod cpio;
mod gpt;
mod make;
mod modules;
mod start;
mod sys;
mod ventoy;

fn main() {
    if std::process::id() == 1 {
        start::main();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = make::main(&args) {
        eprintln!("segos-initramfs: {e}");
        std::process::exit(1);
    }
}
