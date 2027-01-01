//! Look inside a `.docx` / `.xlsx` before a parser sees it.
//!
//! Both formats are zip archives, and the libraries that read them
//! (`docx-rs`, `umya-spreadsheet`) inflate every entry they touch into memory
//! with no cap, then build a tree far larger than the XML. A file a user
//! downloads or is handed can be a few KiB that expands to gigabytes, or a few
//! MiB of tiny elements that becomes gigabytes of structs. This guard walks the
//! archive with the `zip` crate first and refuses it if it has too many
//! entries, if any entry (or the whole archive) expands past a generous limit,
//! or if its XML holds more elements than a parser can afford.
//!
//! Sizes written in the archive are attacker-controlled, so they are only used
//! to reject early. Every entry is also inflated through a bounded reader and
//! counted for real; nothing is ever allocated from a declared size. Limits
//! apply to what an entry contains, never to what it is called: the only
//! exemption (large media) goes to an entry whose bytes are not XML.
//!
//! Memory the parsers use, measured with `/usr/bin/time -l` on a release build
//! (peak resident set, one process per case; macOS, 2026-12-17):
//!
//! | input                                        | per start tag | peak RSS         |
//! |----------------------------------------------|---------------|------------------|
//! | docx-rs, `<w:p/>` x 100k / 200k / 400k       | ~2.8 KB       | 0.29 / 0.56 / 1.12 GB |
//! | docx-rs, `<w:p/>` x 1M / 3M (5 / 17 MiB XML) | ~2.8 KB       | 2.8 / 3.6 GB     |
//! | docx-rs, `<w:p><w:pPr/></w:p>` x 100k        | ~1.5 KB       | 0.29 GB          |
//! | docx-rs, `<w:sdt/>` x 100k                   | ~1 KB         | 0.11 GB          |
//! | docx-rs, `<w:r/>` x 1M inside one paragraph  | ~0.9 KB       | 0.88 GB          |
//! | docx-rs, `<a/>` (unknown) x 4M               | ~0            | 0.02 GB          |
//! | umya, 2M `<c r=".."/>` cells                 | ~0.3 KB       | 0.60 GB          |
//! | umya, 2M `<c><v>n</v></c>` cells (4M tags)   | ~0.15 KB      | 0.63 GB          |
//! | umya, 1M `<row r=".."/>`                     | ~0.25 KB      | 0.25 GB          |
//!
//! So the worst case is an empty paragraph at about 2.8 KB per element start
//! tag in docx-rs, and about 0.3 KB per start tag in umya. The element caps
//! below keep the worst accepted file under about 1 GB: 300 000 start tags for
//! a document (0.84 GB, a document of roughly 1 000 pages has fewer than 100
//! 000), 3 000 000 for a workbook (0.9 GB).

use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    pub max_entries: usize,
    pub max_entry_bytes: u64,
    /// Cap for every entry whose bytes are XML, or which is not media:
    /// parsers load such parts whole into a DOM. `reader/docx.rs` uses the
    /// same 64 MiB.
    pub max_xml_bytes: u64,
    pub max_total_bytes: u64,
    /// Most element start tags (`<name ...>`, not end tags, comments or
    /// declarations) in the XML of the whole archive.
    pub max_xml_elements: u64,
}

impl Limits {
    /// For `docx-rs`: about 2.8 KB of memory for every start tag at worst.
    pub(crate) fn docx() -> Self {
        Self {
            max_entries: 20_000,
            max_entry_bytes: 256 * 1024 * 1024,
            max_xml_bytes: 64 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
            max_xml_elements: 300_000,
        }
    }

