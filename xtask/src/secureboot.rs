//! Secure Boot: signs the bootloader as PC firmware wants it
//! (Authenticode) and the files it loads as it wants them (`segsign`), all
//! with one key of the builder's own. Microsoft's signature, which PCs
//! accept out of the box, is not to be had this way: the key's
//! certificate, `segos.cer` on the boot partition, has to be enrolled in
//! the firmware's setup once.

use segsign::{boot, ed25519, sha512::sha512_of};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The key's file: an RSA private key and its certificate, both PEM.
const KEY_VAR: &str = "SEGOS_BOOT_KEY";

/// Runs openssl with `input`; what it prints.
fn openssl(args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let mut child = Command::new("openssl")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run openssl: {e}"))?;
    let mut stdin = child.stdin.take().unwrap();
    // It may end before it has read everything: its status tells.
    let _ = stdin.write_all(input);
    drop(stdin);
    let o = child.wait_with_output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(format!(
            "openssl {}: {}",
            args[0],
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(o.stdout)
}

fn sha256(data: &[u8]) -> Result<Vec<u8>, String> {
    openssl(&["dgst", "-sha256", "-binary"], data)
}

/// `cargo xtask boot-key FILE`: makes a new key.
pub fn new_key(p: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let err = |e: std::io::Error| format!("{}: {e}", p.display());
    let key = openssl(
        &[
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ],
        b"",
    )?;
    // Not over another key, and for its owner only.
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p)
        .map_err(err)?;
    f.write_all(&key).map_err(err)?;
    let path = p.to_str().ok_or("the key's path is not UTF-8")?;
    let subject = ["-subj", "/CN=SegOS Secure Boot"];
    let new = ["req", "-new", "-x509", "-sha256", "-days", "7300"];
    let cert = openssl(&[&new[..], &subject, &["-key", path]].concat(), b"")?;
    f.write_all(&cert).map_err(err)?;
    println!("{path}: keep it safe and secret; build with {KEY_VAR}={path}");
    Ok(())
}

pub struct Key {
    file: PathBuf,
    /// The certificate (DER).
    cert: Vec<u8>,
    /// Signs the kernel and the initramfs. Made from the RSA key, so that
    /// there is one secret to keep.
    secret: [u8; 32],
}

/// The key to sign with, if there is one.
pub fn key() -> Result<Option<Key>, String> {
    let Some(p) = std::env::var_os(KEY_VAR) else {
        return Ok(None);
    };
    load(Path::new(&p)).map(Some)
}

fn load(p: &Path) -> Result<Key, String> {
    let pem = super::read(p)?;
    let private = openssl(&["pkey", "-outform", "DER"], &pem)?;
    let h = sha512_of(&[b"SegOS's boot files\0", &private]);
    Ok(Key {
        file: std::path::absolute(p).map_err(|e| e.to_string())?,
        cert: openssl(&["x509", "-outform", "DER"], &pem)?,
        secret: h[..32].try_into().unwrap(),
    })
}

/// The public key for the bootloader, if there is a key: 64 hexadecimal
/// digits.
pub fn public() -> Result<Option<String>, String> {
    Ok(key()?.map(|k| segupdate::to_hex(&ed25519::public(&k.secret))))
}

/// Signs the boot partition's `files`, and puts the certificate next to
/// them, if there is a key.
pub fn sign(files: &mut Vec<(String, Vec<u8>)>) -> Result<(), String> {
    let Some(k) = key()? else {
        return Ok(());
    };
    for (path, data) in files.iter_mut() {
        if path.ends_with(".EFI") {
            *data = authenticode(&k, data)?;
        } else {
            let name = path.rsplit('/').next().unwrap();
            let t = boot::trailer(&k.secret, name, data);
            data.extend_from_slice(&t);
        }
    }
    files.push(("segos.cer".into(), k.cert));
    Ok(())
}

/// One DER element.
fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut out = vec![tag];
    match body.len() {
        n @ 0..0x80 => out.push(n as u8),
        n => {
            let b = n.to_be_bytes();
            let b = &b[n.leading_zeros() as usize / 8..];
            out.push(0x80 | b.len() as u8);
            out.extend_from_slice(b);
        }
    }
    out.extend(body);
    out
}

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const OCTETS: u8 = 0x04;

/// The first DER element in `b`: its tag, contents, whole length.
fn element(b: &[u8]) -> Option<(u8, &[u8], usize)> {
    let first = *b.get(1)? as usize;
    let (len, head) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7f;
        let len = b.get(2..2 + n)?;
        (len.iter().fold(0, |a, &x| a << 8 | x as usize), 2 + n)
    };
    Some((b[0], b.get(head..head + len)?, head + len))
}

