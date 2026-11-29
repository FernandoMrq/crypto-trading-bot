//! The bot's own wallet: a Web3 Secret Storage v3 keystore (scrypt, AES-128-CTR, keccak MAC), the
//! format MetaMask imports as a "JSON File" account.
//!
//! The private key exists only encrypted on disk and, briefly, in a [`Wallet`] whose buffers are
//! zeroized on drop. No type here prints, formats or returns key or password bytes.

use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use aes::Aes128;
use aes::cipher::{KeyIvInit, StreamCipher};
use k256::elliptic_curve::sec1::ToSec1Point;
use serde::{Deserialize, Serialize};
use sha3::{Digest, Keccak256};
use zeroize::{Zeroize, Zeroizing};

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

/// File name of the single bot wallet inside the keystore directory.
pub const KEYSTORE_FILE: &str = "wallet.keystore.json";
const MIN_PASSWORD_LEN: usize = 12;
/// Upper bound for a password file or keystore read; both are a few hundred bytes.
const MAX_FILE: u64 = 1 << 20;

/// Every failure is secret-free by construction: no variant carries key or password bytes.
#[derive(Debug)]
pub enum WalletError {
    KeystoreExists(PathBuf),
    NotFound(PathBuf),
    /// A symlink, FIFO, directory or other non-regular file where a regular one is required.
    NotRegular(PathBuf),
    /// Owned by another user than the one running the process.
    WrongOwner(PathBuf),
    InsideRepository(PathBuf),
    InsecurePermissions {
        path: PathBuf,
        mode: u32,
    },
    WeakPassword,
    PasswordsDiffer,
    BadPassword,
    AddressMismatch,
    Malformed(&'static str),
    Unsupported(&'static str),
    Random,
    Io(io::Error),
}

impl fmt::Display for WalletError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeystoreExists(p) => write!(f, "a keystore already exists at {}", p.display()),
            Self::NotFound(p) => write!(f, "not found: {}", p.display()),
            Self::NotRegular(p) => write!(
                f,
                "{} is not a regular file or directory (symlinks are refused)",
                p.display()
            ),
            Self::WrongOwner(p) => {
                write!(f, "{} is not owned by the current user", p.display())
            }
            Self::InsideRepository(p) => {
                write!(f, "{} is inside a git repository; refusing", p.display())
            }
            Self::InsecurePermissions { path, mode } => write!(
                f,
                "{} has mode {:04o}; group and others must have no access",
                path.display(),
                mode & 0o7777
            ),
            Self::WeakPassword => {
                write!(f, "password must be at least {MIN_PASSWORD_LEN} bytes")
            }
            Self::PasswordsDiffer => write!(f, "the two passwords differ"),
            Self::BadPassword => write!(f, "wrong password or corrupted keystore"),
            Self::AddressMismatch => {
                write!(f, "the decrypted key does not match the keystore address")
            }
            Self::Malformed(what) => write!(f, "malformed keystore: {what}"),
            Self::Unsupported(what) => write!(f, "unsupported keystore: {what}"),
            Self::Random => write!(f, "the system random source failed"),
            Self::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for WalletError {}

impl From<io::Error> for WalletError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// A 20-byte account address; `Display` is the EIP-55 checksummed `0x...` form.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Address([u8; 20]);

impl Address {
    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    pub const fn from_bytes(bytes: [u8; 20]) -> Self {
        Self(bytes)
    }

    /// `0x` prefix optional; any case (the EIP-55 checksum is not enforced).
    pub fn from_hex(s: &str) -> Result<Self, WalletError> {
        let mut out = [0u8; 20];
        hex::decode_to_slice(s.strip_prefix("0x").unwrap_or(s), &mut out)
            .map_err(|_| WalletError::Malformed("address"))?;
        Ok(Self(out))
    }

    /// Lowercase `0x...`, the form JSON-RPC calls use.
    pub fn to_lower_hex(&self) -> String {
        format!("0x{}", hex::encode(self.0))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lower = hex::encode(self.0);
        let hash = Keccak256::digest(lower.as_bytes());
        f.write_str("0x")?;
        for (i, c) in lower.chars().enumerate() {
            let nibble = if i % 2 == 0 {
                hash[i / 2] >> 4
            } else {
                hash[i / 2] & 0x0f
            };
            write!(
                f,
                "{}",
                if nibble >= 8 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            )?;
        }
        Ok(())
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A keystore password. Bytes are zeroized on drop; `Debug` is redacted and there is no `Display`.
pub struct Password(Zeroizing<Vec<u8>>);

impl Password {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Reads a password file that only its owner may access; one trailing newline is dropped.
    pub fn from_file(path: &Path) -> Result<Self, WalletError> {
        let mut bytes = read_private(path, MAX_FILE)?;
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
        }
        Ok(Self(bytes))
    }

    /// Asks on the controlling terminal without echo.
    pub fn prompt(prompt: &str) -> Result<Self, WalletError> {
        Ok(Self::from_bytes(
            rpassword::prompt_password(prompt)?.into_bytes(),
        ))
    }
}

impl Password {
    /// Asks twice on the terminal and requires both entries to match (for a new keystore).
    pub fn prompt_new() -> Result<Self, WalletError> {
        let first = Self::prompt("New keystore password: ")?;
        let second = Self::prompt("Repeat password: ")?;
        if ct_eq(&first.0, &second.0) {
            Ok(first)
        } else {
            Err(WalletError::PasswordsDiffer)
        }
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(<redacted>)")
    }
}

/// A private key held only in memory. `Debug` is redacted and there is no `Display`.
struct SecretKey(Zeroizing<[u8; 32]>);

impl SecretKey {
    fn generate() -> Result<Self, WalletError> {
        loop {
            let mut bytes = Zeroizing::new([0u8; 32]);
            getrandom::fill(&mut *bytes).map_err(|_| WalletError::Random)?;
            if k256::SecretKey::from_slice(&*bytes).is_ok() {
                return Ok(Self(bytes));
            }
        }
    }

    fn address(&self) -> Result<Address, WalletError> {
        let key = k256::SecretKey::from_slice(&*self.0)
            .map_err(|_| WalletError::Malformed("private key"))?;
        Ok(address_of(&key.public_key().to_sec1_point(false)))
    }
}

fn address_of(uncompressed: &k256::Sec1Point) -> Address {
    let hash = Keccak256::digest(&uncompressed.as_bytes()[1..]);
    let mut out = [0u8; 20];
    out.copy_from_slice(&hash[12..]);
    Address(out)
}

/// The address whose key produced `r || s` (with recovery parity `odd`) over `digest`; `None`
/// for a signature that recovers no key.
pub(crate) fn recover(digest: &[u8; 32], rs: &[u8; 64], odd: bool) -> Option<Address> {
    let sig = k256::ecdsa::Signature::from_slice(rs).ok()?;
    let id = k256::ecdsa::RecoveryId::new(odd, false);
    let key = k256::ecdsa::VerifyingKey::recover_from_prehash(digest, &sig, id).ok()?;
    Some(address_of(&key.as_affine().to_sec1_point(false)))
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(<redacted>)")
    }
}

/// A decrypted wallet whose address was verified against the keystore. It signs 32-byte digests and
/// nothing else; `Debug` shows the address only.
pub struct Wallet {
    key: SecretKey,
    address: Address,
}

impl Wallet {
    pub fn address(&self) -> Address {
        self.address
    }

    /// Deterministic (RFC 6979), low-s ECDSA over `digest`: returns `r || s` and whether the
    /// recovery id is odd. The signing key lives only for this call and zeroizes on drop.
    pub(crate) fn sign_digest(&self, digest: &[u8; 32]) -> Result<([u8; 64], bool), WalletError> {
        let key = k256::ecdsa::SigningKey::from_slice(&*self.key.0)
            .map_err(|_| WalletError::Malformed("private key"))?;
        let (sig, recovery) = key.sign_prehash_recoverable(digest);
        let mut rs = [0u8; 64];
        rs.copy_from_slice(&sig.to_bytes());
        Ok((rs, recovery.is_y_odd()))
    }

    #[cfg(test)]
    pub(crate) fn from_test_key(bytes: [u8; 32]) -> Self {
        let key = SecretKey(Zeroizing::new(bytes));
        let address = key.address().unwrap_or(Address([0; 20]));
        Self { key, address }
    }
}

impl fmt::Debug for Wallet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Wallet({})", self.address)
    }
}

