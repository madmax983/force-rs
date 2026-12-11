//! The JWT private key file for the nightly live-contract run.

use std::path::Path;

use smop::prelude::*;

use crate::gha;

/// Where the live-contract run keeps the JWT key.
pub const KEY_PATH: &str = "/tmp/jwt_live_key.pem";

/// Expands backslash escapes as `printf '%b'` does, so a PEM stored in a
/// secret with literal `\n` sequences becomes a real multi-line key.
///
/// Handles `\\ \a \b \e \f \n \r \t \v`, `\0nnn` octal and `\c` (stop).
/// Any other escape is kept as written.
pub fn unescape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            None | Some('\\') => out.push('\\'),
            Some('a') => out.push('\u{7}'),
            Some('b') => out.push('\u{8}'),
            Some('e') => out.push('\u{1b}'),
            Some('f') => out.push('\u{c}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('v') => out.push('\u{b}'),
            Some('c') => break,
            Some('0') => {
                let mut value = 0u32;
                for _ in 0..3 {
                    match chars.peek().and_then(|d| d.to_digit(8)) {
                        Some(digit) => {
                            value = value * 8 + digit;
                            chars.next();
                        }
                        None => break,
                    }
                }
                out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

/// Writes `SF_JWT_PRIVATE_KEY` to `path` (owner-only on Unix) and exports
/// `SF_JWT_PRIVATE_KEY_PATH` for the later steps. Never prints the key.
///
/// # Errors
///
/// The secret is empty, or the file cannot be written.
pub fn write_key(path: &Path) -> Result<()> {
    write_key_from(
        &std::env::var("SF_JWT_PRIVATE_KEY").unwrap_or_default(),
        path,
    )
}

/// [`write_key`] with the secret passed in.
fn write_key_from(key: &str, path: &Path) -> Result<()> {
    ensure!(
        !key.is_empty(),
        "SF_JWT_PRIVATE_KEY secret is required when SF_JWT_CLIENT_ID is set"
    );
    write_private(path, &unescape(key))?;
    gha::set_env("SF_JWT_PRIVATE_KEY_PATH", &path.display().to_string())
}

/// Writes `contents` to a file only its owner can read.
fn write_private(path: &Path, contents: &str) -> Result<()> {
    fs::remove_if_exists(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    std::io::Write::write_all(&mut file, contents.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Removes the key file; a missing file is fine.
///
/// # Errors
///
/// The file exists but cannot be removed.
pub fn remove_key(path: &Path) -> Result<()> {
    fs::remove_if_exists(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescape_expands_printf_b_escapes() {
        assert_eq!(
            unescape(r"-----BEGIN-----\nAAA\n-----END-----"),
            "-----BEGIN-----\nAAA\n-----END-----"
        );
        assert_eq!(unescape(r"a\\b\tc\rd"), "a\\b\tc\rd");
        assert_eq!(unescape(r"\a\b\e\f\v"), "\u{7}\u{8}\u{1b}\u{c}\u{b}");
        assert_eq!(unescape(r"\0101\0"), "A\0");
        assert_eq!(unescape(r"keep\q"), r"keep\q");
        assert_eq!(unescape("trail\\"), "trail\\");
        assert_eq!(unescape(r"stop\chere"), "stop");
        assert_eq!(unescape("real\nnewline"), "real\nnewline");
    }

    #[test]
    fn write_key_requires_the_secret() -> Result<()> {
        let dir = fs::temp_dir()?;
        let path = dir.path().join("key.pem");
        assert!(write_key_from("", &path).is_err());
        assert!(!path.exists());
        write_key_from(r"line1\nline2", &path)?;
        assert_eq!(fs::read_string(&path)?, "line1\nline2");
        Ok(())
    }

    #[test]
    fn write_private_then_remove() -> Result<()> {
        let dir = fs::temp_dir()?;
        let path = dir.path().join("key.pem");
        write_private(&path, "old")?;
        write_private(&path, "secret\n")?;
        assert_eq!(fs::read_string(&path)?, "secret\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        remove_key(&path)?;
        assert!(!path.exists());
        remove_key(&path)
    }
}