/// A certificate's issuer and serial number, as DER: how a signature says
/// whose it is.
fn issuer_and_serial(cert: &[u8]) -> Option<(&[u8], &[u8])> {
    let (_, cert, _) = element(cert)?;
    let (_, mut tbs, _) = element(cert)?;
    let mut next = || {
        let (tag, _, len) = element(tbs)?;
        let (this, rest) = tbs.split_at(len);
        tbs = rest;
        Some((tag, this))
    };
    let mut serial = next()?;
    if serial.0 == 0xa0 {
        serial = next()?; // that was the version
    }
    next()?; // the signature's algorithm
    Some((next()?.1, serial.1))
}

// Object identifiers.
const SIGNED_DATA: &[u8] = b"\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x07\x02";
const CONTENT_TYPE: &[u8] = b"\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x09\x03";
const MESSAGE_DIGEST: &[u8] = b"\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x09\x04";
const RSA: &[u8] = b"\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x01\x01";
const SHA256: &[u8] = b"\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x01";
/// Microsoft's "indirect data": a digest of something else.
const INDIRECT_DATA: &[u8] = b"\x06\x0a\x2b\x06\x01\x04\x01\x82\x37\x02\x01\x04";
const PE_IMAGE: &[u8] = b"\x06\x0a\x2b\x06\x01\x04\x01\x82\x37\x02\x01\x0f";
const NULL: &[u8] = b"\x05\x00";
const ONE: &[u8] = b"\x02\x01\x01";

/// The program `pe` with an Authenticode signature.
fn authenticode(k: &Key, pe: &[u8]) -> Result<Vec<u8>, String> {
    let bad = || "the bootloader is not a PE32+ program".to_string();
    let u32_at = |at: usize| {
        let b = pe.get(at..at + 4)?;
        Some(u32::from_le_bytes(b.try_into().unwrap()) as usize)
    };
    let header = u32_at(0x3c).ok_or_else(bad)?;
    let optional = header + 24;
    if pe.get(header..header + 4) != Some(b"PE\0\0")
        || pe.get(optional..optional + 2) != Some(b"\x0b\x02")
    {
        return Err(bad());
    }
    let checksum = optional + 64;
    // The fifth data directory: where the signatures are.
    let security = optional + 112 + 4 * 8;
    if u32_at(security + 4).ok_or_else(bad)? != 0 {
        return Err("the bootloader is signed already".into());
    }
    let mut out = pe.to_vec();
    out.resize(pe.len().next_multiple_of(8), 0);
    // All of it but the checksum and the signature's place.
    let hashed = [
        &out[..checksum],
        &out[checksum + 4..security],
        &out[security + 8..],
    ];
    let digest = sha256(&hashed.concat())?;

    let sha = der(SEQUENCE, &[SHA256, NULL]);
    // The file's name, which nobody reads: an empty one.
    let link = der(0xa0, &[&der(0xa2, &[&der(0x80, &[])])]);
    let what = der(SEQUENCE, &[b"\x03\x01\x00", &link]);
    let content = [
        der(SEQUENCE, &[PE_IMAGE, &what]),
        der(SEQUENCE, &[&sha, &der(OCTETS, &[&digest])]),
    ]
    .concat();
    let attributes = [
        der(SEQUENCE, &[CONTENT_TYPE, &der(SET, &[INDIRECT_DATA])]),
        der(
            SEQUENCE,
            &[
                MESSAGE_DIGEST,
                &der(SET, &[&der(OCTETS, &[&sha256(&content)?])]),
            ],
        ),
    ]
    .concat();
    let file = k.file.to_str().ok_or("the key's path is not UTF-8")?;
    let signature = openssl(
        &["dgst", "-sha256", "-binary", "-sign", file],
        &der(SET, &[&attributes]),
    )?;
    let (issuer, serial) = issuer_and_serial(&k.cert).ok_or("not a certificate")?;
    let signer = der(
        SEQUENCE,
        &[
            ONE,
            &der(SEQUENCE, &[issuer, serial]),
            &sha,
            &der(0xa0, &[&attributes]),
            &der(SEQUENCE, &[RSA, NULL]),
            &der(OCTETS, &[&signature]),
        ],
    );
    let signed = der(
        SEQUENCE,
        &[
            ONE,
            &der(SET, &[&sha]),
            &der(
                SEQUENCE,
                &[INDIRECT_DATA, &der(0xa0, &[&der(SEQUENCE, &[&content])])],
            ),
            &der(0xa0, &[&k.cert]),
            &der(SET, &[&signer]),
        ],
    );
    let mut pkcs7 = der(SEQUENCE, &[SIGNED_DATA, &der(0xa0, &[&signed])]);
    pkcs7.resize(pkcs7.len().next_multiple_of(8), 0);

    // WIN_CERTIFICATE: length, revision 2.0, PKCS #7.
    let len = (pkcs7.len() + 8) as u32;
    let at = out.len() as u32;
    out[security..security + 4].copy_from_slice(&at.to_le_bytes());
    out[security + 4..security + 8].copy_from_slice(&len.to_le_bytes());
    out.extend(len.to_le_bytes());
    out.extend([0x00, 0x02, 0x02, 0x00]);
    out.extend(pkcs7);
    Ok(out)
}

