// SPDX-License-Identifier: GPL-3.0-or-later

//! What the beginning of a file reads as, for the built-in viewer: text, and in which
//! encoding — or not text at all.
//!
//! Pure functions but for iconv's tables, which `glib::convert` reads. No detector: the
//! encoding of a file that is not UTF-8 is the one this language's old files were written
//! in, as Windows wrote them — Windows-1251 for Russian, 1252 for English. KOI8-R and CP866
//! are not told apart from it; telling them would take a guess at the letters' frequencies,
//! which is a library of its own.

/// A NUL byte this near the start makes a file binary — the text search's rule, which is
/// `grep -I`'s (`search::BINARY_PROBE`).
const NUL_PROBE: usize = 8 * 1024;

/// How much of the start is looked at for the control characters text has none of: what
/// the viewer reads first, before reading on.
pub(crate) const SAMPLE: usize = 64 * 1024;

/// The text a file holds, as far as it was read.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Text {
    pub text: String,
    /// The encoding it was read in when it was not UTF-8, named for the user.
    pub encoding: Option<&'static str>,
    /// Read as UTF-8 though not all of it is: each sequence of bytes that is no character
    /// is U+FFFD.
    pub mended: bool,
}

/// Whether the start of a file is not text: a NUL byte in the first 8 KB — but for UTF-16
/// with its byte order mark, half of whose bytes are NUL in a Latin text — or more than one
/// byte in a hundred a control character text does not use. Tabs, line and page breaks,
/// backspace and escape are text's own: a log coloured for a terminal is full of escapes.
///
/// It used to be a NUL in the first kilobyte, or else an extension on a list: a PDF whose
/// first NUL came later, or an image named otherwise, was shown as text, and TypeScript's
/// `.ts`, which the list did not have, was lucky.
pub(crate) fn is_binary(start: &[u8]) -> bool {
    if utf16_order(start).is_some() {
        return false;
    }
    if start[..start.len().min(NUL_PROBE)].contains(&0) {
        return true;
    }
    let looked = &start[..start.len().min(SAMPLE)];
    let stray = looked
        .iter()
        .filter(|&&byte| {
            (byte < 0x20 && !matches!(byte, b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | 0x08 | 0x1b))
                || byte == 0x7f
        })
        .count();
    stray * 100 > looked.len()
}

/// The byte order a UTF-16 byte order mark at the start says, as iconv names it.
fn utf16_order(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0xff, 0xfe, ..] => Some("UTF-16LE"),
        [0xfe, 0xff, ..] => Some("UTF-16BE"),
        _ => None,
    }
}