/// Accepted scrypt range on decrypt (and the clamp for [`ScryptCost::with_log_n`]).
const MIN_LOG_N: u8 = 10;
const MAX_LOG_N: u8 = 20;

/// scrypt cost as `log2(N)`. Production keystores use [`ScryptCost::STANDARD`]; a lower cost exists
/// only so tests do not spend seconds per key and is never reachable from the CLI.
#[derive(Clone, Copy, Debug)]
pub struct ScryptCost(u8);

impl ScryptCost {
    /// `n = 2^18, r = 8, p = 1`, the Web3 Secret Storage standard.
    pub const STANDARD: Self = Self(18);

    /// A custom cost, clamped to `2^10..=2^20`: whatever it writes, `unlock` accepts.
    pub const fn with_log_n(log_n: u8) -> Self {
        Self(if log_n < MIN_LOG_N {
            MIN_LOG_N
        } else if log_n > MAX_LOG_N {
            MAX_LOG_N
        } else {
            log_n
        })
    }
}

const R: u32 = 8;
const P: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Keystore {
    version: u8,
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    #[serde(alias = "Crypto")]
    crypto: Crypto,
}

#[derive(Serialize, Deserialize)]
struct Crypto {
    cipher: String,
    cipherparams: CipherParams,
    ciphertext: String,
    kdf: String,
    kdfparams: KdfParams,
    mac: String,
}

