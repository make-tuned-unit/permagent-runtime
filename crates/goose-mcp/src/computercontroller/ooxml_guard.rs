//! Look inside a `.docx` / `.xlsx` before a parser sees it.
//!
//! Both formats are zip archives, and the libraries that read them
//! (`docx-rs`, `umya-spreadsheet`) inflate every entry they touch into memory
//! with no cap. A file a user downloads or is handed can be a few KiB that
//! expands to gigabytes. This guard walks the archive with the `zip` crate
//! first and refuses it if it has too many entries or any entry (or the whole
//! archive) expands past a generous limit.
//!
//! Sizes written in the archive are attacker-controlled, so they are only used
//! to reject early. Every entry is also inflated through a bounded reader and
//! counted for real; nothing is ever allocated from a declared size.

use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub max_entries: usize,
    pub max_entry_bytes: u64,
    /// Smaller cap for XML parts (`.xml`, `.rels`), which the parsers load
    /// whole into a DOM; `reader/docx.rs` uses the same 64 MiB.
    pub max_xml_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        // Far above any real office document, far below what exhausts memory.
        Self {
            max_entries: 20_000,
            max_entry_bytes: 256 * 1024 * 1024,
            max_xml_bytes: 64 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
        }
    }
}

fn is_xml_part(name_raw: &[u8]) -> bool {
    name_raw.ends_with(b".xml") || name_raw.ends_with(b".rels")
}

fn entry_limit(name_raw: &[u8], limits: &Limits) -> u64 {
    if is_xml_part(name_raw) {
        limits.max_xml_bytes.min(limits.max_entry_bytes)
    } else {
        limits.max_entry_bytes
    }
}

/// Read the file once and check those bytes. The caller hands the same bytes
/// to the parser, so what was checked is exactly what gets parsed (nothing
/// can swap the file in between).
pub(crate) fn read_checked(path: &Path) -> Result<Vec<u8>, String> {
    read_checked_with(path, Limits::default())
}

fn read_checked_with(path: &Path, limits: Limits) -> Result<Vec<u8>, String> {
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
    check_ooxml(io::Cursor::new(&bytes[..]), limits)?;
    Ok(bytes)
}

pub(crate) fn check_ooxml<R: Read + Seek>(reader: R, limits: Limits) -> Result<(), String> {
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

    // Pass 1: declared sizes and encryption, without inflating anything.
    let mut declared_total: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .map_err(|e| format!("unreadable archive entry {index}: {e}"))?;
        if entry.encrypted() {
            return Err(format!("refusing encrypted archive entry {index}"));
        }
        let cap = entry_limit(entry.name_raw(), &limits);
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

    // Pass 2: what the entries really inflate to.
    let mut actual_total: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|e| format!("unreadable archive entry {index}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let cap = entry_limit(entry.name_raw(), &limits);
        let copied = io::copy(&mut entry.take(cap + 1), &mut io::sink())
            .map_err(|e| format!("corrupt archive entry {index}: {e}"))?;
        if copied > cap {
            return Err(format!("archive entry {index} inflates past {cap} bytes"));
        }
        actual_total = actual_total.saturating_add(copied);
        if actual_total > limits.max_total_bytes {
            return Err(format!(
                "archive inflates past {} bytes in total",
                limits.max_total_bytes
            ));
        }
    }
    Ok(())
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
        let entries: Vec<(String, Vec<u8>)> =
            (0..3).map(|i| (format!("f{i}"), vec![0u8; 900])).collect();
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
        assert_eq!(read_checked(&path).unwrap(), bytes);
        let big = dir.path().join("big.bin");
        std::fs::write(&big, vec![0u8; 4096]).unwrap();
        assert!(read_checked_with(&big, small())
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
    fn a_missing_file_is_an_error_not_a_panic() {
        assert!(read_checked(Path::new("/nonexistent/definitely-not-here.docx")).is_err());
    }
}