    /// For `umya-spreadsheet`: about 0.3 KB of memory for every start tag at
    /// worst.
    pub(crate) fn xlsx() -> Self {
        Self {
            max_xml_elements: 3_000_000,
            ..Self::docx()
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        // The stricter of the two.
        Self::docx()
    }
}

/// Media (images, embedded files) may be large, but only when what is inside
/// really is not XML. By name this is only a hint; `looks_like_xml` decides.
/// Detection is by path segment and case-insensitive.
fn is_media_name(name_raw: &[u8]) -> bool {
    let lower = name_raw.to_ascii_lowercase();
    lower.starts_with(b"media/") || lower.windows(7).any(|w| w == b"/media/")
}

/// Names a zip reader may treat as a folder (zip 9 does; zip 8 follows
/// different rules but still reads such an entry by its name).
fn is_folder_name(name_raw: &[u8]) -> bool {
    matches!(name_raw.last(), Some(b'/' | b'\\'))
}

/// Does this entry start like XML? A byte-order mark or white space may come
/// first; UTF-16 text is recognised by its mark.
fn looks_like_xml(head: &[u8]) -> bool {
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return true;
    }
    let head = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    head.iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| *b == b'<')
}

/// Counts element start tags in a stream of chunks.
#[derive(Default)]
struct ElementCounter {
    after_lt: bool,
    count: u64,
}

impl ElementCounter {
    fn feed(&mut self, chunk: &[u8]) {
        let Some(&first) = chunk.first() else {
            return;
        };
        if self.after_lt && !matches!(first, b'/' | b'?' | b'!') {
            self.count += 1;
        }
        self.count += chunk
            .windows(2)
            .filter(|pair| pair[0] == b'<' && !matches!(pair[1], b'/' | b'?' | b'!'))
            .count() as u64;
        self.after_lt = chunk.last() == Some(&b'<');
    }
}

/// Read the file once, check it, and return a rebuilt archive made only of the
/// entries the check saw. The caller hands the rebuilt bytes to the parser.
///
/// Rebuilding matters: the zip crate the parsers use may pick a different
/// central directory from the one this guard used (a file can carry two), so
/// the original bytes could be parsed as a different archive from the one
/// checked. The rebuilt archive has exactly one directory.
///
/// The file is read into memory first so the bytes checked are the bytes
/// rebuilt even if the file changes meanwhile; the original is dropped as soon
/// as the rebuild is done.
pub(crate) fn read_checked(path: &Path, limits: Limits) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("could not open file: {e}"))?;
    let mut bytes = Vec::new();
    // The archive itself cannot be bigger than what it may inflate to.
    file.take(limits.max_total_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("could not read file: {e}"))?;
    if bytes.len() as u64 > limits.max_total_bytes {
        return Err(format!(
            "file is larger than {} bytes",
            limits.max_total_bytes
        ));
    }
    check_and_rebuild(io::Cursor::new(&bytes[..]), limits)
}

#[cfg(test)]
pub(crate) fn check_ooxml<R: Read + Seek>(reader: R, limits: Limits) -> Result<(), String> {
    check_and_rebuild(reader, limits).map(|_| ())
}

/// The cap that applies to an entry once its first bytes are known.
fn content_limit(name_raw: &[u8], head: &[u8], limits: &Limits) -> (u64, bool) {
    if is_media_name(name_raw) && !looks_like_xml(head) {
        (limits.max_entry_bytes, false)
    } else {
        (limits.max_xml_bytes.min(limits.max_entry_bytes), true)
    }
}

