#![allow(clippy::unwrap_used)]
//! Keystore behavior: round trip, permissions, refusals, no leaks and a spec test vector.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use live::{
    Password, ScryptCost, WalletError, create, create_with_cost, keystore_path, stored_address,
    unlock,
};

const FAST: ScryptCost = ScryptCost::with_log_n(10);
const PASSWORD: &str = "correct horse battery";

/// A temp dir the keystore will accept as an existing directory (the umask may make it 0775).
fn private_tmp() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    tmp
}

fn pw(s: &str) -> Password {
    Password::from_bytes(s.as_bytes().to_vec())
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn make(dir: &Path) -> live::Address {
    create_with_cost(dir, &pw(PASSWORD), FAST).unwrap()
}

#[test]
fn round_trip_decrypts_to_the_stored_address() {
    let tmp = private_tmp();
    let dir = tmp.path().join("keystore");
    let address = make(&dir);
    assert_eq!(stored_address(&dir).unwrap(), address);
    let wallet = unlock(&dir, &pw(PASSWORD)).unwrap();
    assert_eq!(wallet.address(), address);
    let text = address.to_string();
    assert!(text.starts_with("0x") && text.len() == 42);
}

#[test]
fn file_is_standard_v3_json_with_mode_0600_in_a_0700_dir() {
    let tmp = private_tmp();
    let dir = tmp.path().join("a/keystore");
    let address = make(&dir);
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&keystore_path(&dir)), 0o600);
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(keystore_path(&dir)).unwrap()).unwrap();
    assert_eq!(json["version"], 3);
    assert_eq!(json["crypto"]["cipher"], "aes-128-ctr");
    assert_eq!(json["crypto"]["kdf"], "scrypt");
    assert_eq!(json["crypto"]["kdfparams"]["dklen"], 32);
    assert_eq!(json["address"], hex_of(address.as_bytes()));
    // No temp file is left behind.
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn production_cost_is_scrypt_2_pow_18_r8_p1() {
    let tmp = private_tmp();
    create(tmp.path(), &pw(PASSWORD)).unwrap();
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(keystore_path(tmp.path())).unwrap()).unwrap();
    let p = &json["crypto"]["kdfparams"];
    assert_eq!(
        (p["n"].as_u64(), p["r"].as_u64(), p["p"].as_u64()),
        (Some(262_144), Some(8), Some(1))
    );
}

#[test]
fn wrong_password_fails_without_leaking() {
    let tmp = private_tmp();
    make(tmp.path());
    let wrong = "wrong password entirely";
    let err = unlock(tmp.path(), &pw(wrong)).unwrap_err();
    assert!(matches!(err, WalletError::BadPassword));
    for text in [err.to_string(), format!("{err:?}")] {
        assert!(!text.contains(wrong) && !text.contains(PASSWORD));
    }
}

#[test]
fn refuses_to_overwrite_an_existing_keystore() {
    let tmp = private_tmp();
    let first = make(tmp.path());
    let before = fs::read(keystore_path(tmp.path())).unwrap();
    let err = create_with_cost(tmp.path(), &pw(PASSWORD), FAST).unwrap_err();
    assert!(matches!(err, WalletError::KeystoreExists(_)));
    assert_eq!(fs::read(keystore_path(tmp.path())).unwrap(), before);
    assert_eq!(stored_address(tmp.path()).unwrap(), first);
}

#[test]
fn refuses_a_directory_inside_a_git_repository() {
    let tmp = private_tmp();
    fs::create_dir(tmp.path().join(".git")).unwrap();
    let dir = tmp.path().join("deep/keystore");
    let err = create_with_cost(&dir, &pw(PASSWORD), FAST).unwrap_err();
    assert!(matches!(err, WalletError::InsideRepository(_)));
    assert!(!dir.exists());
}

#[test]
fn refuses_a_short_password_and_a_loose_directory() {
    let tmp = private_tmp();
    let err = create_with_cost(tmp.path(), &pw("short"), FAST).unwrap_err();
    assert!(matches!(err, WalletError::WeakPassword));
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let err = create_with_cost(tmp.path(), &pw(PASSWORD), FAST).unwrap_err();
    assert!(matches!(err, WalletError::InsecurePermissions { .. }));
}

#[test]
fn password_file_must_be_private_and_loses_one_trailing_newline() {
    let tmp = private_tmp();
    let file = tmp.path().join("pw");
    fs::write(&file, format!("{PASSWORD}\n")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let err = Password::from_file(&file).unwrap_err();
    assert!(matches!(err, WalletError::InsecurePermissions { .. }));
    assert!(!err.to_string().contains(PASSWORD));

    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let dir = tmp.path().join("ks");
    make(&dir);
    unlock(&dir, &Password::from_file(&file).unwrap()).unwrap();
}

#[test]
fn unlock_refuses_a_world_readable_keystore_and_a_tampered_address() {
    let tmp = private_tmp();
    make(tmp.path());
    let path = keystore_path(tmp.path());

    let original = fs::read_to_string(&path).unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&original).unwrap();
    json["address"] = "0000000000000000000000000000000000000001".into();
    fs::write(&path, json.to_string()).unwrap();
    let err = unlock(tmp.path(), &pw(PASSWORD)).unwrap_err();
    assert!(matches!(err, WalletError::AddressMismatch));

    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let err = unlock(tmp.path(), &pw(PASSWORD)).unwrap_err();
    assert!(matches!(err, WalletError::InsecurePermissions { .. }));
}

