//! Zip helpers for Metadata API packages.
//!
//! [`zip_dir`] packs a source directory (with `package.xml` at its root for a
//! single-package deploy). [`unzip_to_dir`] and [`read_entries`] unpack a
//! retrieved zip. Unpacking refuses entries that would escape the target
//! directory ("zip slip") and symlinks, and stops at [`UnzipLimits`] measured
//! on the bytes actually decompressed, not on sizes the zip claims.
//!
//! These functions do blocking file I/O. In async code, call them from
//! `tokio::task::spawn_blocking` for large packages.

use crate::error::{ForceError, Result};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

/// Bounds for unpacking a zip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnzipLimits {
    /// Most entries accepted. Salesforce retrieves at most 10,000 files.
    pub max_entries: usize,
    /// Most decompressed bytes in total. Salesforce retrieves at most about
    /// 400 MB uncompressed.
    pub max_total_bytes: u64,
}

impl Default for UnzipLimits {
    fn default() -> Self {
        Self {
            max_entries: 20_000,
            max_total_bytes: 1024 * 1024 * 1024,
        }
    }
}

fn zip_err(e: impl std::fmt::Display) -> ForceError {
    ForceError::InvalidInput(format!("invalid zip: {e}"))
}

/// Checks an archive path: relative, `/`-separated, no `..`, not empty.
fn checked_entry_name(name: &str) -> Result<()> {
    let bad = name.is_empty()
        || name.starts_with('/')
        || name.contains('\\')
        || name.split('/').any(|seg| seg == ".." || seg == ".")
        || Path::new(name)
            .components()
            .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir));
    if bad {
        Err(ForceError::InvalidInput(format!(
            "invalid zip entry name: {name:?}"
        )))
    } else {
        Ok(())
    }
}

/// Builds a deflate-compressed zip from `(path, contents)` pairs.
///
/// Paths are archive paths like `classes/Foo.cls`, in the order given.
///
/// # Errors
///
/// Returns [`ForceError::InvalidInput`] for an absolute path, a path with
/// `..`, `.` or `\`, or a duplicate path.
pub fn zip_entries<I, S, B>(entries: I) -> Result<Vec<u8>>
where
    I: IntoIterator<Item = (S, B)>,
    S: AsRef<str>,
    B: AsRef<[u8]>,
{
    let mut writer = ::zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = ::zip::write::SimpleFileOptions::default()
        .compression_method(::zip::CompressionMethod::Deflated);
    let mut seen = std::collections::HashSet::new();
    for (name, data) in entries {
        let name = name.as_ref();
        checked_entry_name(name)?;
        if !seen.insert(name.to_string()) {
            return Err(ForceError::InvalidInput(format!(
                "duplicate zip entry: {name:?}"
            )));
        }
        writer.start_file(name, options).map_err(zip_err)?;
        writer.write_all(data.as_ref())?;
    }
    Ok(writer.finish().map_err(zip_err)?.into_inner())
}

/// Recursively collects regular files under `dir`, sorted, as archive paths.
fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_files(root, &path, out)?;
        } else if kind.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| ForceError::InvalidInput(format!("path outside zip root: {e}")))?;
            let name = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push((name, path));
        }
        // Symlinks and other special files are skipped.
    }
    Ok(())
}

/// Zips every regular file under `dir`, with paths relative to `dir`.
///
/// Entries are sorted, so the same tree gives the same zip. Symlinks are
/// skipped.
///
/// # Errors
///
/// Returns an I/O error if the directory cannot be read.
pub fn zip_dir(dir: impl AsRef<Path>) -> Result<Vec<u8>> {
    let root = dir.as_ref();
    let mut files = Vec::new();
    collect_files(root, root, &mut files)?;
    let mut loaded = Vec::with_capacity(files.len());
    for (name, path) in files {
        loaded.push((name, std::fs::read(&path)?));
    }
    zip_entries(loaded)
}

