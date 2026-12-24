use std::io::Write as _;

use super::super::{
    extract_office_text, office_format, OfficeDocumentFormat, MAX_OFFICE_ARCHIVE_ENTRIES,
};

const DOCUMENT: &str = "word/document.xml";
const MORE_ENTRIES_THAN_ALLOWED: usize = MAX_OFFICE_ARCHIVE_ENTRIES + 1;

fn stored() -> zip::write::SimpleFileOptions {
    zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
}

fn office_archive(entries: &[(&str, &[u8])], comment: &str) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer.set_comment(comment).unwrap();
    for (name, content) in entries {
        writer.start_file(*name, stored()).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// Local entries and central directory of an archive without a comment.
fn archive_parts(bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let end = bytes.len() - 22;
    let offset = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap()) as usize;
    (bytes[..offset].to_vec(), bytes[offset..end].to_vec())
}

fn end_record(disk_entries: u16, entries: u16, size: u32, offset: u32, comment: &[u8]) -> Vec<u8> {
    let mut record = b"PK\x05\x06\0\0\0\0".to_vec();
    record.extend(disk_entries.to_le_bytes());
    record.extend(entries.to_le_bytes());
    record.extend(size.to_le_bytes());
    record.extend(offset.to_le_bytes());
    record.extend((comment.len() as u16).to_le_bytes());
    record.extend(comment);
    record
}

fn zip64_end_record(entries: usize, size: usize, offset: usize) -> Vec<u8> {
    let mut record = b"PK\x06\x06".to_vec();
    record.extend(44u64.to_le_bytes());
    record.extend([45, 0, 45, 0]);
    record.extend([0; 8]);
    record.extend((entries as u64).to_le_bytes());
    record.extend((entries as u64).to_le_bytes());
    record.extend((size as u64).to_le_bytes());
    record.extend((offset as u64).to_le_bytes());
    record
}

fn zip64_locator(record_offset: usize) -> Vec<u8> {
    let mut locator = b"PK\x06\x07\0\0\0\0".to_vec();
    locator.extend((record_offset as u64).to_le_bytes());
    locator.extend(1u32.to_le_bytes());
    locator
}

fn extract(bytes: &[u8]) -> Result<String, String> {
    extract_office_text(bytes, OfficeDocumentFormat::OpenXml)
}

/// An archive body with two directories: one that repeats a single name more
/// often than allowed, and a small valid one after it.
struct TwoDirectories {
    bytes: Vec<u8>,
    oversized: std::ops::Range<usize>,
    checked: std::ops::Range<usize>,
}

fn two_directories() -> TwoDirectories {
    let (mut bytes, entry) = archive_parts(&office_archive(&[(DOCUMENT, b"unchecked text")], ""));
    let oversized = bytes.len()..bytes.len() + entry.len() * MORE_ENTRIES_THAN_ALLOWED;
    bytes.extend(entry.repeat(MORE_ENTRIES_THAN_ALLOWED));
    let (locals, mut entry) = archive_parts(&office_archive(&[(DOCUMENT, b"checked text")], ""));
    entry[42..46].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    bytes.extend(locals);
    let checked = bytes.len()..bytes.len() + entry.len();
    bytes.extend(entry);
    TwoDirectories {
        bytes,
        oversized,
        checked,
    }
}

fn end_record_for(entries: usize, directory: &std::ops::Range<usize>, comment: &[u8]) -> Vec<u8> {
    let entries = entries as u16;
    let (size, offset) = (directory.len() as u32, directory.start as u32);
    end_record(entries, entries, size, offset, comment)
}

#[test]
fn office_archive_ignores_a_directory_behind_an_earlier_end_record() {
    let archive = two_directories();
    let oversized_end = end_record_for(MORE_ENTRIES_THAN_ALLOWED, &archive.oversized, b"");
    let mut bytes = [archive.bytes, oversized_end].concat();
    assert!(extract(&bytes).unwrap_err().contains("too many entries"));

    // The last record is the one that counts, and it points at no directory.
    let nothing = bytes.len()..bytes.len();
    bytes.extend(end_record_for(1, &nothing, b""));
    assert!(extract(&bytes).is_err());
}

