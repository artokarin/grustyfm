// SPDX-License-Identifier: GPL-3.0-or-later

//! Checksums: the algorithms offered, a file's digest, what is pasted as the one expected,
//! and the lists `sha256sum` and its kin write and read.
//!
//! The digests are GLib's (`GChecksum`), which has all four algorithms, so no crate of
//! hashes is needed. Everything here but [`of_file`] is a pure function: the window that
//! shows the results is [`crate::app::checksum_window`].

use gtk::{gio, glib};
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// How much is read at a time: the copy's own block.
const BLOCK: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Algorithm {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Algorithm {
    /// In the order the window offers them.
    pub(crate) const ALL: [Algorithm; 4] = [Self::Md5, Self::Sha1, Self::Sha256, Self::Sha512];

    fn checksum_type(self) -> glib::ChecksumType {
        match self {
            Self::Md5 => glib::ChecksumType::Md5,
            Self::Sha1 => glib::ChecksumType::Sha1,
            Self::Sha256 => glib::ChecksumType::Sha256,
            Self::Sha512 => glib::ChecksumType::Sha512,
        }
    }

    /// How many hex digits a digest has — which, among these four, tells them apart.
    pub(crate) fn hex_len(self) -> usize {
        match self {
            Self::Md5 => 32,
            Self::Sha1 => 40,
            Self::Sha256 => 64,
            Self::Sha512 => 128,
        }
    }

    pub(crate) fn from_hex_len(len: usize) -> Option<Self> {
        Self::ALL.into_iter().find(|algorithm| algorithm.hex_len() == len)
    }

    /// The name in the settings, and the extension of a list of its digests.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|algorithm| algorithm.id() == id)
    }

    /// As the algorithm is written in prose. Not translated: these are names.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA-1",
            Self::Sha256 => "SHA-256",
            Self::Sha512 => "SHA-512",
        }
    }

    /// The tag of a BSD-style line, `SHA256 (name) = …`, as `sha256sum --tag` writes it.
    fn bsd_tag(self) -> &'static str {
        match self {
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA1",
            Self::Sha256 => "SHA256",
            Self::Sha512 => "SHA512",
        }
    }

    /// A tag as written by hand too: `sha256`, `SHA-256`.
    fn from_tag(tag: &str) -> Option<Self> {
        let tag = tag.replace('-', "");
        Self::ALL.into_iter().find(|algorithm| algorithm.bsd_tag().eq_ignore_ascii_case(&tag))
    }
}

/// What a read asks after each block, handed the bytes it read: `true` stops it there, with
/// the error a cancellation gives ([`stopped`]). The MD5 pass after a copy parks a pause in
/// it, inside a file, and takes a cancellation: between files only, a 60 GB image read
/// twice over held "Cancelling..." for tens of minutes.
pub(crate) type Stop<'a> = &'a mut dyn FnMut(u64) -> bool;

/// A read that is not stopped but by its `Cancellable`.
fn never(_: u64) -> bool {
    false
}

/// The error a read stopped by its [`Stop`] ends in: a cancellation's, which
/// [`crate::gfile::is_cancelled`] knows.
fn stopped() -> io::Error {
    crate::gfile::to_io(glib::Error::new(gio::IOErrorEnum::Cancelled, "Stopped"))
}

/// The digest of everything `reader` gives, in lower-case hex, adding to `done` as the
/// bytes go by. A cancelled read is an error like any other; the caller tells it apart.
#[cfg(test)]
fn digest(reader: &mut impl Read, algorithm: Algorithm, done: &AtomicU64) -> io::Result<String> {
    digest_through(reader, &mut vec![0u8; BLOCK], false, algorithm, done, &mut never)
}

/// The digest of everything `reader` gives, in lower-case hex, read into `block`: `done`
/// counts the bytes as they go by, and `stop` is asked after each block ([`Stop`]). `direct`
/// says the reader is past the page cache: a read there that comes back short is the end
/// of the file, and is not followed by another, at an offset `O_DIRECT` would refuse.
fn digest_through(
    reader: &mut impl Read,
    block: &mut [u8],
    direct: bool,
    algorithm: Algorithm,
    done: &AtomicU64,
    stop: Stop,
) -> io::Result<String> {
    let mut checksum =
        glib::Checksum::new(algorithm.checksum_type()).expect("GLib knows every algorithm offered");
    loop {
        let read = match reader.read(block) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        checksum.update(&block[..read]);
        done.fetch_add(read as u64, Ordering::Relaxed);
        if stop(read as u64) {
            return Err(stopped());
        }
        if direct && read < block.len() {
            break;
        }
    }
    Ok(checksum.string().unwrap_or_default())
}

