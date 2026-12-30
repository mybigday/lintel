//! App packs (design.md §12): the signed file that holds the bytecode of every JS entry
//! and the hashes of the app's other files.
//!
//! ```text
//! "BRKPACK1" | u32 LE index length | index (JSON) | blobs | Ed25519 signature (64) | "BRKSIG01"
//! ```
//!
//! The signature is over the SHA-256 of every byte before it, so the pack is checked as a
//! stream. `packOpen` checks the signature with the key built into the addon (build.rs) and the
//! files the index lists; `packRead` reads one entry from its offset and checks the entry's own
//! SHA-256, so an entry cannot be swapped after the open. Only the index stays in memory.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use ed25519_dalek::{Signature, VerifyingKey};
use napi::bindgen_prelude::Buffer;
use napi::{Error, Result};
use napi_derive::napi;
use sha2::{Digest, Sha256};

include!(concat!(env!("OUT_DIR"), "/pack_key.rs"));

/// The key in the pack key slot (build.rs) and whether it is the development key. The slot is
/// read as memory, not as a constant: packaging writes the app's key into the addon file.
fn slot_key() -> (Option<[u8; 32]>, bool) {
    // SAFETY: a plain read of a static byte array.
    let slot: [u8; 64] = unsafe { std::ptr::read_volatile(&PACK_KEY_SLOT) };
    let mut key = [0; 32];
    key.copy_from_slice(&slot[32..]);
    match slot[24] {
        1 => (Some(key), true),
        2 => (Some(key), false),
        _ => (None, false),
    }
}

fn trusted_key() -> PackResult<VerifyingKey> {
    let key = slot_key()
        .0
        .ok_or_else(|| err("this addon has no pack key"))?;
    VerifyingKey::from_bytes(&key).map_err(err)
}

const MAGIC: &[u8; 8] = b"BRKPACK1";
const TRAILER: &[u8; 8] = b"BRKSIG01";
const SIG_LEN: u64 = 64;

struct Entry {
    offset: u64,
    size: u64,
    sha256: [u8; 32],
}

struct Pack {
    path: PathBuf,
    /// Offset of the first blob (entry offsets count from here).
    blobs: u64,
    entries: HashMap<String, Entry>,
    index: String,
}

static PACK: Mutex<Option<Pack>> = Mutex::new(None);

/// Errors are text here and become JS errors at the napi functions (the tests run without Node).
type PackResult<T> = std::result::Result<T, String>;