#[test]
fn missing_keystore_is_reported() {
    let tmp = private_tmp();
    assert!(matches!(
        stored_address(tmp.path()),
        Err(WalletError::NotFound(_))
    ));
    assert!(matches!(
        unlock(tmp.path(), &pw(PASSWORD)),
        Err(WalletError::NotFound(_))
    ));
}

/// The scrypt vector from the Web3 Secret Storage specification (password `testpassword`). A
/// keystore in this shape is what MetaMask and geth write and read, so decrypting it with the
/// derived address matching proves interoperability. Only the `address` field is added.
#[test]
fn web3_secret_storage_spec_vector_decrypts_to_the_known_address() {
    const KEY_HEX: &str = "7a28b5ba57c53603b0b07b56bba752f7784bf506fa95edc395f5cf6c7514fe9d";
    let tmp = private_tmp();
    let path = keystore_path(tmp.path());
    fs::write(
        &path,
        r#"{
  "address": "008aeeda4d805471df9b2a5b0f38a0c3bcba786b",
  "crypto": {
    "cipher": "aes-128-ctr",
    "cipherparams": { "iv": "83dbcc02d8ccb40e466191a123791e0e" },
    "ciphertext": "d172bf743a674da9cdad04534d56926ef8358534d458fffccd4e6ad2fbde479c",
    "kdf": "scrypt",
    "kdfparams": {
      "dklen": 32, "n": 262144, "r": 1, "p": 8,
      "salt": "ab0c7876052600dd703518d6fc3fe8984592145b591fc8fb5c6d43190334ba19"
    },
    "mac": "2103ac29920d71da29f15d75b4a16dbe95cfd7ff8faea1056c33131d846e3097"
  },
  "id": "3198bc9c-6672-5ab3-d995-4942343ae5b6",
  "version": 3
}"#,
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let wallet = unlock(tmp.path(), &pw("testpassword")).unwrap();
    assert_eq!(
        wallet.address().to_string(),
        "0x008AeEda4D805471dF9b2A5B0f38A0C3bCBA786b"
    );
    assert_eq!(wallet.address().to_string().len(), 42);
    // The unlocked wallet never formats its key.
    assert!(!format!("{wallet:?}").contains(KEY_HEX));
    let err = unlock(tmp.path(), &pw("wrong password")).unwrap_err();
    assert!(!format!("{err:?}{err}").contains(KEY_HEX));
}

fn edit_json(dir: &Path, edit: impl FnOnce(&mut serde_json::Value)) {
    let path = keystore_path(dir);
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    edit(&mut json);
    fs::write(&path, json.to_string()).unwrap(); // keeps the existing 0600 mode
}

fn flip_first_hex_digit(value: &mut serde_json::Value) {
    let s = value.as_str().unwrap();
    let first = if s.starts_with('0') { '1' } else { '0' };
    *value = format!("{first}{}", &s[1..]).into();
}

#[test]
fn tampered_ciphertext_or_mac_is_a_bad_password() {
    let tmp = private_tmp();
    make(tmp.path());
    edit_json(tmp.path(), |j| {
        flip_first_hex_digit(&mut j["crypto"]["ciphertext"])
    });
    assert!(matches!(
        unlock(tmp.path(), &pw(PASSWORD)),
        Err(WalletError::BadPassword)
    ));

    let tmp = private_tmp();
    make(tmp.path());
    edit_json(tmp.path(), |j| {
        flip_first_hex_digit(&mut j["crypto"]["mac"])
    });
    assert!(matches!(
        unlock(tmp.path(), &pw(PASSWORD)),
        Err(WalletError::BadPassword)
    ));
}

fn unlock_after(edit: impl FnOnce(&mut serde_json::Value)) -> WalletError {
    let tmp = private_tmp();
    make(tmp.path());
    edit_json(tmp.path(), edit);
    unlock(tmp.path(), &pw(PASSWORD)).unwrap_err()
}

#[test]
fn unsupported_version_cipher_kdf_and_dklen_are_refused() {
    let cases: [(&str, serde_json::Value); 4] = [
        ("version", 2.into()),
        ("cipher", "aes-256-ctr".into()),
        ("kdf", "pbkdf2".into()),
        ("dklen", 64.into()),
    ];
    for (field, value) in cases {
        let err = unlock_after(|j| match field {
            "version" => j["version"] = value,
            "cipher" => j["crypto"]["cipher"] = value,
            "kdf" => j["crypto"]["kdf"] = value,
            _ => j["crypto"]["kdfparams"]["dklen"] = value,
        });
        assert!(
            matches!(err, WalletError::Unsupported(_)),
            "{field}: {err:?}"
        );
    }
}