/// Check the archive, then copy each checked entry (still compressed) into a
/// fresh archive and return its bytes.
pub(crate) fn check_and_rebuild<R: Read + Seek>(
    reader: R,
    limits: Limits,
) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| format!("not a valid Office document (zip open failed): {e}"))?;
    if archive.len() > limits.max_entries {
        return Err(format!(
            "refusing archive with {} entries (limit {})",
            archive.len(),
            limits.max_entries
        ));
    }

    // The zip crate folds same-named entries into one, so the walk below would
    // check a single entry while a parser with other rules might read the
    // other. Such an archive is not a real document.
    if archive.has_duplicate_names() {
        return Err("refusing archive with duplicate entry names".to_string());
    }

    // Pass 1: declared sizes and encryption, without inflating anything. The
    // name only decides how early a lie is caught; pass 2 measures for real.
    let mut declared_total: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .map_err(|e| format!("unreadable archive entry {index}: {e}"))?;
        if entry.encrypted() {
            return Err(format!("refusing encrypted archive entry {index}"));
        }
        let cap = if is_media_name(entry.name_raw()) {
            limits.max_entry_bytes
        } else {
            limits.max_xml_bytes.min(limits.max_entry_bytes)
        };
        if entry.size() > cap {
            return Err(format!(
                "archive entry {index} declares {} bytes (limit {cap})",
                entry.size()
            ));
        }
        declared_total = declared_total.saturating_add(entry.size());
        if declared_total > limits.max_total_bytes {
            return Err(format!(
                "archive declares more than {} bytes in total",
                limits.max_total_bytes
            ));
        }
    }

    // Pass 2: what the entries really inflate to. EVERY entry is inflated,
    // whatever it is called: a name ending in `/` is a folder to zip 9 but an
    // ordinary file to the zip 8 the parsers use. Folders carry no data.
    let mut actual_total: u64 = 0;
    let mut elements = ElementCounter::default();
    let mut folders = vec![false; archive.len()];
    let mut buf = vec![0u8; 64 * 1024];
    for (index, is_folder) in folders.iter_mut().enumerate() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("unreadable archive entry {index}: {e}"))?;
        let folder = entry.is_dir() || is_folder_name(entry.name_raw());
        let name_raw = entry.name_raw().to_vec();
        let corrupt = |e: io::Error| format!("corrupt archive entry {index}: {e}");
        // The first bytes decide how the entry is treated.
        let mut have = 0;
        while have < 512 {
            let n = entry.read(&mut buf[have..]).map_err(corrupt)?;
            if n == 0 {
                break;
            }
            have += n;
        }
        if folder && have > 0 {
            return Err(format!("refusing folder entry {index} that carries data"));
        }
        let (cap, is_xml) = content_limit(&name_raw, &buf[..have], &limits);
        elements.after_lt = false;
        let mut seen = have as u64;
        let mut chunk = have;
        loop {
            if seen > cap {
                return Err(format!("archive entry {index} inflates past {cap} bytes"));
            }
            if is_xml {
                elements.feed(&buf[..chunk]);
                if elements.count > limits.max_xml_elements {
                    return Err(format!(
                        "archive holds more than {} XML elements",
                        limits.max_xml_elements
                    ));
                }
            }
            chunk = entry.read(&mut buf).map_err(corrupt)?;
            if chunk == 0 {
                break;
            }
            seen += chunk as u64;
        }
        *is_folder = folder;
        actual_total = actual_total.saturating_add(seen);
        if actual_total > limits.max_total_bytes {
            return Err(format!(
                "archive inflates past {} bytes in total",
                limits.max_total_bytes
            ));
        }
    }

    // Pass 3: rebuild from this view of the archive, leaving folders out.
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for (index, folder) in folders.iter().enumerate() {
        if *folder {
            continue;
        }
        let entry = archive
            .by_index_raw(index)
            .map_err(|e| format!("unreadable archive entry {index}: {e}"))?;
        writer
            .raw_copy_file(entry)
            .map_err(|e| format!("could not rebuild archive entry {index}: {e}"))?;
    }
    let rebuilt = writer
        .finish()
        .map_err(|e| format!("could not rebuild archive: {e}"))?
        .into_inner();
    Ok(rebuilt)
}