fn err(msg: impl std::fmt::Display) -> String {
    format!("app pack: {msg}")
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

fn sha256_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Check the signature (streaming) and give the index JSON and the offset of the first blob.
fn verify(path: &Path, key: &VerifyingKey) -> PackResult<(String, u64)> {
    let mut file = File::open(path).map_err(|e| err(format!("{}: {e}", path.display())))?;
    let len = file.metadata().map_err(err)?.len();
    if len < 12 + SIG_LEN + 8 {
        return Err(err("file too short"));
    }
    let mut tail = [0u8; (SIG_LEN + 8) as usize];
    file.seek(SeekFrom::Start(len - SIG_LEN - 8)).map_err(err)?;
    file.read_exact(&mut tail).map_err(err)?;
    if &tail[SIG_LEN as usize..] != TRAILER {
        return Err(err("no signature trailer"));
    }
    let signature = Signature::from_slice(&tail[..SIG_LEN as usize]).map_err(err)?;

    let signed = len - SIG_LEN - 8;
    file.seek(SeekFrom::Start(0)).map_err(err)?;
    let mut hasher = Sha256::new();
    let mut head = Vec::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut left = signed;
    while left > 0 {
        let n = file
            .read(&mut buf[..left.min(1 << 20) as usize])
            .map_err(err)?;
        if n == 0 {
            return Err(err("file ended early"));
        }
        hasher.update(&buf[..n]);
        // Keep the header and index (the first bytes) for parsing below.
        if head.len() < 12 || head.len() < 12 + index_len(&head) {
            head.extend_from_slice(&buf[..n]);
        }
        left -= n as u64;
    }
    let digest: [u8; 32] = hasher.finalize().into();
    key.verify_strict(&digest, &signature)
        .map_err(|_| err("the signature does not match (modified, or signed with another key)"))?;

    if head.len() < 12 || &head[..8] != MAGIC {
        return Err(err("not an app pack"));
    }
    let index_end = 12 + index_len(&head);
    if head.len() < index_end {
        return Err(err("index past the end"));
    }
    let index = String::from_utf8(head[12..index_end].to_vec()).map_err(err)?;
    Ok((index, index_end as u64))
}

/// The index, not checked yet: `verify` gives the signed one.
fn read_index(path: &Path) -> PackResult<String> {
    let mut file = File::open(path).map_err(|e| err(format!("{}: {e}", path.display())))?;
    let mut head = [0u8; 12];
    file.read_exact(&mut head)
        .map_err(|_| err("file too short"))?;
    if &head[..8] != MAGIC {
        return Err(err("not an app pack"));
    }
    let len = index_len(&head) as u64;
    if len > file.metadata().map_err(err)?.len() {
        return Err(err("index past the end"));
    }
    let mut index = vec![0u8; len as usize];
    file.read_exact(&mut index).map_err(err)?;
    String::from_utf8(index).map_err(err)
}

fn index_len(head: &[u8]) -> usize {
    if head.len() < 12 {
        return 0;
    }
    u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize
}

/// Check the size and SHA-256 of each file in the index. Native code (`"native": true`: the
/// builder found an ELF, Mach-O or PE header) is checked by size only unless `full`: the OS code
/// signing covers it (§12.5), and hashing it would cost each start. With `os_signed` (the index
/// says `"binaries": "os-signed"`), the release signs the native code after the pack is built
/// (codesign writes into each Mach-O file), so only its presence is checked.
///
/// Files with `"base": true` (the native layer: the addon and `node_modules`) are in `base`, the
/// installed app folder; the others in `dir`, the pack's folder. They are one folder for the
/// installed app, two for an update (§12.10).
fn verify_files(
    dir: &Path,
    base: &Path,
    files: &serde_json::Map<String, serde_json::Value>,
    full: bool,
    os_signed: bool,
) -> PackResult<()> {
    // On several threads: on a slow disk (a board's eMMC, an AppImage's compressed squashfs)
    // the reads wait more than they hash.
    let files: Vec<_> = files.iter().collect();
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| -> PackResult<()> {
                    while !failed.load(Ordering::Relaxed) {
                        let Some(&(rel, info)) = files.get(next.fetch_add(1, Ordering::Relaxed))
                        else {
                            break;
                        };
                        verify_file(dir, base, rel, info, full, os_signed).inspect_err(|_| {
                            failed.store(true, Ordering::Relaxed);
                        })?;
                    }
                    Ok(())
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap_or_else(|_| Err(err("a file check failed"))))
            .collect::<PackResult<()>>()
    })
}

fn verify_file(
    dir: &Path,
    base: &Path,
    rel: &str,
    info: &serde_json::Value,
    full: bool,
    os_signed: bool,
) -> PackResult<()> {
    if rel.split(['/', '\\']).any(|part| part == "..") {
        return Err(err(format!("file path {rel} leaves the app folder")));
    }
    let path = if info["base"].as_bool() == Some(true) {
        base.join(rel)
    } else {
        dir.join(rel)
    };
    let binary = info["native"].as_bool() == Some(true);
    if binary && os_signed {
        if !path.is_file() {
            return Err(err(format!("{rel} is missing")));
        }
        return Ok(());
    }
    let size = info["size"]
        .as_u64()
        .ok_or_else(|| err(format!("{rel}: no size")))?;
    let actual = std::fs::metadata(&path)
        .map_err(|e| err(format!("{rel}: {e}")))?
        .len();
    if actual != size {
        return Err(err(format!("{rel} was modified (size)")));
    }
    if !full && binary {
        return Ok(());
    }
    let want = info["sha256"]
        .as_str()
        .and_then(hex32)
        .ok_or_else(|| err(format!("{rel}: no sha256")))?;
    if sha256_file(&path).map_err(|e| err(format!("{rel}: {e}")))? != want {
        return Err(err(format!("{rel} was modified")));
    }
    Ok(())
}

