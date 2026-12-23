//! The signature at the end of the boot partition's files. PC firmware
//! checks the bootloader; the bootloader checks what it loads.

use crate::{ed25519, sha512::sha512_of};

const MAGIC: &[u8; 16] = b"SegOS signed 1\n\0";
/// The length of what [`trailer`] adds.
pub const TRAILER: usize = MAGIC.len() + 64;

/// What is signed: the file's name and contents, so that one signed file
/// cannot stand in for another.
fn message(name: &str, data: &[u8]) -> [u8; 64] {
    sha512_of(&[MAGIC, name.as_bytes(), b"\0", data])
}

/// What to put after `data`, the contents of the file `name`.
pub fn trailer(secret: &[u8; 32], name: &str, data: &[u8]) -> [u8; TRAILER] {
    let mut t = [0; TRAILER];
    t[..MAGIC.len()].copy_from_slice(MAGIC);
    t[MAGIC.len()..].copy_from_slice(&ed25519::sign(secret, &message(name, data)));
    t
}

/// A file's contents and its signature, if it has one. Not checked yet.
pub fn split(file: &[u8]) -> (&[u8], Option<&[u8; 64]>) {
    if let Some((data, t)) = file.split_last_chunk::<TRAILER>()
        && let Some((MAGIC, sig)) = t.split_first_chunk()
    {
        return (data, sig.try_into().ok());
    }
    (file, None)
}

/// Whether `signature` is `key`'s, of the file `name` with this `data`.
pub fn good(key: &[u8; 32], name: &str, data: &[u8], signature: &[u8; 64]) -> bool {
    ed25519::verify(key, &message(name, data), signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_files() {
        let secret = [3; 32];
        let key = ed25519::public(&secret);
        let mut file = b"the kernel".to_vec();
        assert_eq!(split(&file), (&b"the kernel"[..], None));
        file.extend(trailer(&secret, "segkernel", b"the kernel"));
        let (data, sig) = split(&file);
        let sig = sig.unwrap();
        assert_eq!(data, b"the kernel");
        assert!(good(&key, "segkernel", data, sig));
        assert!(!good(&key, "initramfs", data, sig));
        assert!(!good(&key, "segkernel", b"the kerneL", sig));
        assert!(!good(&ed25519::public(&[4; 32]), "segkernel", data, sig));
    }
}
