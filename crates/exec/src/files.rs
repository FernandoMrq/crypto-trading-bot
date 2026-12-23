//! Reading files another process writes: regular files only, and never more than a cap.

use std::fs::File;
use std::io::{Error, ErrorKind, Read};
use std::path::Path;

/// Opens `path` if it is a regular file, or a link to one.
pub fn open_regular(path: &Path) -> std::io::Result<File> {
    // Checked before opening: opening a FIFO waits for someone to write to it.
    if !std::fs::metadata(path)?.is_file() {
        return Err(Error::new(ErrorKind::InvalidData, "not a regular file"));
    }
    File::open(path)
}

/// The whole of `path`; an error when it holds more than `cap` bytes.
pub fn read_regular(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path)?
        .take(cap.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        let why = format!("larger than {cap} bytes");
        return Err(Error::new(ErrorKind::InvalidData, why));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn only_a_regular_file_within_the_cap_is_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "12345").unwrap();

        assert_eq!(read_regular(&path, 5).unwrap(), b"12345");
        assert!(read_regular(&path, 4).is_err());
        assert!(read_regular(dir.path(), 5).is_err());
        let missing = read_regular(&dir.path().join("none"), 5).unwrap_err();
        assert_eq!(missing.kind(), ErrorKind::NotFound);
        #[cfg(unix)]
        {
            // Never ends and reports no length.
            let zero = dir.path().join("zero");
            std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
            assert!(read_regular(&zero, 5).is_err());
            // Nobody writes to it, so opening it would never return.
            let pipe = dir.path().join("pipe");
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            assert!(made.unwrap().success());
            assert!(read_regular(&pipe, 5).is_err());
        }
    }
}