/// The digest of the file at `path`, read through GIO — so on a server, a phone or in an
/// archive as well — with the `Cancellable` on every read.
pub(crate) fn of_file(
    path: &Path,
    algorithm: Algorithm,
    done: &AtomicU64,
    cancellable: &gio::Cancellable,
) -> io::Result<String> {
    of_file_stopping(path, algorithm, done, cancellable, &mut never)
}

/// [`of_file`], asking `stop` after each block.
pub(crate) fn of_file_stopping(
    path: &Path,
    algorithm: Algorithm,
    done: &AtomicU64,
    cancellable: &gio::Cancellable,
    stop: Stop,
) -> io::Result<String> {
    let mut reader = crate::gfile::read(path, cancellable)?;
    digest_through(&mut reader, &mut vec![0u8; BLOCK], false, algorithm, done, stop)
}

/// How [`of_file_from_disk`] read a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reading {
    /// Past the page cache (`O_DIRECT`). The kernel first writes out what of the file is
    /// not on the disk yet, then reads it all from the disk.
    Direct,
    /// The filesystem refuses `O_DIRECT` (tmpfs before Linux 6.6): the file is written out
    /// (`fdatasync`), its pages dropped from the cache (`POSIX_FADV_DONTNEED`), and then read
    /// as any file is.
    Dropped,
    /// By its gvfs backend: there is no page cache of ours between, and what the backend
    /// reads from is its own affair.
    Backend,
}

/// The digest of the file at `path` as the disk holds it, not as the page cache does: what
/// the MD5 pass after a copy reads the copy by. Through the cache it read back the very
/// pages the copy had just written, and checked the copying rather than the disk.
///
/// The disk's own cache may still answer for it; nothing a program does reaches past that.
/// The price is the disk's pace: a copy onto a stick is written out before it is read, and
/// read back as fast as the stick gives it.
pub(crate) fn of_file_from_disk(
    path: &Path,
    algorithm: Algorithm,
    done: &AtomicU64,
    cancellable: &gio::Cancellable,
    stop: Stop,
) -> io::Result<(String, Reading)> {
    let mut reader = crate::gfile::read(path, cancellable)?;
    match reader.descriptor() {
        Some(fd) => of_descriptor(&mut reader, fd, true, algorithm, done, stop),
        None => {
            let mut block = vec![0u8; BLOCK];
            let digest = digest_through(&mut reader, &mut block, false, algorithm, done, stop)?;
            Ok((digest, Reading::Backend))
        }
    }
}

/// [`of_file_from_disk`] for a file of this machine's; `direct` false takes the way a
/// filesystem that refuses `O_DIRECT` leaves, for the tests.
fn of_descriptor(
    reader: &mut crate::gfile::Reader,
    fd: std::os::fd::RawFd,
    direct: bool,
    algorithm: Algorithm,
    done: &AtomicU64,
    stop: Stop,
) -> io::Result<(String, Reading)> {
    if direct && crate::copy_manager::set_direct(fd, true).is_ok() {
        let mut block = crate::gfile::AlignedBuffer::new(BLOCK);
        let digest = digest_through(reader, block.as_mut_slice(), true, algorithm, done, stop)?;
        return Ok((digest, Reading::Direct));
    }
    reader.drop_from_cache()?;
    let digest = digest_through(reader, &mut vec![0u8; BLOCK], false, algorithm, done, stop)?;
    Ok((digest, Reading::Dropped))
}

/// The digest in what was pasted as the expected one: a bare digest, a line of a list in
/// either form, or `sha256:…`. `None` unless it is hex of a length one of the algorithms
/// gives.
pub(crate) fn expected_from(text: &str) -> Option<(Algorithm, String)> {
    let text = text.trim();
    if let Some(entry) = parse_line(text.as_bytes()) {
        return Some((entry.algorithm, entry.digest));
    }
    let first = text.split_whitespace().next()?;
    let (tagged, digest) = match first.split_once(':') {
        Some((tag, digest)) => (Some(Algorithm::from_tag(tag)?), digest),
        None => (None, first),
    };
    let digest = digest.strip_prefix('\\').unwrap_or(digest);
    let algorithm = hex_digest(digest)?;
    if tagged.is_some_and(|tagged| tagged != algorithm) {
        return None;
    }
    Some((algorithm, digest.to_ascii_lowercase()))
}