#[test]
fn wrong_iv_and_ciphertext_lengths_are_malformed() {
    let err = unlock_after(|j| j["crypto"]["cipherparams"]["iv"] = "00".repeat(8).into());
    assert!(matches!(err, WalletError::Malformed("iv")), "{err:?}");
    let err = unlock_after(|j| j["crypto"]["ciphertext"] = "00".repeat(31).into());
    assert!(
        matches!(err, WalletError::Malformed("ciphertext length")),
        "{err:?}"
    );
}

#[test]
fn out_of_range_scrypt_parameters_are_refused_before_any_work() {
    let cases: [(&str, serde_json::Value); 6] = [
        ("n", 512.into()),
        ("n", (1u64 << 21).into()),
        ("r", 9.into()),
        ("p", 17.into()),
        ("p", 0.into()),
        ("salt", "00".repeat(8).into()),
    ];
    for (field, value) in cases {
        let err = unlock_after(|j| j["crypto"]["kdfparams"][field] = value);
        assert!(
            matches!(err, WalletError::Unsupported("scrypt parameters")),
            "{field}: {err:?}"
        );
    }
    let err = unlock_after(|j| j["crypto"]["kdfparams"]["n"] = 1000.into());
    assert!(matches!(err, WalletError::Malformed(_)), "{err:?}");
}

#[test]
fn a_git_file_marks_a_worktree_and_blocks_create_and_unlock() {
    let tmp = private_tmp();
    let ks = tmp.path().join("ks");
    make(&ks);
    fs::write(
        tmp.path().join(".git"),
        "gitdir: /elsewhere/.git/worktrees/x\n",
    )
    .unwrap();
    assert!(matches!(
        unlock(&ks, &pw(PASSWORD)),
        Err(WalletError::InsideRepository(_))
    ));
    let other = tmp.path().join("other");
    let err = create_with_cost(&other, &pw(PASSWORD), FAST).unwrap_err();
    assert!(matches!(err, WalletError::InsideRepository(_)));
    assert!(!other.exists());
}

#[test]
fn symlinked_password_file_and_keystore_are_refused() {
    let tmp = private_tmp();
    let real_pw = tmp.path().join("real-pw");
    fs::write(&real_pw, PASSWORD).unwrap();
    fs::set_permissions(&real_pw, fs::Permissions::from_mode(0o600)).unwrap();
    let link_pw = tmp.path().join("link-pw");
    std::os::unix::fs::symlink(&real_pw, &link_pw).unwrap();
    assert!(matches!(
        Password::from_file(&link_pw),
        Err(WalletError::NotRegular(_))
    ));

    let ks = tmp.path().join("ks");
    make(&ks);
    let real = ks.join("real.json");
    fs::rename(keystore_path(&ks), &real).unwrap();
    std::os::unix::fs::symlink(&real, keystore_path(&ks)).unwrap();
    assert!(matches!(
        unlock(&ks, &pw(PASSWORD)),
        Err(WalletError::NotRegular(_))
    ));
    assert!(matches!(
        stored_address(&ks),
        Err(WalletError::NotRegular(_))
    ));
}

#[test]
fn password_and_keystore_must_be_regular_files() {
    let tmp = private_tmp();
    assert!(matches!(
        Password::from_file(tmp.path()),
        Err(WalletError::NotRegular(_))
    ));
    assert!(matches!(
        Password::from_file(&tmp.path().join("missing")),
        Err(WalletError::NotFound(_))
    ));
}

#[test]
fn unlock_refuses_a_loose_keystore_directory() {
    let tmp = private_tmp();
    make(tmp.path());
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let err = unlock(tmp.path(), &pw(PASSWORD)).unwrap_err();
    assert!(
        matches!(err, WalletError::InsecurePermissions { .. }),
        "{err:?}"
    );
}

#[test]
fn stale_temp_files_are_left_alone_and_do_not_block_create() {
    let tmp = private_tmp();
    let stale = [
        tmp.path().join(".wallet.keystore.json.tmp"),
        tmp.path()
            .join(".wallet.keystore.json.0000000000000000.tmp"),
    ];
    for s in &stale {
        fs::write(s, "stale").unwrap();
    }
    make(tmp.path());
    for s in &stale {
        assert_eq!(fs::read_to_string(s).unwrap(), "stale");
    }
    // The keystore and the two stale files, nothing else.
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 3);
}

#[test]
fn two_keystores_never_share_salt_iv_or_id() {
    let (a, b) = (private_tmp(), private_tmp());
    make(a.path());
    make(b.path());
    let read = |d: &Path| -> serde_json::Value {
        serde_json::from_slice(&fs::read(keystore_path(d)).unwrap()).unwrap()
    };
    let (a, b) = (read(a.path()), read(b.path()));
    assert_ne!(
        a["crypto"]["kdfparams"]["salt"],
        b["crypto"]["kdfparams"]["salt"]
    );
    assert_ne!(
        a["crypto"]["cipherparams"]["iv"],
        b["crypto"]["cipherparams"]["iv"]
    );
    assert_ne!(a["id"], b["id"]);
    assert_ne!(a["address"], b["address"]);
    let id = a["id"].as_str().unwrap();
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4");
}
