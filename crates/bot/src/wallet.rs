//! `cryptobot wallet new|address|check`: the bot's own keystore wallet (feature `live` only).
//!
//! Output is the public address and nothing else. The password comes from a hidden terminal
//! prompt or from a private file, never from an argument.

use std::error::Error;
use std::path::PathBuf;

use clap::{Args, Subcommand};
use live::Password;

const PASSWORD_FILE_ENV: &str = "CRYPTOBOT_KEYSTORE_PASSWORD_FILE";

#[derive(Subcommand)]
pub enum WalletAction {
    /// Generate a key into a new encrypted keystore and print its address (never overwrites)
    New(NewArgs),
    /// Print the keystore's address without decrypting it
    Address(DirArgs),
    /// Decrypt the keystore, verify the derived address matches the stored one and print it
    Check(UnlockArgs),
}

#[derive(Args)]
pub struct DirArgs {
    /// Defaults to ~/.config/cryptobot/keystore
    #[arg(long)]
    keystore_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct NewArgs {
    #[command(flatten)]
    dir: DirArgs,
    /// File holding the new password (mode 0600); default $CRYPTOBOT_KEYSTORE_PASSWORD_FILE, else
    /// a hidden prompt
    #[arg(long)]
    password_file: Option<PathBuf>,
}

fn keystore_dir(args: &DirArgs) -> Result<PathBuf, Box<dyn Error>> {
    args.keystore_dir
        .clone()
        .or_else(live::default_keystore_dir)
        .ok_or_else(|| "cannot find the home directory; pass --keystore-dir".into())
}

fn password_file(arg: &Option<PathBuf>) -> Option<PathBuf> {
    arg.clone().or_else(|| {
        std::env::var_os(PASSWORD_FILE_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
}

/// Keystore location and password source of a command that needs the decrypted wallet.
#[derive(Args)]
pub struct UnlockArgs {
    #[command(flatten)]
    dir: DirArgs,
    /// File holding the password (mode 0600); default $CRYPTOBOT_KEYSTORE_PASSWORD_FILE, else
    /// a hidden prompt
    #[arg(long)]
    password_file: Option<PathBuf>,
}

/// Decrypts the bot wallet (`live approve`, `live cancel`).
pub fn unlock(args: &UnlockArgs) -> Result<live::Wallet, Box<dyn Error>> {
    let password = match password_file(&args.password_file) {
        Some(f) => Password::from_file(&f)?,
        None => Password::prompt("Keystore password: ")?,
    };
    Ok(live::unlock(&keystore_dir(&args.dir)?, &password)?)
}

pub fn run(action: WalletAction) -> Result<(), Box<dyn Error>> {
    match action {
        WalletAction::New(a) => {
            let password = match password_file(&a.password_file) {
                Some(f) => Password::from_file(&f)?,
                None => Password::prompt_new()?,
            };
            println!("{}", live::create(&keystore_dir(&a.dir)?, &password)?);
        }
        WalletAction::Address(a) => println!("{}", live::stored_address(&keystore_dir(&a)?)?),
        WalletAction::Check(a) => println!("{}", unlock(&a)?.address()),
    }
    Ok(())
}