/// The text in `bytes`: UTF-8 if they are — the last character cut short by the end of what
/// was read left out — UTF-16 by its byte order mark, and otherwise `legacy`, an encoding
/// from [`legacy_encoding`]. A byte the encoding has no character for is U+FFFD.
///
/// **UTF-8 with a stray byte is UTF-8**, the byte U+FFFD ([`Text::mended`]), while its
/// characters of more than one byte outnumber the sequences that are none: one byte of
/// Windows-1251 in a Russian text in UTF-8 — a "©" in a header, a log's rubbish — read the
/// whole of it as Windows-1251, every letter two letters of another. Text in a legacy
/// encoding makes a valid sequence of UTF-8 only by chance, and hardly a letter of it that
/// is not broken; and in ASCII with one byte of Windows, which has no valid one, that byte
/// is its character.
pub(crate) fn decode(bytes: &[u8], legacy: Legacy) -> Text {
    if let Some(order) = utf16_order(bytes) {
        let units = &bytes[2..];
        let even = &units[..units.len() & !1];
        return Text { text: convert_lossy(even, order), encoding: Some(order), mended: false };
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let read = Utf8Read::of(bytes);
    let whole = &bytes[..read.end];
    if read.broken == 0 {
        let text = std::str::from_utf8(whole).unwrap_or_default();
        return Text { text: text.to_owned(), encoding: None, mended: false };
    }
    if read.long > read.broken {
        let text = String::from_utf8_lossy(whole).into_owned();
        return Text { text, encoding: None, mended: true };
    }
    Text { text: convert_lossy(bytes, legacy.iconv), encoding: Some(legacy.name), mended: false }
}

/// What `bytes` are as UTF-8.
#[derive(Debug, PartialEq, Eq)]
struct Utf8Read {
    /// The characters of more than one byte.
    long: usize,
    /// The sequences of bytes that are no character: what `from_utf8_lossy` puts one
    /// U+FFFD for each of.
    broken: usize,
    /// Where a character cut short by the end of the reading begins — the end of `bytes`
    /// where none is.
    end: usize,
}

impl Utf8Read {
    fn of(bytes: &[u8]) -> Self {
        let mut read = Self { long: 0, broken: 0, end: bytes.len() };
        let mut at = 0;
        for chunk in bytes.utf8_chunks() {
            read.long += chunk.valid().chars().filter(|c| c.len_utf8() > 1).count();
            at += chunk.valid().len();
            let invalid = chunk.invalid();
            if invalid.is_empty() {
                continue;
            }
            let cut = at + invalid.len() == bytes.len()
                && std::str::from_utf8(invalid).is_err_and(|error| error.error_len().is_none());
            if cut {
                read.end = at;
            } else {
                read.broken += 1;
            }
            at += invalid.len();
        }
        read
    }
}

/// `bytes` from `from` into UTF-8, U+FFFD for each byte that is no character there, and a
/// character cut short at the end left out.
fn convert_lossy(bytes: &[u8], from: &str) -> String {
    let mut text = String::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        match glib::convert(rest, "UTF-8", from) {
            Ok((converted, _)) => {
                text.push_str(&String::from_utf8_lossy(&converted));
                break;
            }
            Err(glib::CvtError::IllegalSequence { offset, .. }) => {
                if let Ok((converted, _)) = glib::convert(&rest[..offset], "UTF-8", from) {
                    text.push_str(&String::from_utf8_lossy(&converted));
                }
                text.push('\u{fffd}');
                rest = &rest[(offset + 1).min(rest.len())..];
            }
            // Cut short at the end (a multibyte encoding), or iconv does not know `from`:
            // the end left out, or the whole read as UTF-8 at least.
            Err(glib::CvtError::Convert(_)) => {
                match (1..4.min(rest.len())).find_map(|short| {
                    glib::convert(&rest[..rest.len() - short], "UTF-8", from).ok()
                }) {
                    Some((converted, _)) => text.push_str(&String::from_utf8_lossy(&converted)),
                    None => text.push_str(&String::from_utf8_lossy(rest)),
                }
                break;
            }
        }
    }
    text
}

/// An encoding a file that is not UTF-8 is read in: iconv's name for it, and the user's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Legacy {
    pub iconv: &'static str,
    pub name: &'static str,
}

/// The encoding old files in `language` were written in — what Windows wrote them in, its
/// "ANSI" code page there. `language` is a locale's name, `ru_RU.UTF-8` or `ru`; one this
/// does not know, the C locale's included, is Windows-1252's, which is Latin-1's and more.
pub(crate) fn legacy_encoding(language: &str) -> Legacy {
    let code = language.split(['.', '@']).next().unwrap_or_default();
    let (base, territory) = code.split_once('_').unwrap_or((code, ""));
    let (iconv, name) = match base {
        "ru" | "uk" | "be" | "bg" | "sr" | "mk" => ("WINDOWS-1251", "Windows-1251"),
        "pl" | "cs" | "sk" | "hu" | "sl" | "hr" | "ro" | "bs" | "sq" => {
            ("WINDOWS-1250", "Windows-1250")
        }
        "el" => ("WINDOWS-1253", "Windows-1253"),
        "tr" | "az" => ("WINDOWS-1254", "Windows-1254"),
        "he" => ("WINDOWS-1255", "Windows-1255"),
        "ar" | "fa" | "ur" => ("WINDOWS-1256", "Windows-1256"),
        "lt" | "lv" | "et" => ("WINDOWS-1257", "Windows-1257"),
        "vi" => ("WINDOWS-1258", "Windows-1258"),
        "th" => ("CP874", "Windows-874"),
        "ja" => ("CP932", "Shift JIS"),
        "ko" => ("CP949", "Windows-949"),
        "zh" if matches!(territory, "TW" | "HK" | "MO") => ("BIG5", "Big5"),
        "zh" => ("GB18030", "GB18030"),
        _ => ("WINDOWS-1252", "Windows-1252"),
    };
    Legacy { iconv, name }
}