/// Open the app pack at `path`: check its signature and the files it lists, and give the index
/// (JSON). Once per process: a later call with the same path gives the same index (worker
/// threads), another path is an error. `fullCheck` also hashes native binaries.
/// `baseDir`: the installed app folder, where the native layer is (default: the pack's folder).
#[napi]
pub fn pack_open(
    path: String,
    full_check: Option<bool>,
    base_dir: Option<String>,
) -> Result<String> {
    open(path, full_check.unwrap_or(false), base_dir).map_err(Error::from_reason)
}

/// Check the pack at `path` as `packOpen` does, without opening it: the updater checks a
/// download with it. `checkFiles: false` checks only the signature (before the files are there).
/// Native code is hashed too: a download is checked once, not at each start.
#[napi]
pub fn pack_inspect(
    path: String,
    base_dir: Option<String>,
    check_files: Option<bool>,
) -> Result<String> {
    let path = PathBuf::from(path);
    let (index, _, _) =
        check(&path, base_dir, check_files.unwrap_or(true), true).map_err(Error::from_reason)?;
    Ok(index)
}

/// Check the signature, the version and (if `files`) the listed files; give the index, its
/// JSON and the offset of the first blob.
fn check(
    path: &Path,
    base_dir: Option<String>,
    files: bool,
    full: bool,
) -> PackResult<(String, serde_json::Value, u64)> {
    let key = trusted_key()?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let base = base_dir.map_or_else(|| dir.to_path_buf(), PathBuf::from);
    // The files are checked while the signature is: against the index as read now, which must
    // then be the signed one. Nothing is trusted before both end.
    let early = if files { Some(read_index(path)?) } else { None };
    let (signed, listed) = std::thread::scope(|scope| {
        let signed = scope.spawn(|| verify(path, &key));
        let listed = early.as_ref().map(|index| -> PackResult<()> {
            let json: serde_json::Value = serde_json::from_str(index).map_err(err)?;
            if let Some(list) = json["files"].as_object() {
                let os_signed = json["binaries"].as_str() == Some("os-signed");
                verify_files(dir, &base, list, full, os_signed)?;
            }
            Ok(())
        });
        let signed = signed
            .join()
            .unwrap_or_else(|_| Err(err("the signature check failed")));
        (signed, listed)
    });
    let (index, blobs) = signed?;
    let json: serde_json::Value = serde_json::from_str(&index).map_err(err)?;
    if json["version"].as_u64() != Some(1) {
        return Err(err("unknown pack version"));
    }
    if let Some(early) = early {
        if early != index {
            return Err(err("the pack changed while it was checked"));
        }
        listed.unwrap_or(Ok(()))?;
    }
    Ok((index, json, blobs))
}

fn open(path: String, full_check: bool, base_dir: Option<String>) -> PackResult<String> {
    let mut slot = PACK.lock().unwrap();
    let path = PathBuf::from(path);
    if let Some(pack) = slot.as_ref() {
        return if pack.path == path {
            Ok(pack.index.clone())
        } else {
            Err(err("another pack is already open in this process"))
        };
    }
    let (index, json, blobs) = check(&path, base_dir, true, full_check)?;
    let mut entries = HashMap::new();
    for (name, e) in json["entries"].as_object().into_iter().flatten() {
        let field = |k: &str| {
            e[k].as_u64()
                .ok_or_else(|| err(format!("entry {name}: no {k}")))
        };
        let sha256 = e["sha256"]
            .as_str()
            .and_then(hex32)
            .ok_or_else(|| err(format!("entry {name}: no sha256")))?;
        entries.insert(
            name.clone(),
            Entry {
                offset: field("offset")?,
                size: field("size")?,
                sha256,
            },
        );
    }
    *slot = Some(Pack {
        path,
        blobs,
        entries,
        index: index.clone(),
    });
    Ok(index)
}

/// The bytes of entry `name` of the open pack.
#[napi]
pub fn pack_read(name: String) -> Result<Buffer> {
    read(&name).map(Buffer::from).map_err(Error::from_reason)
}