#[derive(Serialize, Deserialize)]
struct CipherParams {
    iv: String,
}

#[derive(Serialize, Deserialize)]
struct KdfParams {
    dklen: u32,
    n: u32,
    p: u32,
    r: u32,
    salt: String,
}

fn random<const N: usize>() -> Result<[u8; N], WalletError> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|_| WalletError::Random)?;
    Ok(out)
}

fn derive(
    password: &Password,
    salt: &[u8],
    log_n: u8,
    r: u32,
    p: u32,
) -> Result<Zeroizing<[u8; 32]>, WalletError> {
    let params = scrypt::Params::new(log_n, r, p)
        .map_err(|_| WalletError::Unsupported("scrypt parameters"))?;
    let mut out = Zeroizing::new([0u8; 32]);
    scrypt::scrypt(&password.0, salt, &params, &mut *out)
        .map_err(|_| WalletError::Unsupported("scrypt parameters"))?;
    Ok(out)
}

fn cipher(derived: &[u8; 32], iv: &[u8; 16]) -> Result<Aes128Ctr, WalletError> {
    Aes128Ctr::new_from_slices(&derived[..16], iv).map_err(|_| WalletError::Malformed("cipher key"))
}

fn mac(derived: &[u8; 32], ciphertext: &[u8]) -> [u8; 32] {
    let mut h = Keccak256::new();
    h.update(&derived[16..]);
    h.update(ciphertext);
    h.finalize().into()
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn encrypt(
    key: &SecretKey,
    password: &Password,
    cost: ScryptCost,
) -> Result<Keystore, WalletError> {
    let salt = random::<32>()?;
    let iv = random::<16>()?;
    let derived = derive(password, &salt, cost.0, R, P)?;
    let mut ciphertext = Zeroizing::new(key.0.to_vec());
    cipher(&derived, &iv)?.apply_keystream(&mut ciphertext);
    let mut id = random::<16>()?;
    id[6] = (id[6] & 0x0f) | 0x40; // UUID v4
    id[8] = (id[8] & 0x3f) | 0x80;
    let h = hex::encode(id);
    Ok(Keystore {
        version: 3,
        id: format!(
            "{}-{}-{}-{}-{}",
            &h[..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..]
        ),
        address: Some(hex::encode(key.address()?.0)),
        crypto: Crypto {
            cipher: "aes-128-ctr".into(),
            cipherparams: CipherParams {
                iv: hex::encode(iv),
            },
            mac: hex::encode(mac(&derived, &ciphertext)),
            ciphertext: hex::encode(&*ciphertext),
            kdf: "scrypt".into(),
            kdfparams: KdfParams {
                dklen: 32,
                n: 1 << cost.0,
                p: P,
                r: R,
                salt: hex::encode(salt),
            },
        },
    })
}

fn decrypt(ks: &Keystore, password: &Password) -> Result<SecretKey, WalletError> {
    let c = &ks.crypto;
    if ks.version != 3 {
        return Err(WalletError::Unsupported("version"));
    }
    if c.cipher != "aes-128-ctr" || c.kdf != "scrypt" || c.kdfparams.dklen != 32 {
        return Err(WalletError::Unsupported("cipher or kdf"));
    }
    let n = c.kdfparams.n;
    if !n.is_power_of_two() {
        return Err(WalletError::Malformed("scrypt n"));
    }
    let bad = |what| move |_| WalletError::Malformed(what);
    let salt = hex::decode(&c.kdfparams.salt).map_err(bad("salt"))?;
    // Bounds keep a hostile or corrupt file from demanding gigabytes or a trivially weak KDF.
    let kp = &c.kdfparams;
    if !(1u32 << MIN_LOG_N..=1u32 << MAX_LOG_N).contains(&n)
        || !(1..=8).contains(&kp.r)
        || !(1..=16).contains(&kp.p)
        || salt.len() < 16
    {
        return Err(WalletError::Unsupported("scrypt parameters"));
    }
    let iv: [u8; 16] = hex::decode(&c.cipherparams.iv)
        .map_err(bad("iv"))?
        .try_into()
        .map_err(|_| WalletError::Malformed("iv"))?;
    let expected = hex::decode(&c.mac).map_err(bad("mac"))?;
    let mut data = Zeroizing::new(hex::decode(&c.ciphertext).map_err(bad("ciphertext"))?);
    if data.len() != 32 {
        return Err(WalletError::Malformed("ciphertext length"));
    }
    let derived = derive(
        password,
        &salt,
        n.trailing_zeros() as u8,
        c.kdfparams.r,
        c.kdfparams.p,
    )?;
    if !ct_eq(&mac(&derived, &data), &expected) {
        return Err(WalletError::BadPassword);
    }
    cipher(&derived, &iv)?.apply_keystream(&mut data);
    let mut bytes = Zeroizing::new([0u8; 32]);
    bytes.copy_from_slice(&data);
    data.zeroize();
    Ok(SecretKey(bytes))
}

/// `~/.config/cryptobot/keystore`, or `None` when `$HOME` is unset.
pub fn default_keystore_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config/cryptobot/keystore"))
}