/// [`legacy_encoding`] of the language text is in here: the locale's for characters.
pub(crate) fn legacy_encoding_here() -> Legacy {
    let names = glib::language_names_with_category("LC_CTYPE");
    let language = names.iter().map(|name| name.as_str()).find(|name| *name != "C");
    legacy_encoding(language.unwrap_or("C"))
}

/// `text` up to its last line break, for a file cut short by the end of what was read —
/// whole lines only, where it has a line break at all.
pub(crate) fn whole_lines(text: &str) -> &str {
    match text.rfind('\n') {
        Some(end) => &text[..=end],
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CYRILLIC: Legacy = Legacy { iconv: "WINDOWS-1251", name: "Windows-1251" };

    #[test]
    fn the_language_names_the_encoding_of_its_old_files() {
        assert_eq!(legacy_encoding("ru_RU.UTF-8"), CYRILLIC);
        assert_eq!(legacy_encoding("uk"), CYRILLIC);
        assert_eq!(legacy_encoding("pl_PL").name, "Windows-1250");
        assert_eq!(legacy_encoding("zh_TW.UTF-8").name, "Big5");
        assert_eq!(legacy_encoding("zh_CN").name, "GB18030");
        assert_eq!(legacy_encoding("sr_RS@latin").name, "Windows-1251");
        assert_eq!(legacy_encoding("C").name, "Windows-1252");
        assert_eq!(legacy_encoding("en_GB").name, "Windows-1252");
    }

    /// Russian for "hello" in Windows-1251 — what a Russian text file from Windows holds —
    /// reads as the word, and is said to be in it.
    #[test]
    fn text_that_is_not_utf8_is_read_in_the_languages_encoding() {
        let bytes = b"\xcf\xf0\xe8\xe2\xe5\xf2\n";
        let text = decode(bytes, CYRILLIC);
        assert_eq!(text.text, "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}\n");
        assert_eq!(text.encoding, Some("Windows-1251"));

        // 0x98 is no character in Windows-1251: it alone is replaced.
        assert_eq!(decode(b"a\x98b\xff", CYRILLIC).text, "a\u{fffd}b\u{44f}");
    }

    #[test]
    fn utf8_is_utf8_and_a_character_cut_by_the_end_is_left_out() {
        let text = decode("caf\u{e9}".as_bytes(), CYRILLIC);
        assert_eq!(text, Text { text: "caf\u{e9}".to_owned(), encoding: None, mended: false });
        // "é" is two bytes; the reading ended after the first.
        let cut = decode(b"caf\xc3", CYRILLIC);
        assert_eq!(cut, Text { text: "caf".to_owned(), encoding: None, mended: false });
        // The byte order mark is no character of the text.
        assert_eq!(decode(b"\xef\xbb\xbfhi", CYRILLIC).text, "hi");
    }

    /// A Russian text in UTF-8 with one byte of Windows-1251 in it — a "©" — is UTF-8, the
    /// byte U+FFFD, and said to be mended: it was read whole as Windows-1251.
    #[test]
    fn utf8_with_a_stray_byte_is_utf8_mended() {
        let mut bytes = "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442} ".as_bytes().to_vec();
        bytes.push(0xa9);
        bytes.extend("\u{43c}\u{438}\u{440}\n".as_bytes());
        let text = decode(&bytes, CYRILLIC);
        let expected = "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442} \u{fffd}\u{43c}\u{438}\u{440}\n";
        assert_eq!(text, Text { text: expected.to_owned(), encoding: None, mended: true });

        // ...and with its last character cut by the end of the reading, which is no stray.
        bytes.extend(&"\u{44f}".as_bytes()[..1]);
        assert_eq!(decode(&bytes, CYRILLIC).text, expected);
    }

    /// Where the bytes that are not UTF-8 are as many as its characters of more than one
    /// byte, or more, it is not UTF-8: Windows-1251 makes a valid sequence by chance alone;
    /// and ASCII with one byte from Windows has none, and the byte is its "©".
    #[test]
    fn what_has_as_much_broken_as_whole_is_the_languages_encoding() {
        let copyright = decode(b"(c) \xa9 2026 example-server\n", CYRILLIC);
        assert_eq!(copyright.text, "(c) \u{a9} 2026 example-server\n");
        assert_eq!(copyright.encoding, Some("Windows-1251"));

        // A word in Windows-1251 after a letter in UTF-8: one whole, the rest broken.
        let mut bytes = "\u{44f} ".as_bytes().to_vec();
        bytes.extend(b"\xcf\xf0\xe8\xe2\xe5\xf2");
        assert_eq!(decode(&bytes, CYRILLIC).encoding, Some("Windows-1251"));
    }

    #[test]
    fn utf8_is_counted_by_its_long_characters_and_its_broken_sequences() {
        let read = |bytes: &[u8]| Utf8Read::of(bytes);
        assert_eq!(read(b"abc"), Utf8Read { long: 0, broken: 0, end: 3 });
        assert_eq!(read("\u{e9}t\u{e9}".as_bytes()), Utf8Read { long: 2, broken: 0, end: 5 });
        // Each byte that begins no character is a sequence of its own; one cut by the end
        // of the reading is none, and the end is before it.
        assert_eq!(read(b"a\xff\xfeb\xc3"), Utf8Read { long: 0, broken: 2, end: 4 });
        assert_eq!(read(b"\xe2\x82"), Utf8Read { long: 0, broken: 0, end: 0 });
    }

    #[test]
    fn utf16_is_read_by_its_byte_order_mark() {
        let little = decode(b"\xff\xfeh\0i\0\n\0x", CYRILLIC);
        let read = Text { text: "hi\n".to_owned(), encoding: Some("UTF-16LE"), mended: false };
        assert_eq!(little, read);
        assert_eq!(decode(b"\xfe\xff\0h\0i", CYRILLIC).text, "hi");
        assert!(!is_binary(b"\xff\xfeh\0i\0"), "its NULs are half its characters");
    }

    #[test]
    fn what_is_not_text_is_told_by_its_bytes() {
        assert!(!is_binary(b""));
        assert!(!is_binary(b"plain text\twith a tab\r\n\x1b[31mred\x1b[0m\x0c"));
        assert!(!is_binary(b"\xcf\xf0\xe8\xe2\xe5\xf2"), "Windows-1251 is text");
        assert!(is_binary(b"%PDF-1.7\n\0\x01"), "a NUL early on");
        // A NUL past the probe alone does not make it binary.
        let mut late = vec![b'a'; NUL_PROBE + 10];
        late[NUL_PROBE + 5] = 0;
        assert!(!is_binary(&late));
        // Control characters, one in fifty: no text has them.
        let compressed: Vec<u8> =
            (0..1000).map(|i| if i % 50 == 0 { 0x02 } else { b'x' }).collect();
        assert!(is_binary(&compressed));
    }

    #[test]
    fn a_cut_text_ends_with_its_last_whole_line() {
        assert_eq!(whole_lines("one\ntwo\nthr"), "one\ntwo\n");
        assert_eq!(whole_lines("no break at all"), "no break at all");
    }
}