/// The algorithm a digest of this length is, if it is all hex.
fn hex_digest(text: &str) -> Option<Algorithm> {
    if !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Algorithm::from_hex_len(text.len())
}

/// One line of a list: what the file is called there, and what its digest should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListEntry {
    /// As written: relative to the list's folder, or absolute.
    pub name: PathBuf,
    pub algorithm: Algorithm,
    /// Lower-case hex.
    pub digest: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct List {
    pub entries: Vec<ListEntry>,
    /// Lines that are neither an entry, nor blank, nor a comment, nor a signature's.
    pub not_understood: usize,
}

/// Reads a list in either of the forms coreutils writes — `digest  name` (`*name` for its
/// binary mode) and `SHA256 (name) = digest` — names escaped as it escapes them. Each
/// line's algorithm is its own, by the tag or the length. A signed list's armour is
/// skipped: Fedora's `CHECKSUM` files are clearsigned.
///
/// What `sha256sum --zero` writes ends each line, and so the list, in a zero, with the names as
/// they are. Anywhere else a zero is in no name there can be, and that line is not understood:
/// taken for a part of the name, it ended the thread that read the files, and the window waited
/// for it for good.
pub(crate) fn parse_list(text: &[u8]) -> List {
    let mut list = List::default();
    if let Some(text) = text.strip_suffix(b"\0") {
        for line in text.split(|byte| *byte == 0) {
            match parse_line(line) {
                Some(entry) => list.entries.push(entry),
                None => list.not_understood += 1,
            }
        }
        return list;
    }
    let mut lines =
        text.split(|byte| *byte == b'\n').map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    while let Some(line) = lines.next() {
        if line.starts_with(b"-----BEGIN PGP SIGNED MESSAGE-----") {
            // The armour's headers ("Hash: SHA256") run to the first blank line.
            for header in lines.by_ref() {
                if header.iter().all(u8::is_ascii_whitespace) {
                    break;
                }
            }
            continue;
        }
        if line.starts_with(b"-----BEGIN PGP SIGNATURE-----") {
            for armour in lines.by_ref() {
                if armour.starts_with(b"-----END PGP SIGNATURE-----") {
                    break;
                }
            }
            continue;
        }
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() || trimmed.starts_with(b"#") {
            continue;
        }
        match parse_line(line) {
            Some(entry) => list.entries.push(entry),
            None => list.not_understood += 1,
        }
    }
    list
}

fn parse_line(line: &[u8]) -> Option<ListEntry> {
    if line.contains(&0) {
        return None;
    }
    parse_gnu_line(line).or_else(|| parse_bsd_line(line))
}

/// `digest  name`, `digest *name`; a line beginning with `\` has its name escaped.
fn parse_gnu_line(line: &[u8]) -> Option<ListEntry> {
    let (escaped, line) = match line.strip_prefix(b"\\") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let space = line.iter().position(|byte| *byte == b' ')?;
    let digest = std::str::from_utf8(&line[..space]).ok()?;
    let algorithm = hex_digest(digest)?;
    let rest = &line[space + 1..];
    // The mode: ' ' for text, '*' for binary. A single space and the name straight after
    // it is what some other tools write.
    let name = match rest.first() {
        Some(b' ' | b'*') => &rest[1..],
        _ => rest,
    };
    if name.is_empty() {
        return None;
    }
    let name = if escaped { unescape(name)? } else { name.to_vec() };
    Some(ListEntry {
        name: PathBuf::from(OsStr::from_bytes(&name)),
        algorithm,
        digest: digest.to_ascii_lowercase(),
    })
}