/// Visits each file entry of a zip within `limits`.
fn for_each_entry(
    bytes: &[u8],
    limits: UnzipLimits,
    mut visit: impl FnMut(&str, Vec<u8>) -> Result<()>,
) -> Result<()> {
    let mut archive = ::zip::ZipArchive::new(Cursor::new(bytes)).map_err(zip_err)?;
    if archive.len() > limits.max_entries {
        return Err(ForceError::InvalidInput(format!(
            "zip has {} entries, more than the limit of {}",
            archive.len(),
            limits.max_entries
        )));
    }
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(zip_err)?;
        if file.is_dir() {
            continue;
        }
        if file.is_symlink() {
            return Err(ForceError::InvalidInput(format!(
                "zip entry {:?} is a symlink",
                file.name()
            )));
        }
        let name = file.name().to_string();
        checked_entry_name(&name)?;
        if file.enclosed_name().is_none() {
            return Err(ForceError::InvalidInput(format!(
                "zip entry {name:?} escapes the target directory"
            )));
        }
        // Read at most one byte past the remaining budget, so a lying size
        // header cannot make us inflate unbounded data.
        let remaining = limits.max_total_bytes.saturating_sub(total);
        let mut data = Vec::new();
        (&mut file)
            .take(remaining.saturating_add(1))
            .read_to_end(&mut data)?;
        total = total.saturating_add(data.len() as u64);
        if total > limits.max_total_bytes {
            return Err(ForceError::InvalidInput(format!(
                "zip expands past the limit of {} bytes",
                limits.max_total_bytes
            )));
        }
        visit(&name, data)?;
    }
    Ok(())
}

/// Reads every file entry of a zip into memory as `(archive path, bytes)`.
///
/// # Errors
///
/// Returns [`ForceError::InvalidInput`] for a corrupt zip, an unsafe entry
/// path, a symlink, or a zip past `limits`.
pub fn read_entries(bytes: &[u8], limits: UnzipLimits) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    for_each_entry(bytes, limits, |name, data| {
        out.push((name.to_string(), data));
        Ok(())
    })?;
    Ok(out)
}

/// Unpacks a zip under `dir`, creating directories as needed.
///
/// Returns the written file paths. Existing files are overwritten.
///
/// # Errors
///
/// As [`read_entries`], plus I/O errors while writing.
pub fn unzip_to_dir(
    bytes: &[u8],
    dir: impl AsRef<Path>,
    limits: UnzipLimits,
) -> Result<Vec<PathBuf>> {
    let root = dir.as_ref();
    std::fs::create_dir_all(root)?;
    let mut written = Vec::new();
    for_each_entry(bytes, limits, |name, data| {
        written.push(write_entry(root, name, &data)?);
        Ok(())
    })?;
    Ok(written)
}