fn read(name: &str) -> PackResult<Vec<u8>> {
    let slot = PACK.lock().unwrap();
    let pack = slot.as_ref().ok_or_else(|| err("no pack is open"))?;
    let entry = pack
        .entries
        .get(name)
        .ok_or_else(|| err(format!("no entry {name}")))?;
    let mut file = File::open(&pack.path).map_err(err)?;
    file.seek(SeekFrom::Start(pack.blobs + entry.offset))
        .map_err(err)?;
    let mut data = vec![0u8; entry.size as usize];
    file.read_exact(&mut data).map_err(err)?;
    if <[u8; 32]>::from(Sha256::digest(&data)) != entry.sha256 {
        return Err(err(format!("entry {name} was modified")));
    }
    Ok(data)
}

/// The public key packs must be signed with (hex), and whether it is the development key.
#[napi(object)]
pub struct PackKey {
    pub key: Option<String>,
    pub dev: bool,
}

#[napi]
pub fn pack_key() -> PackKey {
    let (key, dev) = slot_key();
    PackKey {
        key: key.map(|k| k.iter().map(|b| format!("{b:02x}")).collect()),
        dev,
    }
}

/// Check `signature` (hex, Ed25519) of `text` (UTF-8) with the pack key: the update feed's
/// manifest (§12.10), which names the installers of full updates and their hashes.
#[napi]
pub fn verify_manifest(text: String, signature: String) -> Result<bool> {
    manifest_ok(text.as_bytes(), &signature).map_err(Error::from_reason)
}

fn manifest_ok(text: &[u8], signature: &str) -> PackResult<bool> {
    let key = trusted_key()?;
    let bytes: Vec<u8> = (0..signature.len() / 2)
        .filter_map(|i| u8::from_str_radix(signature.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect();
    let Ok(signature) = Signature::from_slice(&bytes) else {
        return Ok(false);
    };
    Ok(key.verify_strict(text, &signature).is_ok())
}

/// Scheme of the packed app's own files (images, fonts, Lottie files): the build writes
/// `lintel-app:///<name>` for them, as the app folder is known only at run time (§12.5).
pub const APP_SCHEME: &str = "lintel-app:///";

/// The file path of a `lintel-app:///` URI (from LINTEL_APP_DIR, set by the pack loader), or the
/// URI's path without `file://`, or the URI as it is.
pub fn uri_path(uri: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rel) = uri.strip_prefix(APP_SCHEME) {
        let dir = std::env::var("LINTEL_APP_DIR").unwrap_or_default();
        return Path::new(&dir)
            .join(rel)
            .to_string_lossy()
            .into_owned()
            .into();
    }
    uri.strip_prefix("file://").unwrap_or(uri).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// A pack with one entry, signed with `key`, as packaging/pack.mjs writes it.
    fn pack(key: &SigningKey, entry: &[u8]) -> Vec<u8> {
        let sha: [u8; 32] = Sha256::digest(entry).into();
        let hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
        let index = format!(
            r#"{{"version":1,"entries":{{"app":{{"offset":0,"size":{},"sha256":"{hex}"}}}}}}"#,
            entry.len()
        );
        let mut body = MAGIC.to_vec();
        body.extend((index.len() as u32).to_le_bytes());
        body.extend(index.as_bytes());
        body.extend(entry);
        let digest: [u8; 32] = Sha256::digest(&body).into();
        body.extend(key.sign(&digest).to_bytes());
        body.extend(TRAILER);
        body
    }

    fn check(bytes: &[u8], key: &SigningKey) -> PackResult<(String, u64)> {
        let path = std::env::temp_dir().join(format!("lintel-pack-test-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let result = verify(&path, &key.verifying_key());
        std::fs::remove_file(&path).unwrap();
        result
    }

    #[test]
    fn signature_covers_every_byte() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let good = pack(&key, b"bytecode");
        let (index, blobs) = check(&good, &key).unwrap();
        assert!(index.contains("\"app\""));
        assert_eq!(&good[blobs as usize..blobs as usize + 8], b"bytecode");
        // Any changed byte (header, index, entry, signature) fails the check.
        for at in [0, 10, 20, blobs as usize + 3, good.len() - 20] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(check(&bad, &key).is_err(), "byte {at} changed but passed");
        }
        // Signed with another key.
        assert!(check(&pack(&SigningKey::from_bytes(&[8; 32]), b"bytecode"), &key).is_err());
    }
}