/// A tiny archive whose central directory claims a 4 GiB entry. Tests of the
/// document tools use it to show the guard runs before the parsers do.
#[cfg(test)]
pub(crate) fn archive_claiming_four_gib() -> Vec<u8> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(b"<w:document/>").unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    let at = bytes
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .expect("central directory");
    bytes[at + 24..at + 28].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn build(entries: &[(&str, Vec<u8>)], method: CompressionMethod) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            zip.start_file(
                *name,
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn check(bytes: &[u8], limits: Limits) -> Result<(), String> {
        check_ooxml(Cursor::new(bytes.to_vec()), limits)
    }

    fn small() -> Limits {
        Limits {
            max_entries: 4,
            max_entry_bytes: 1024,
            max_xml_bytes: 512,
            max_total_bytes: 2048,
            max_xml_elements: 100,
        }
    }

    /// Overwrite a field of every central-directory header.
    fn patch_central(bytes: &mut [u8], offset: usize, value: &[u8]) {
        let mut patched = 0;
        let mut i = 0;
        while i + 4 <= bytes.len() {
            if &bytes[i..i + 4] == b"PK\x01\x02" {
                bytes[i + offset..i + offset + value.len()].copy_from_slice(value);
                patched += 1;
            }
            i += 1;
        }
        assert!(patched > 0, "no central directory header found");
    }

    #[test]
    fn ordinary_documents_pass() {
        let bytes = build(
            &[
                ("[Content_Types].xml", b"<Types/>".to_vec()),
                ("word/document.xml", vec![b'a'; 500]),
            ],
            CompressionMethod::Deflated,
        );
        check(&bytes, small()).unwrap();
        check(&bytes, Limits::default()).unwrap();
    }

    #[test]
    fn not_a_zip_is_refused() {
        assert!(check(b"definitely not a zip file", small()).is_err());
    }

    #[test]
    fn too_many_entries_are_refused() {
        let entries: Vec<(String, Vec<u8>)> =
            (0..5).map(|i| (format!("f{i}"), vec![b'x'])).collect();
        let refs: Vec<(&str, Vec<u8>)> = entries
            .iter()
            .map(|(n, d)| (n.as_str(), d.clone()))
            .collect();
        let err = check(&build(&refs, CompressionMethod::Stored), small()).unwrap_err();
        assert!(err.contains("entries"), "{err}");
    }

    #[test]
    fn a_decompression_bomb_with_honest_sizes_is_refused() {
        // 1 MiB of zeros deflates to about a kilobyte.
        let bytes = build(
            &[("word/document.xml", vec![0; 1 << 20])],
            CompressionMethod::Deflated,
        );
        assert!(bytes.len() < 8 * 1024, "{}", bytes.len());
        let err = check(&bytes, small()).unwrap_err();
        assert!(
            err.contains("declares") || err.contains("inflates"),
            "{err}"
        );
    }

    #[test]
    fn an_entry_that_lies_about_a_huge_size_is_refused_without_allocating_it() {
        let mut bytes = build(&[("a", vec![b'x'; 100])], CompressionMethod::Stored);
        patch_central(&mut bytes, 24, &0xFFFF_FFF0u32.to_le_bytes());
        let err = check(&bytes, Limits::default()).unwrap_err();
        assert!(err.contains("declares"), "{err}");
    }

    #[test]
    fn an_entry_that_understates_its_size_is_measured_for_real() {
        // Honest 1 MiB entry, but the central directory claims 10 bytes.
        let mut bytes = build(&[("a", vec![0; 1 << 20])], CompressionMethod::Deflated);
        patch_central(&mut bytes, 24, &10u32.to_le_bytes());
        assert!(check(&bytes, small()).is_err());
    }

    #[test]
    fn the_total_is_bounded_not_just_each_entry() {
        let entries: Vec<(String, Vec<u8>)> = (0..3)
            .map(|i| (format!("media/f{i}"), vec![0u8; 900]))
            .collect();
        let refs: Vec<(&str, Vec<u8>)> = entries
            .iter()
            .map(|(n, d)| (n.as_str(), d.clone()))
            .collect();
        let err = check(&build(&refs, CompressionMethod::Deflated), small()).unwrap_err();
        assert!(err.contains("total"), "{err}");
    }

    #[test]
    fn xml_parts_have_a_smaller_cap_than_other_parts() {
        // 800 bytes: over the 512 byte XML cap, under the 1024 byte cap.
        let xml = build(
            &[("word/document.xml", vec![b'a'; 800])],
            CompressionMethod::Deflated,
        );
        let err = check(&xml, small()).unwrap_err();
        assert!(
            err.contains("inflates") || err.contains("declares"),
            "{err}"
        );
        let media = build(
            &[("word/media/image1.png", vec![b'a'; 800])],
            CompressionMethod::Deflated,
        );
        check(&media, small()).unwrap();
    }

    #[test]
    fn read_checked_returns_the_bytes_it_checked() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = build(&[("a.xml", b"<a/>".to_vec())], CompressionMethod::Stored);
        let path = dir.path().join("ok.docx");
        std::fs::write(&path, &bytes).unwrap();
        // The rebuilt archive holds the same entries with the same contents.
        let rebuilt = read_checked(&path, Limits::default()).unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(rebuilt)).unwrap();
        assert_eq!(archive.len(), 1);
        let mut text = String::new();
        archive
            .by_name("a.xml")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "<a/>");
        let big = dir.path().join("big.bin");
        std::fs::write(&big, vec![0u8; 4096]).unwrap();
        assert!(read_checked(&big, small())
            .unwrap_err()
            .contains("larger than"));
    }

    #[test]
    fn duplicate_entry_names_are_refused() {
        let bytes = build(
            &[("a.xml", b"first".to_vec()), ("b.xml", b"second".to_vec())],
            CompressionMethod::Stored,
        );
        let mut patched = bytes.clone();
        for at in 0..patched.len() - 5 {
            if &patched[at..at + 5] == b"b.xml" {
                patched[at..at + 5].copy_from_slice(b"a.xml");
            }
        }
        check(&bytes, small()).unwrap();
        let err = check(&patched, small()).unwrap_err();
        assert!(err.contains("duplicate"), "{err}");
    }

    #[test]
    fn encrypted_entries_are_refused() {
        let mut bytes = build(&[("a", b"hello".to_vec())], CompressionMethod::Stored);
        // General-purpose flag bit 0 marks an entry as encrypted.
        patch_central(&mut bytes, 8, &[1, 0]);
        let err = check(&bytes, small()).unwrap_err();
        assert!(err.contains("encrypted"), "{err}");
    }

    #[test]
    fn xml_cap_applies_to_everything_that_is_not_media() {
        // 800 bytes: over the 512 byte XML cap, under the 1024 byte cap.
        for name in [
            "word/document.bin",
            "word/document.XML",
            "word/document.Rels",
            "customXml/item1",
        ] {
            let bytes = build(&[(name, vec![b'a'; 800])], CompressionMethod::Deflated);
            assert!(check(&bytes, small()).is_err(), "{name} escaped the cap");
        }
        for name in ["word/MEDIA/image1.PNG", "xl/media/x.bin", "media/y.xml"] {
            // Not XML inside: the media cap applies.
            let bytes = build(&[(name, vec![b'a'; 800])], CompressionMethod::Deflated);
            check(&bytes, small()).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn a_media_name_does_not_exempt_xml() {
        // 800 bytes of XML: over the XML cap, under the media cap.
        let xml = [b"<w:p/>".as_slice(), &[b' '; 794]].concat();
        for name in [
            "word/media/document.xml",
            "media/document.xml",
            "word/MEDIA/styles.xml",
        ] {
            let bytes = build(&[(name, xml.clone())], CompressionMethod::Deflated);
            let err = check(&bytes, small()).expect_err(name);
            assert!(err.contains("inflates"), "{name}: {err}");
        }
        // Leading white space, a UTF-8 mark and UTF-16 marks do not hide it.
        for lead in [
            b"  \n".to_vec(),
            vec![0xEF, 0xBB, 0xBF],
            vec![0xFF, 0xFE],
            vec![0xFE, 0xFF],
        ] {
            let mut data = lead.clone();
            data.extend_from_slice(&xml);
            let bytes = build(&[("word/media/x.xml", data)], CompressionMethod::Deflated);
            assert!(check(&bytes, small()).is_err(), "lead {lead:?}");
        }
    }

    #[test]
    fn xml_with_too_many_elements_is_refused_whatever_it_is_called() {
        // 150 empty elements in 900 bytes: under every size cap, over the
        // element cap of 100.
        let mut limits = small();
        limits.max_xml_bytes = 1024;
        let xml = b"<w:p/>".repeat(150);
        for name in ["word/document.xml", "word/media/document.xml", "x.bin"] {
            let bytes = build(&[(name, xml.clone())], CompressionMethod::Deflated);
            let err = check(&bytes, limits).expect_err(name);
            assert!(err.contains("XML elements"), "{name}: {err}");
        }
        // End tags, declarations and comments are not elements.
        let calm = [
            b"<?xml version=\"1.0\"?>".to_vec(),
            b"<!-- c -->".repeat(60),
            b"<a>".to_vec(),
            b"</a>".repeat(60),
        ]
        .concat();
        let bytes = build(&[("word/document.xml", calm)], CompressionMethod::Deflated);
        check(&bytes, limits).unwrap();
    }

    #[test]
    fn element_counting_survives_chunk_boundaries() {
        let mut one = ElementCounter::default();
        one.feed(b"<a/><b/></c><?d?><!e>");
        let mut split = ElementCounter::default();
        for byte in b"<a/><b/></c><?d?><!e>" {
            split.feed(&[*byte]);
        }
        assert_eq!(one.count, 2);
        assert_eq!(split.count, 2);
    }

    #[test]
    fn the_default_limits_are_pinned() {
        // These numbers come from measured parser memory (see the module
        // comment). Changing one is a decision about memory, not a tidy-up.
        assert_eq!(
            Limits::docx(),
            Limits {
                max_entries: 20_000,
                max_entry_bytes: 256 * 1024 * 1024,
                max_xml_bytes: 64 * 1024 * 1024,
                max_total_bytes: 1024 * 1024 * 1024,
                max_xml_elements: 300_000,
            }
        );
        assert_eq!(
            Limits::xlsx(),
            Limits {
                max_xml_elements: 3_000_000,
                ..Limits::docx()
            }
        );
        assert_eq!(Limits::default(), Limits::docx());
    }

    #[test]
    fn real_documents_stay_far_below_the_element_cap() {
        // 5 000 paragraphs of ordinary text is a long document.
        let paragraph = b"<w:p><w:pPr><w:pStyle w:val=\"A\"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>text</w:t></w:r></w:p>";
        let mut counter = ElementCounter::default();
        for _ in 0..5_000 {
            counter.feed(paragraph);
        }
        assert!(counter.count < Limits::docx().max_xml_elements / 4);
    }

    /// A folder-named entry that carries data: to zip 9 a folder, so it was
    /// never inflated, but zip 8.6 (docx-rs, umya) reads it by name as a file.
    fn archive_with_folder_named_entry(name: &str, data: &[u8]) -> Vec<u8> {
        build(
            &[
                ("[Content_Types].xml", b"<Types/>".to_vec()),
                (name, data.to_vec()),
            ],
            CompressionMethod::Deflated,
        )
    }

    #[test]
    fn a_folder_named_entry_with_data_is_refused() {
        for name in ["docProps/custom.xml/", "docProps\\custom.xml\\", "x/"] {
            // Small enough for every cap: only the folder rule can refuse it.
            let bytes = archive_with_folder_named_entry(name, b"<a/>");
            let err = check(&bytes, small()).expect_err(name);
            assert!(err.contains("folder"), "{name}: {err}");
            // And a big one is refused too, never inflated unbounded.
            let bytes = archive_with_folder_named_entry(name, &vec![0u8; 1 << 20]);
            assert!(check(&bytes, small()).is_err(), "{name}");
        }
    }

    #[test]
    fn folder_entries_are_left_out_of_the_rebuilt_archive() {
        let bytes = build(
            &[
                ("word/", Vec::new()),
                ("docProps/custom.xml/", Vec::new()),
                ("word/document.xml", b"<w:document/>".to_vec()),
            ],
            CompressionMethod::Stored,
        );
        let rebuilt = check_and_rebuild(Cursor::new(&bytes[..]), small()).unwrap();
        // Read the way docx-rs and umya do, with zip 8.6: nothing is there
        // under the folder names, so nothing can be inflated through them.
        let mut parser_view = zip8::ZipArchive::new(Cursor::new(&rebuilt[..])).unwrap();
        assert_eq!(parser_view.len(), 1);
        assert!(parser_view.by_name("docProps/custom.xml/").is_err());
        assert!(parser_view.by_name("word/").is_err());
        assert!(parser_view.by_name("word/document.xml").is_ok());
    }

    #[test]
    fn nothing_the_guard_passes_inflates_past_its_limits_under_zip_8() {
        // Whatever the guard lets through, read every entry of the rebuilt
        // archive with zip 8.6 and the limits hold.
        let limits = small();
        let bytes = build(
            &[
                ("word/document.xml", b"<w:document/>".to_vec()),
                ("word/media/a.png", vec![7u8; 900]),
                ("empty/", Vec::new()),
            ],
            CompressionMethod::Deflated,
        );
        let rebuilt = check_and_rebuild(Cursor::new(&bytes[..]), limits).unwrap();
        let mut view = zip8::ZipArchive::new(Cursor::new(&rebuilt[..])).unwrap();
        let mut total = 0;
        for index in 0..view.len() {
            let mut entry = view.by_index(index).unwrap();
            total += io::copy(&mut entry, &mut io::sink()).unwrap();
        }
        assert!(total <= limits.max_total_bytes);
    }

    /// (local headers + data, central directory) of a single-disk archive
    /// without a comment.
    fn split(b: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let e = &b[b.len() - 22..];
        assert_eq!(&e[..4], b"PK\x05\x06");
        let size = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
        let off = u32::from_le_bytes(e[16..20].try_into().unwrap()) as usize;
        (b[..off].to_vec(), b[off..off + size].to_vec())
    }

    /// `[bomb entry][directory A][harmless entry][directory B][EOCD]`, with the
    /// EOCD pointing at directory A. zip 8 follows the EOCD's offset and sees
    /// the bomb; zip 9 prefers the directory right before the EOCD and sees
    /// only the harmless entry.
    fn two_directory_archive(name: &str, bomb: &[u8]) -> Vec<u8> {
        let a = build(&[(name, bomb.to_vec())], CompressionMethod::Deflated);
        let b = build(
            &[(name, b"<w:document/>".to_vec())],
            CompressionMethod::Stored,
        );
        let (data_a, cd_a) = split(&a);
        let (data_b, mut cd_b) = split(&b);
        let p1 = data_a.len();
        let start_b = p1 + cd_a.len() + data_b.len();
        // The offset zip 9 infers for the second part is relative to it.
        let shift = start_b - p1;
        let lfh_b = p1 + cd_a.len();
        cd_b[42..46].copy_from_slice(&((lfh_b - shift) as u32).to_le_bytes());
        let mut out = Vec::new();
        out.extend_from_slice(&data_a);
        out.extend_from_slice(&cd_a);
        out.extend_from_slice(&data_b);
        out.extend_from_slice(&cd_b);
        out.extend_from_slice(b"PK\x05\x06");
        for v in [0u16, 0, 1, 1] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(cd_b.len() as u32).to_le_bytes());
        out.extend_from_slice(&(p1 as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn two_directories_cannot_show_the_guard_one_archive_and_the_parser_another() {
        let name = "[Content_Types].xml";
        let bytes = two_directory_archive(name, &vec![0u8; 1 << 20]);

        // The construction works: the zip version the parsers use reads the
        // bomb out of the original file, and the guard's version does not.
        let mut parser_view = zip8::ZipArchive::new(Cursor::new(&bytes[..])).unwrap();
        assert_eq!(parser_view.by_name(name).unwrap().size(), 1 << 20);
        let mut guard_view = zip::ZipArchive::new(Cursor::new(&bytes[..])).unwrap();
        assert_eq!(guard_view.by_name(name).unwrap().size(), 13);

        // The guard passes it (it saw the harmless entry) ...
        let rebuilt = check_and_rebuild(Cursor::new(&bytes[..]), small()).unwrap();

        // ... and what the parser gets is the archive the guard saw.
        let mut parser_view = zip8::ZipArchive::new(Cursor::new(&rebuilt[..])).unwrap();
        assert_eq!(parser_view.len(), 1);
        let mut text = String::new();
        parser_view
            .by_name(name)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "<w:document/>");
    }

    #[test]
    fn a_missing_file_is_an_error_not_a_panic() {
        assert!(read_checked(
            Path::new("/nonexistent/definitely-not-here.docx"),
            Limits::default()
        )
        .is_err());
    }
}