/// Writes one checked entry under `root` without following symlinks.
///
/// Each path component below `root` is inspected with `symlink_metadata`:
/// a symlink is refused, a missing directory is created, and an existing
/// regular file at the target is removed. The file is then opened with
/// `create_new`, which fails rather than follow a symlink planted since the
/// check.
fn write_entry(root: &Path, name: &str, data: &[u8]) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let last = parts.peek().is_none();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(ForceError::InvalidInput(format!(
                    "refusing to write zip entry {name:?} through symlink {}",
                    path.display()
                )));
            }
            Ok(_) if last => std::fs::remove_file(&path)?,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !last {
                    std::fs::create_dir(&path)?;
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(data)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::must::Must;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "force-md-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&p).must();
        p
    }

    #[test]
    fn entries_round_trip() {
        let z = zip_entries([
            ("package.xml", b"<Package/>".as_slice()),
            ("classes/A.cls", b"public class A {}"),
        ])
        .must();
        let back = read_entries(&z, UnzipLimits::default()).must();
        assert_eq!(back[0], ("package.xml".to_string(), b"<Package/>".to_vec()));
        assert_eq!(back[1].0, "classes/A.cls");
    }

    #[test]
    fn rejects_bad_names_and_duplicates() {
        for bad in ["", "/abs", "../x", "a/../b", "a\\b", "./a"] {
            assert!(zip_entries([(bad, b"x")]).is_err(), "{bad:?}");
        }
        assert!(zip_entries([("a", b"1"), ("a", b"2")]).is_err());
    }

    #[test]
    fn dir_round_trip_is_sorted_and_relative() {
        let src = tmp("src");
        std::fs::create_dir_all(src.join("classes")).must();
        std::fs::write(src.join("package.xml"), "<Package/>").must();
        std::fs::write(src.join("classes/B.cls"), "b").must();
        std::fs::write(src.join("classes/A.cls"), "a").must();
        let z = zip_dir(&src).must();
        let names: Vec<String> = read_entries(&z, UnzipLimits::default())
            .must()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, vec!["classes/A.cls", "classes/B.cls", "package.xml"]);

        let dst = tmp("dst");
        let written = unzip_to_dir(&z, &dst, UnzipLimits::default()).must();
        assert_eq!(written.len(), 3);
        assert_eq!(
            std::fs::read_to_string(dst.join("classes/A.cls")).must(),
            "a"
        );
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
    }

    /// Builds a zip whose entry name escapes the root, bypassing our writer checks.
    fn raw_zip(name: &str, data: &[u8]) -> Vec<u8> {
        let mut w = ::zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file(name, ::zip::write::SimpleFileOptions::default())
            .must();
        w.write_all(data).must();
        w.finish().must().into_inner()
    }

    #[test]
    fn refuses_zip_slip() {
        let dst = tmp("slip");
        for evil in ["../evil.txt", "/etc/evil", "a/../../evil"] {
            let z = raw_zip(evil, b"x");
            assert!(
                unzip_to_dir(&z, &dst, UnzipLimits::default()).is_err(),
                "{evil}"
            );
        }
        assert!(!dst.parent().must().join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_write_through_an_existing_directory_symlink() {
        let dst = tmp("symdir");
        let outside = tmp("symdir-outside");
        std::os::unix::fs::symlink(&outside, dst.join("classes")).must();
        let z = zip_entries([("classes/A.cls", b"x".as_slice())]).must();
        assert!(unzip_to_dir(&z, &dst, UnzipLimits::default()).is_err());
        assert!(!outside.join("A.cls").exists());
        let _ = std::fs::remove_dir_all(&dst);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_write_through_an_existing_file_symlink() {
        let dst = tmp("symfile");
        let outside = tmp("symfile-outside");
        std::fs::write(outside.join("victim"), "keep").must();
        std::os::unix::fs::symlink(outside.join("victim"), dst.join("A.cls")).must();
        let z = zip_entries([("A.cls", b"x".as_slice())]).must();
        assert!(unzip_to_dir(&z, &dst, UnzipLimits::default()).is_err());
        assert_eq!(
            std::fs::read_to_string(outside.join("victim")).must(),
            "keep"
        );
        let _ = std::fs::remove_dir_all(&dst);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn overwrites_an_existing_regular_file() {
        let dst = tmp("overwrite");
        std::fs::create_dir_all(dst.join("classes")).must();
        std::fs::write(dst.join("classes/A.cls"), "old").must();
        let z = zip_entries([("classes/A.cls", b"new".as_slice())]).must();
        unzip_to_dir(&z, &dst, UnzipLimits::default()).must();
        assert_eq!(
            std::fs::read_to_string(dst.join("classes/A.cls")).must(),
            "new"
        );
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[test]
    fn enforces_limits_on_real_bytes() {
        let big = vec![0u8; 100_000];
        let z = zip_entries([("a", big.as_slice()), ("b", big.as_slice())]).must();
        let tight = UnzipLimits {
            max_entries: 10,
            max_total_bytes: 150_000,
        };
        assert!(read_entries(&z, tight).is_err());
        let few = UnzipLimits {
            max_entries: 1,
            max_total_bytes: u64::MAX,
        };
        assert!(read_entries(&z, few).is_err());
        assert!(read_entries(b"not a zip", UnzipLimits::default()).is_err());
    }

    proptest::proptest! {
        /// Any set of safe names round-trips with its contents.
        #[test]
        fn prop_round_trip(files in proptest::collection::btree_map("[a-z]{1,8}(/[a-z]{1,8}){0,2}", proptest::collection::vec(proptest::num::u8::ANY, 0..64), 0..8)) {
            // Drop names that are a prefix directory of another name.
            let names: Vec<&String> = files.keys().collect();
            let files: Vec<(String, Vec<u8>)> = files.iter()
                .filter(|(k, _)| !names.iter().any(|o| o.starts_with(&format!("{k}/"))))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let z = zip_entries(files.iter().map(|(k, v)| (k.as_str(), v.as_slice()))).must();
            let back = read_entries(&z, UnzipLimits::default()).must();
            proptest::prop_assert_eq!(back, files);
        }
    }
}