pub fn keystore_path(dir: &Path) -> PathBuf {
    dir.join(KEYSTORE_FILE)
}

/// The uid this process runs as. `rustix` wraps the syscall safely; the workspace forbids `unsafe`.
fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Requires the right kind of file, owned by this process's user, with no group or other access.
fn check_private(path: &Path, meta: &fs::Metadata, dir: bool) -> Result<(), WalletError> {
    if dir != meta.is_dir() || (!dir && !meta.is_file()) {
        return Err(WalletError::NotRegular(path.to_owned()));
    }
    if meta.uid() != euid() {
        return Err(WalletError::WrongOwner(path.to_owned()));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(WalletError::InsecurePermissions {
            path: path.to_owned(),
            mode: meta.mode(),
        });
    }
    Ok(())
}

fn check_private_dir(dir: &Path) -> Result<(), WalletError> {
    check_private(dir, &fs::metadata(dir)?, true)
}

/// Opens `path` once without following a final symlink, checks type, owner and mode on that same
/// handle, and reads at most `limit` bytes from it, so nothing can change between check and use.
fn read_private(path: &Path, limit: u64) -> Result<Zeroizing<Vec<u8>>, WalletError> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => WalletError::NotFound(path.to_owned()),
            _ if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
                WalletError::NotRegular(path.to_owned())
            }
            _ => WalletError::Io(e),
        })?;
    let meta = file.metadata()?;
    check_private(path, &meta, false)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(meta.len().min(limit) as usize + 1));
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn sync_dir(dir: &Path) -> Result<(), WalletError> {
    Ok(File::open(dir)?.sync_all()?)
}

/// True when `dir`, or any ancestor of its nearest existing part, holds a `.git` entry.
fn inside_repository(dir: &Path) -> Result<bool, WalletError> {
    let mut probe = std::path::absolute(dir)?;
    while !probe.exists() {
        if !probe.pop() {
            return Ok(false);
        }
    }
    Ok(probe
        .canonicalize()?
        .ancestors()
        .any(|a| a.join(".git").exists()))
}

fn prepare_dir(dir: &Path) -> Result<(), WalletError> {
    if inside_repository(dir)? {
        return Err(WalletError::InsideRepository(dir.to_owned()));
    }
    if dir.exists() {
        check_private_dir(dir)
    } else {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        Ok(())
    }
}

/// Generates a key, writes `<dir>/wallet.keystore.json` (mode 0600, dir 0700) and returns only the
/// address. Refuses to overwrite an existing keystore and any directory inside a git repository.
pub fn create(dir: &Path, password: &Password) -> Result<Address, WalletError> {
    create_with_cost(dir, password, ScryptCost::STANDARD)
}