#[test]
fn office_archive_ignores_an_end_record_inside_the_comment() {
    let archive = two_directories();
    let mut comment = end_record_for(MORE_ENTRIES_THAN_ALLOWED, &archive.oversized, b"");
    comment.extend(b"trailing");
    let end = end_record_for(1, &archive.checked, &comment);
    let bytes = [archive.bytes, end].concat();
    assert_eq!(extract(&bytes).unwrap().trim(), "checked text");
}

#[test]
fn office_archive_ignores_a_zip64_record_its_locator_does_not_name() {
    let archive = two_directories();
    let located = archive.bytes.len();
    let bytes = [
        archive.bytes,
        zip64_end_record(1, archive.checked.len(), archive.checked.start),
        // Its offset is relative to its own distance from the located record.
        zip64_end_record(
            MORE_ENTRIES_THAN_ALLOWED,
            archive.oversized.len(),
            archive.oversized.start - 56,
        ),
        zip64_locator(located),
        end_record(u16::MAX, u16::MAX, u32::MAX, u32::MAX, b""),
    ]
    .concat();
    assert_eq!(extract(&bytes).unwrap().trim(), "checked text");
}

#[test]
fn office_archive_variants_from_real_writers_stay_readable() {
    let plain = office_archive(&[(DOCUMENT, b"variant text")], "");
    let (locals, directory) = archive_parts(&plain);
    let offset = locals.len();
    let entries = [locals, directory.clone()].concat();
    let zip64_tail = [
        zip64_end_record(1, directory.len(), offset),
        zip64_locator(entries.len()),
    ]
    .concat();
    let embedded = office_archive(&[("xl/workbook.xml", b"embedded workbook")], "");
    let variants = [
        ("plain", plain.clone()),
        (
            "archive comment",
            office_archive(&[(DOCUMENT, b"variant text")], "written by a test"),
        ),
        (
            "ZIP64",
            [
                entries.clone(),
                zip64_tail.clone(),
                end_record(u16::MAX, u16::MAX, u32::MAX, u32::MAX, b"with comment"),
            ]
            .concat(),
        ),
        (
            "ZIP64 records beside complete ordinary fields",
            [
                entries,
                zip64_tail,
                end_record(1, 1, directory.len() as u32, offset as u32, b""),
            ]
            .concat(),
        ),
        (
            "uncompressed embedded workbook",
            office_archive(
                &[
                    (DOCUMENT, b"variant text"),
                    ("word/embeddings/sheet.xlsx", &embedded),
                ],
                "",
            ),
        ),
        ("leading bytes", [b"\r\n".as_slice(), &plain].concat()),
    ];
    for (name, bytes) in variants {
        let text = extract(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(text.trim(), "variant text", "{name}");
    }
}

#[test]
fn extracts_open_document_content_xml_without_reading_unrelated_archive_entries() {
    let mut archive = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut archive);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("mimetype", options).unwrap();
        writer
            .write_all(b"application/vnd.oasis.opendocument.text")
            .unwrap();
        writer.start_file("content.xml", options).unwrap();
        writer
            .write_all(b"<office:document-content><text:p>odf fixture needle</text:p></office:document-content>")
            .unwrap();
        writer.start_file("styles.xml", options).unwrap();
        writer
            .write_all(b"<style>unrelated style text</style>")
            .unwrap();
        writer.finish().unwrap();
    }

    let extracted =
        extract_office_text(archive.get_ref(), OfficeDocumentFormat::OpenDocument).unwrap();
    assert!(extracted.contains("odf fixture needle"));
    assert!(!extracted.contains("unrelated style text"));
}

#[test]
fn office_extensions_keep_archive_and_legacy_binary_contracts_distinct() {
    assert!(matches!(
        office_format("docx"),
        Some(OfficeDocumentFormat::OpenXml)
    ));
    assert!(matches!(
        office_format("odt"),
        Some(OfficeDocumentFormat::OpenDocument)
    ));
    assert!(matches!(
        office_format("doc"),
        Some(OfficeDocumentFormat::LegacyBinary)
    ));
}