/// `SHA256 (name) = digest`, also with the tag's own escape mark in front.
fn parse_bsd_line(line: &[u8]) -> Option<ListEntry> {
    let (escaped, line) = match line.strip_prefix(b"\\") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let open = find(line, b" (")?;
    let close = rfind(line, b") = ")?;
    // Not past each other, and a name between them.
    if close <= open + 2 {
        return None;
    }
    let algorithm = Algorithm::from_tag(std::str::from_utf8(&line[..open]).ok()?)?;
    let digest = std::str::from_utf8(&line[close + 4..]).ok()?.trim_end();
    if hex_digest(digest)? != algorithm {
        return None;
    }
    let name = &line[open + 2..close];
    let name = if escaped { unescape(name)? } else { name.to_vec() };
    Some(ListEntry {
        name: PathBuf::from(OsStr::from_bytes(&name)),
        algorithm,
        digest: digest.to_ascii_lowercase(),
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|window| window == needle)
}

/// coreutils' escapes: `\\`, `\n`, and `\r` since 9.0. Anything else is not its writing.
fn unescape(name: &[u8]) -> Option<Vec<u8>> {
    let mut plain = Vec::with_capacity(name.len());
    let mut bytes = name.iter();
    while let Some(byte) = bytes.next() {
        if *byte != b'\\' {
            plain.push(*byte);
            continue;
        }
        plain.push(match bytes.next()? {
            b'\\' => b'\\',
            b'n' => b'\n',
            b'r' => b'\r',
            _ => return None,
        });
    }
    Some(plain)
}

/// A list of `digests` in coreutils' own form, `digest  name` a line, which
/// `sha256sum -c` reads back: each name relative to `list_dir`, where the list is to be
/// saved, or whole where it is not under it — the results of a search are in many
/// folders.
pub(crate) fn format_list(digests: &[(PathBuf, String)], list_dir: &Path) -> Vec<u8> {
    let mut text = Vec::new();
    for (path, digest) in digests {
        let name = path.strip_prefix(list_dir).unwrap_or(path).as_os_str().as_bytes();
        let escape = name.iter().any(|byte| matches!(byte, b'\\' | b'\n' | b'\r'));
        if escape {
            text.push(b'\\');
        }
        text.extend_from_slice(digest.as_bytes());
        text.extend_from_slice(b"  ");
        for byte in name {
            match byte {
                b'\\' if escape => text.extend_from_slice(b"\\\\"),
                b'\n' => text.extend_from_slice(b"\\n"),
                b'\r' => text.extend_from_slice(b"\\r"),
                other => text.push(*other),
            }
        }
        text.push(b'\n');
    }
    text
}

/// What a list of digests is called when it is saved: after the file, for one —
/// `ubuntu.iso.sha256`, as distributions name theirs — and after the folder for several,
/// as Total Commander does.
pub(crate) fn list_file_name(one: Option<&str>, folder: &Path, algorithm: Algorithm) -> String {
    let stem = match one {
        Some(name) => name.to_string(),
        None => folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "checksums".to_string()),
    };
    format!("{stem}.{}", algorithm.id())
}