/// OVMF with Secure Boot, a set of its variables that has a test key
/// enrolled, and that key, as Debian and Ubuntu's package `ovmf` has them.
const FIRMWARE: &str = "/usr/share/OVMF/OVMF_CODE_4M.secboot.fd";
const VARIABLES: &str = "/usr/share/OVMF/OVMF_VARS_4M.snakeoil.fd";
const TEST_KEY: &str = "/usr/share/ovmf/PkKek-1-snakeoil";

/// `cargo xtask test-secure-boot`: a PC with Secure Boot on starts what is
/// signed, and nothing else.
pub fn test(opts: &super::Opts) -> Result<(), String> {
    let target = super::root().join("target");
    let err = |e: std::io::Error| e.to_string();
    let key = target.join("boot-test.key");
    let private = openssl(
        &[
            "pkey",
            "-in",
            &format!("{TEST_KEY}.key"),
            "-passin",
            "pass:snakeoil",
        ],
        b"",
    )?;
    let cert = super::read(Path::new(&format!("{TEST_KEY}.pem")))?;
    std::fs::write(&key, [private, cert].concat()).map_err(err)?;
    // SAFETY: called first thing, before any thread is started.
    unsafe { std::env::set_var(KEY_VAR, &key) };

    let (bootloader, kernel) = super::build_all(opts, super::Kernel::Normal)?;
    let good = super::boot_files(&bootloader, &kernel)?;
    let start = |files: &[(String, Vec<u8>)]| {
        let img = target.join("secure-boot.img");
        std::fs::write(&img, super::disk_image(files)?).map_err(err)?;
        let vars = target.join("secure-boot-vars.fd");
        std::fs::copy(VARIABLES, &vars).map_err(err)?;
        let flash = |file: &str, more: &str| {
            [
                "-drive".into(),
                format!("if=pflash,format=raw,file={file}{more}"),
            ]
        };
        let firmware = [
            // Only the firmware's own code can change its variables.
            ["-M".into(), "q35,i8042=off,smm=on".into()],
            [
                "-global".into(),
                "driver=cfi.pflash01,property=secure,value=on".into(),
            ],
            flash(FIRMWARE, ",readonly=on"),
            flash(&vars.display().to_string(), ""),
        ]
        .concat();
        let disk = |p: &Path| format!("format=raw,if=virtio,file={}", p.display());
        let rest = ["-drive".into(), disk(&img)];
        super::install::Machine::start_with(&firmware, &rest)
    };
    let refused = |what: &str, files: &[(String, Vec<u8>)], says: &str| {
        let mut m = start(files)?;
        let before = m.wait(says, 120).map_err(|e| format!("{what}: {e}"))?;
        // Nor may it go on afterwards.
        if before.contains("jumping to the kernel") || m.wait("jumping to the kernel", 5).is_ok() {
            return Err(format!("{what} was started"));
        }
        println!("xtask: Secure Boot: {what} is refused");
        Ok(())
    };

    let mut m = start(&good)?;
    m.wait("Secure Boot is on", 120)?;
    m.wait("started /init", 180)?;
    println!("xtask: Secure Boot: SegOS starts");
    drop(m);

    let with = |path: &str, change: &dyn Fn(&mut Vec<u8>)| {
        let mut files = good.clone();
        change(&mut files.iter_mut().find(|f| f.0 == path).unwrap().1);
        files
    };
    let flip = |d: &mut Vec<u8>| {
        let i = d.len() / 2;
        d[i] ^= 1;
    };
    let unsign = |d: &mut Vec<u8>| d.truncate(d.len() - boot::TRAILER);
    let bad = "the signature is wrong";
    refused("a changed kernel", &with("boot/segkernel", &flip), bad)?;
    refused("a changed initramfs", &with("boot/initramfs", &flip), bad)?;
    let kernel = with("boot/segkernel", &unsign);
    refused("a kernel without a signature", &kernel, "is not signed")?;
    let loader = with("EFI/BOOT/BOOTX64.EFI", &flip);
    refused("a changed bootloader", &loader, "Access Denied")?;
    println!("xtask: Secure Boot: all is well");
    Ok(())
}