pub fn create_with_cost(
    dir: &Path,
    password: &Password,
    cost: ScryptCost,
) -> Result<Address, WalletError> {
    if password.0.len() < MIN_PASSWORD_LEN {
        return Err(WalletError::WeakPassword);
    }
    prepare_dir(dir)?;
    let key = SecretKey::generate()?;
    let json = Zeroizing::new(
        serde_json::to_vec_pretty(&encrypt(&key, password, cost)?)
            .map_err(|_| WalletError::Malformed("serialization"))?,
    );
    let target = keystore_path(dir);
    // A random name means a stale temp file from a crash is never reused or deleted by mistake.
    let tmp = dir.join(format!(
        ".{KEYSTORE_FILE}.{}.tmp",
        hex::encode(random::<8>()?)
    ));
    // From here on `tmp` is a file this call created, so this call alone removes it.
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let linked = (|| {
        f.write_all(&json)?;
        f.sync_all()?;
        // A hard link fails when the target exists, so an existing keystore is never replaced.
        fs::hard_link(&tmp, &target)
    })();
    if let Err(e) = linked {
        let _ = fs::remove_file(&tmp);
        return match e.kind() {
            io::ErrorKind::AlreadyExists => Err(WalletError::KeystoreExists(target)),
            _ => Err(e.into()),
        };
    }
    // The funded key must survive power loss: persist the new name, then the removal of the temp.
    sync_dir(dir)?;
    fs::remove_file(&tmp)?;
    sync_dir(dir)?;
    key.address()
}

fn read_keystore(dir: &Path) -> Result<Keystore, WalletError> {
    let bytes = read_private(&keystore_path(dir), MAX_FILE)?;
    serde_json::from_slice(&bytes).map_err(|_| WalletError::Malformed("json"))
}

/// The address recorded in the keystore, read without decrypting anything.
pub fn stored_address(dir: &Path) -> Result<Address, WalletError> {
    let ks = read_keystore(dir)?;
    Address::from_hex(
        ks.address
            .as_deref()
            .ok_or(WalletError::Malformed("address missing"))?,
    )
}

/// Decrypts the keystore and verifies the derived address equals the stored one.
pub fn unlock(dir: &Path, password: &Password) -> Result<Wallet, WalletError> {
    if inside_repository(dir)? {
        return Err(WalletError::InsideRepository(dir.to_owned()));
    }
    match check_private_dir(dir) {
        Err(WalletError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return Err(WalletError::NotFound(dir.to_owned()));
        }
        other => other?,
    }
    let ks = read_keystore(dir)?;
    let stored = Address::from_hex(
        ks.address
            .as_deref()
            .ok_or(WalletError::Malformed("address missing"))?,
    )?;
    let key = decrypt(&ks, password)?;
    let address = key.address()?;
    if address != stored {
        return Err(WalletError::AddressMismatch);
    }
    Ok(Wallet { key, address })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const KEY_HEX: &str = "7a28b5ba57c53603b0b07b56bba752f7784bf506fa95edc395f5cf6c7514fe9d";

    fn known_key() -> SecretKey {
        let mut bytes = Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(KEY_HEX, &mut *bytes).unwrap();
        SecretKey(bytes)
    }

    #[test]
    fn custom_scrypt_cost_is_clamped_to_the_accepted_range() {
        assert_eq!(ScryptCost::with_log_n(2).0, 10);
        assert_eq!(ScryptCost::with_log_n(30).0, 20);
        assert_eq!(ScryptCost::with_log_n(15).0, 15);
    }

    #[test]
    fn known_key_round_trips_and_never_appears_in_output() {
        let key = known_key();
        let password = Password::from_bytes(b"a long test password".to_vec());
        let ks = encrypt(&key, &password, ScryptCost::with_log_n(10)).unwrap();
        let json = serde_json::to_string(&ks).unwrap();
        let back = decrypt(&ks, &password).unwrap();
        assert_eq!(*back.0, *key.0);
        let wallet = Wallet {
            address: back.address().unwrap(),
            key: back,
        };
        let wrong = decrypt(&ks, &Password::from_bytes(b"another password".to_vec())).unwrap_err();
        for text in [
            json,
            format!("{key:?}"),
            format!("{password:?}"),
            format!("{wallet:?}"),
            format!("{wrong} {wrong:?}"),
        ] {
            assert!(!text.contains(KEY_HEX), "{text}");
            assert!(!text.contains("a long test password"), "{text}");
        }
        assert_eq!(
            wallet.address().to_string(),
            "0x008AeEda4D805471dF9b2A5B0f38A0C3bCBA786b"
        );
    }
}