/// Whether a file by this name is a list of digests to check files by: `*.sha256` and
/// the rest, `SHA256SUMS` (Ubuntu's, Debian's), `*-CHECKSUM` (Fedora's), `checksums.txt`.
pub(crate) fn is_list_name(name: &str) -> bool {
    let name = name.to_lowercase();
    let stem = name.strip_suffix(".txt").unwrap_or(&name);
    let extension = Path::new(stem).extension().and_then(OsStr::to_str);
    let tagged = |word: &str| {
        Algorithm::ALL.into_iter().any(|algorithm| {
            let id = algorithm.id();
            word == id
                || word.strip_prefix(id).is_some_and(|suffix| matches!(suffix, "sum" | "sums"))
        })
    };
    tagged(stem)
        || extension.is_some_and(tagged)
        || stem.ends_with("checksum")
        || stem.ends_with("checksums")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::prelude::CancellableExt;

    fn of(text: &[u8], algorithm: Algorithm) -> String {
        digest(&mut &text[..], algorithm, &AtomicU64::new(0)).unwrap()
    }

    /// A read stopped after its first block ends there, as a cancelled one does, having
    /// counted that block; one let go reads to the end and gives the digest it always did.
    #[test]
    fn a_read_stops_inside_a_file_when_asked() {
        let text = vec![7u8; 3 * BLOCK + 10];
        let done = AtomicU64::new(0);
        let mut blocks = 0;
        let mut stop = |_: u64| {
            blocks += 1;
            true
        };
        let error = digest_through(
            &mut &text[..],
            &mut vec![0u8; BLOCK],
            false,
            Algorithm::Md5,
            &done,
            &mut stop,
        )
        .unwrap_err();
        assert!(crate::gfile::is_cancelled(&error), "{error}");
        assert_eq!((blocks, done.load(Ordering::Relaxed)), (1, BLOCK as u64));

        let mut seen = 0;
        let whole = digest_through(
            &mut &text[..],
            &mut vec![0u8; BLOCK],
            false,
            Algorithm::Md5,
            &AtomicU64::new(0),
            &mut |bytes| {
                seen += bytes;
                false
            },
        )
        .unwrap();
        assert_eq!(whole, of(&text, Algorithm::Md5));
        assert_eq!(seen, text.len() as u64);
    }

    /// The test vectors of RFC 1321 and FIPS 180: what every implementation must give.
    #[test]
    fn every_algorithm_gives_the_known_digests() {
        assert_eq!(of(b"", Algorithm::Md5), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(of(b"abc", Algorithm::Md5), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(of(b"abc", Algorithm::Sha1), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            of(b"abc", Algorithm::Sha256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            of(b"abc", Algorithm::Sha512),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        for algorithm in Algorithm::ALL {
            assert_eq!(of(b"abc", algorithm).len(), algorithm.hex_len(), "{algorithm:?}");
        }
    }

    #[test]
    fn a_file_longer_than_a_block_is_read_whole_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big");
        let content = vec![b'x'; BLOCK * 2 + 17];
        std::fs::write(&path, &content).unwrap();
        let done = AtomicU64::new(0);
        assert_eq!(
            of_file(&path, Algorithm::Sha256, &done, &crate::gfile::never()).unwrap(),
            of(&content, Algorithm::Sha256)
        );
        assert_eq!(done.load(Ordering::Relaxed), content.len() as u64);
    }

    #[test]
    fn a_cancelled_read_stops_with_the_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, b"content").unwrap();
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let error = of_file(&path, Algorithm::Md5, &AtomicU64::new(0), &cancellable).unwrap_err();
        assert!(crate::gfile::is_cancelled(&error), "{error:?}");
    }

    /// Read past the cache, a file comes to the same digest whatever its length — the last
    /// block short of the buffer and of the 4096 bytes `O_DIRECT` reads in — and so it does
    /// when the filesystem refuses `O_DIRECT` and the file is dropped from the cache instead.
    #[test]
    fn a_file_read_from_the_disk_gives_the_digest_the_cache_gives() {
        let tmp = tempfile::TempDir::new().unwrap();
        for size in [0, 1, 4096, 4097, BLOCK + 3] {
            let path = tmp.path().join(format!("{size}.bin"));
            let content: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
            std::fs::write(&path, &content).unwrap();
            let cached =
                of_file(&path, Algorithm::Sha256, &AtomicU64::new(0), &crate::gfile::never())
                    .unwrap();

            let done = AtomicU64::new(0);
            let (direct, reading) = of_file_from_disk(
                &path,
                Algorithm::Sha256,
                &done,
                &crate::gfile::never(),
                &mut never,
            )
            .unwrap();
            assert_eq!(direct, cached, "{size} bytes, read {reading:?}");
            // Direct wherever the filesystem takes the flag, as tmpfs does from Linux 6.6.
            let takes_direct = {
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECT)
                    .open(&path)
                    .is_ok()
            };
            let expected = if takes_direct { Reading::Direct } else { Reading::Dropped };
            assert_eq!(reading, expected, "{size} bytes");
            assert_eq!(done.into_inner(), size as u64);

            let nobody = crate::gfile::never();
            let mut reader = crate::gfile::read(&path, &nobody).unwrap();
            let fd = reader.descriptor().unwrap();
            let (dropped, reading) = of_descriptor(
                &mut reader,
                fd,
                false,
                Algorithm::Sha256,
                &AtomicU64::new(0),
                &mut never,
            )
            .unwrap();
            assert_eq!((dropped, reading), (cached, Reading::Dropped), "{size} bytes");
        }
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let error = of_file(
            Path::new("/nowhere/at/all"),
            Algorithm::Md5,
            &AtomicU64::new(0),
            &crate::gfile::never(),
        );
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn the_algorithm_is_known_by_its_length_and_its_id() {
        assert_eq!(Algorithm::from_hex_len(64), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::from_hex_len(96), None);
        for algorithm in Algorithm::ALL {
            assert_eq!(Algorithm::from_id(algorithm.id()), Some(algorithm));
            assert_eq!(Algorithm::from_hex_len(algorithm.hex_len()), Some(algorithm));
        }
        assert_eq!(Algorithm::from_tag("SHA-256"), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::from_tag("md5"), Some(Algorithm::Md5));
    }

    const MD5_ABC: &str = "900150983cd24fb0d6963f7d28e17f72";
    const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn what_is_pasted_is_read_for_its_digest() {
        let md5 = Some((Algorithm::Md5, MD5_ABC.to_string()));
        assert_eq!(expected_from(MD5_ABC), md5);
        assert_eq!(expected_from(&format!("  {}\n", MD5_ABC.to_uppercase())), md5);
        assert_eq!(expected_from(&format!("{MD5_ABC}  ubuntu.iso")), md5);
        assert_eq!(expected_from(&format!("{MD5_ABC} *ubuntu.iso")), md5);
        assert_eq!(expected_from(&format!("MD5 (ubuntu.iso) = {MD5_ABC}")), md5);
        assert_eq!(expected_from(&format!("md5:{MD5_ABC}")), md5);
        assert_eq!(
            expected_from(&format!("sha256:{SHA256_ABC}")),
            Some((Algorithm::Sha256, SHA256_ABC.to_string()))
        );
    }

    #[test]
    fn what_is_not_a_digest_is_not_taken_for_one() {
        assert_eq!(expected_from(""), None);
        assert_eq!(expected_from("   "), None);
        assert_eq!(expected_from("hello"), None);
        // One digit short, a letter that is not hex, a tag that says otherwise.
        assert_eq!(expected_from(&MD5_ABC[1..]), None);
        assert_eq!(expected_from(&MD5_ABC.replace('9', "g")), None);
        assert_eq!(expected_from(&format!("sha256:{MD5_ABC}")), None);
        assert_eq!(expected_from(&format!("SHA256 (a) = {MD5_ABC}")), None);
    }

    #[test]
    fn a_list_is_read_in_both_forms() {
        let text = format!(
            "{SHA256_ABC}  ubuntu.iso\n\
             {MD5_ABC} *sub/binary.bin\r\n\
             \n\
             # a comment\n\
             SHA256 (Fedora.iso) = {SHA256_ABC}\n\
             MD5 (with ) = in it) = {MD5_ABC}\n\
             not a line of a list\n"
        );
        let list = parse_list(text.as_bytes());
        let names: Vec<_> = list.entries.iter().map(|entry| entry.name.clone()).collect();
        assert_eq!(
            names,
            ["ubuntu.iso", "sub/binary.bin", "Fedora.iso", "with ) = in it"].map(PathBuf::from)
        );
        let algorithms: Vec<_> = list.entries.iter().map(|entry| entry.algorithm).collect();
        assert_eq!(
            algorithms,
            [Algorithm::Sha256, Algorithm::Md5, Algorithm::Sha256, Algorithm::Md5]
        );
        assert_eq!(list.not_understood, 1);
    }

    #[test]
    fn a_list_ended_by_zeros_is_read_as_one_and_a_zero_elsewhere_is_no_name() {
        let digest = "a".repeat(64);
        let list = parse_list(format!("{digest}  a.txt\0{digest} *b\nc.txt\0").as_bytes());
        let names: Vec<&Path> = list.entries.iter().map(|entry| entry.name.as_path()).collect();
        assert_eq!(names, [Path::new("a.txt"), Path::new("b\nc.txt")]);
        assert_eq!(list.not_understood, 0);

        let list = parse_list(format!("{digest}  a\0.txt\n{digest}  b.txt\n").as_bytes());
        let names: Vec<&Path> = list.entries.iter().map(|entry| entry.name.as_path()).collect();
        assert_eq!(names, [Path::new("b.txt")]);
        assert_eq!(list.not_understood, 1);
    }

    #[test]
    fn a_signed_list_is_read_past_its_armour() {
        let text = format!(
            "-----BEGIN PGP SIGNED MESSAGE-----\n\
             Hash: SHA256\n\
             \n\
             # Fedora.iso: 2193522688 bytes\n\
             SHA256 (Fedora.iso) = {SHA256_ABC}\n\
             -----BEGIN PGP SIGNATURE-----\n\
             \n\
             iQIzBAEBCAAdFiEE\n\
             =abcd\n\
             -----END PGP SIGNATURE-----\n"
        );
        let list = parse_list(text.as_bytes());
        assert_eq!(list.entries.len(), 1);
        assert_eq!(list.entries[0].name, PathBuf::from("Fedora.iso"));
        assert_eq!(list.not_understood, 0);
    }

    #[test]
    fn a_name_that_is_not_utf8_survives_the_list() {
        let mut text = format!("{MD5_ABC}  bad").into_bytes();
        text.push(0xff);
        text.extend_from_slice(b".txt\n");
        let list = parse_list(&text);
        assert_eq!(list.entries[0].name.as_os_str().as_bytes(), b"bad\xff.txt");
    }

    #[test]
    fn a_list_written_is_read_back() {
        let dir = Path::new("/home/u/downloads");
        let digests = vec![
            (dir.join("plain.iso"), SHA256_ABC.to_string()),
            (dir.join("sub/two words.txt"), SHA256_ABC.to_string()),
            (dir.join("back\\slash"), SHA256_ABC.to_string()),
            (dir.join("new\nline"), SHA256_ABC.to_string()),
            (PathBuf::from("/elsewhere/far.bin"), SHA256_ABC.to_string()),
        ];
        let text = format_list(&digests, dir);
        let written = String::from_utf8(text.clone()).unwrap();
        assert!(written.starts_with(&format!("{SHA256_ABC}  plain.iso\n")), "{written}");
        assert!(written.contains(&format!("\\{SHA256_ABC}  back\\\\slash\n")), "{written}");
        assert!(written.contains(&format!("\\{SHA256_ABC}  new\\nline\n")), "{written}");
        assert!(written.contains(&format!("{SHA256_ABC}  /elsewhere/far.bin\n")), "{written}");

        let list = parse_list(&text);
        assert_eq!(list.not_understood, 0);
        let names: Vec<_> = list.entries.iter().map(|entry| entry.name.clone()).collect();
        assert_eq!(
            names,
            ["plain.iso", "sub/two words.txt", "back\\slash", "new\nline", "/elsewhere/far.bin"]
                .map(PathBuf::from)
        );
    }

    /// What `sha256sum` itself writes for such names, so that the list is its to check.
    /// GNU's and uutils' (Ubuntu 26.04's) write the same.
    #[test]
    fn a_list_is_written_as_coreutils_writes_it() {
        let names = ["plain", "a\\b", "new\nline"];
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let Ok(output) = std::process::Command::new("sha256sum")
            .arg("--")
            .args(names)
            .current_dir(dir.path())
            .output()
        else {
            return;
        };
        let empty = of(b"", Algorithm::Sha256);
        let digests: Vec<_> =
            names.iter().map(|name| (PathBuf::from(name), empty.clone())).collect();
        let ours = format_list(&digests, Path::new(""));
        assert_eq!(String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&ours));
    }

    #[test]
    fn a_list_is_named_after_its_file_or_its_folder() {
        let folder = Path::new("/home/u/Downloads");
        assert_eq!(
            list_file_name(Some("ubuntu.iso"), folder, Algorithm::Sha256),
            "ubuntu.iso.sha256"
        );
        assert_eq!(list_file_name(None, folder, Algorithm::Md5), "Downloads.md5");
        assert_eq!(list_file_name(None, Path::new("/"), Algorithm::Sha512), "checksums.sha512");
    }

    #[test]
    fn lists_are_known_by_their_names() {
        for name in [
            "SHA256SUMS",
            "MD5SUMS",
            "sha512sums.txt",
            "ubuntu.iso.sha256",
            "ubuntu.iso.SHA256",
            "archive.md5",
            "file.sha1sum",
            "file.sha256sums",
            "Fedora-Workstation-41-1.4-x86_64-CHECKSUM",
            "checksums.txt",
            "sha256sum.txt",
        ] {
            assert!(is_list_name(name), "{name}");
        }
        for name in ["ubuntu.iso", "notes.txt", "sha256.c", "md5.rs", "README", "checksum.rs"] {
            assert!(!is_list_name(name), "{name}");
        }
    }
}
