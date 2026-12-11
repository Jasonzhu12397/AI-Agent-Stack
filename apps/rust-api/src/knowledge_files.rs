//! Text extraction for knowledge-base uploads.
//!
//! The document API historically accepted only JSON text. Uploads keep the
//! same ingestion contract but derive plain text from the common office
//! formats before delegating to `knowledge_api::create_document`.

use std::io::{Cursor, Read};

use calamine::Reader;
use quick_xml::events::Event;

pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_EXTRACTED_CHARS: usize = 1_000_000;
const MAX_XML_BYTES: usize = 8 * 1024 * 1024;
const MAX_UNCOMPRESSED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Pdf,
    Docx,
    Spreadsheet,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Spreadsheet => "spreadsheet",
        }
    }
}

#[derive(Debug)]
pub struct Extracted {
    pub title_hint: String,
    pub content: String,
    pub metadata: serde_json::Value,
}

/// Extract text and metadata from an uploaded file.
///
/// The extension is authoritative unless the bytes carry a stronger signature
/// (PDF or ZIP); an unknown extension is refused instead of guessed.
pub fn extract(filename: &str, bytes: &[u8]) -> Result<Extracted, String> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err("The uploaded file is larger than 8 MB.".into());
    }
    if bytes.is_empty() {
        return Err("The uploaded file is empty.".into());
    }
    let stem = std::path::Path::new(filename)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let extension = std::path::Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let format = match extension.as_str() {
        "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "yaml" | "yml" | "log" => {
            Format::Text
        }
        "pdf" => Format::Pdf,
        "docx" => Format::Docx,
        "xlsx" | "xls" | "ods" => Format::Spreadsheet,
        _ if bytes.starts_with(b"%PDF-") => Format::Pdf,
        _ if bytes.starts_with(b"PK\x03\x04") => {
            return Err(
                "A zip container needs a .docx or .xlsx name; generic archives are not accepted."
                    .into(),
            )
        }
        _ => {
            return Err(
                "Supported uploads are .txt, .md, .csv, .tsv, .json, .yaml, .pdf, .docx, .xlsx, .xls and .ods."
                    .into(),
            )
        }
    };
    let content = match format {
        Format::Text => text_file(bytes)?,
        Format::Pdf => pdf_text(bytes)?,
        Format::Docx => docx_text(bytes)?,
        Format::Spreadsheet => spreadsheet_text(bytes)?,
    };
    let content = normalize_text(&content)?;
    let title = if stem.is_empty() {
        "Untitled document".to_string()
    } else {
        stem.chars().take(240).collect()
    };
    Ok(Extracted {
        title_hint: title,
        content,
        metadata: serde_json::json!({
            "filename": filename,
            "format": format.label(),
            "bytes": bytes.len(),
        }),
    })
}

fn text_file(bytes: &[u8]) -> Result<String, String> {
    String::from_utf8(bytes.to_vec())
        .map_err(|_| "The file is not valid UTF-8 text; convert it to UTF-8 first.".to_string())
}

fn pdf_text(bytes: &[u8]) -> Result<String, String> {
    // PDF parsers can panic on malformed input; never let that unwind through
    // the request handler.
    std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem(bytes))
        .map_err(|_| "The PDF could not be parsed.".to_string())?
        .map_err(|error| format!("The PDF could not be parsed: {error}"))
}

fn validate_zip(bytes: &[u8]) -> Result<(), String> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "The file is not a readable zip.")?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err("The office archive has too many entries.".into());
    }
    let mut total = 0_u64;
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .map_err(|_| "The office archive is unreadable.".to_string())?;
        total = total.saturating_add(entry.size());
        if total > MAX_UNCOMPRESSED_BYTES {
            return Err("The office archive expands beyond 32 MB.".into());
        }
    }
    Ok(())
}

fn docx_text(bytes: &[u8]) -> Result<String, String> {
    validate_zip(bytes)?;
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "The docx is not a readable zip.")?;
    let mut entry = archive
        .by_name("word/document.xml")
        .map_err(|_| "The docx has no word/document.xml part.")?;
    let mut xml = Vec::new();
    entry
        .by_ref()
        .take((MAX_XML_BYTES + 1) as u64)
        .read_to_end(&mut xml)
        .map_err(|_| "The docx document part could not be read.")?;
    if xml.len() > MAX_XML_BYTES {
        return Err("The docx document part is too large.".into());
    }
    let mut reader = quick_xml::Reader::from_reader(xml.as_slice());
    reader.config_mut().trim_text(false);
    let mut text = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => match event.local_name().as_ref() {
                "t" => in_text = true,
                "tab" => text.push('\t'),
                "br" | "cr" => text.push('\n'),
                _ => {}
            },
            Ok(Event::End(event)) => match event.local_name().as_ref() {
                "t" => in_text = false,
                "p" if !text.ends_with('\n') && !text.is_empty() => text.push('\n'),
                _ => {}
            },
            Ok(Event::Text(value)) if in_text => {
                text.push_str(value.xml10_content().as_ref());
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("The docx XML could not be read: {error}")),
            _ => {}
        }
        if text.chars().count() > MAX_EXTRACTED_CHARS {
            return Err("The document text is larger than 1 MB.".into());
        }
    }
    Ok(text)
}

fn spreadsheet_text(bytes: &[u8]) -> Result<String, String> {
    if bytes.starts_with(b"PK\x03\x04") {
        validate_zip(bytes)?;
    }
    let mut workbook = calamine::open_workbook_auto_from_rs(Cursor::new(bytes.to_vec()))
        .map_err(|error| format!("The spreadsheet could not be read: {error}"))?;
    let mut out = String::new();
    for sheet in workbook.sheet_names() {
        let range = workbook
            .worksheet_range(&sheet)
            .map_err(|error| format!("Sheet {sheet} could not be read: {error}"))?;
        out.push_str(&format!("# {sheet}\n"));
        for row in range.rows() {
            let cells: Vec<String> = row.iter().map(cell_text).collect();
            if cells.iter().all(|cell| cell.is_empty()) {
                continue;
            }
            out.push_str(&cells.join("\t"));
            out.push('\n');
        }
    }
    Ok(out)
}

fn cell_text(cell: &calamine::Data) -> String {
    match cell {
        calamine::Data::Empty => String::new(),
        calamine::Data::String(value) => value.clone(),
        calamine::Data::Float(value) => value.to_string(),
        calamine::Data::Int(value) => value.to_string(),
        calamine::Data::Bool(value) => value.to_string(),
        calamine::Data::DateTime(value) => value.to_string(),
        calamine::Data::DateTimeIso(value) => value.clone(),
        calamine::Data::DurationIso(value) => value.clone(),
        calamine::Data::Error(value) => format!("#ERR:{value:?}"),
    }
}

fn normalize_text(raw: &str) -> Result<String, String> {
    let content = raw.replace("\r\n", "\n").replace('\r', "\n");
    let content = content.trim();
    if content.is_empty() {
        return Err("The file contains no extractable text.".into());
    }
    if content.chars().count() > MAX_EXTRACTED_CHARS {
        return Err("The extracted text is larger than 1 MB.".into());
    }
    Ok(content.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_accepted_and_normalized() {
        let extracted = extract("notes.txt", b"hello\r\nworld\r\n").unwrap();
        assert_eq!(extracted.content, "hello\nworld");
        assert_eq!(extracted.metadata["format"], "text");
    }

    #[test]
    fn unknown_binary_is_refused() {
        let error = extract("payload.bin", b"\x00\x01").unwrap_err();
        assert!(error.contains("Supported uploads"));
    }

    #[test]
    fn docx_reads_paragraphs_from_a_zip() {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            writer
                .start_file(
                    "word/document.xml",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            use std::io::Write;
            writer
                .write_all(
                    br#"<?xml version="1.0"?><w:document xmlns:w="urn:w"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:p><w:r><w:t>World</w:t></w:r></w:p></w:body></w:document>"#,
                )
                .unwrap();
            writer.finish().unwrap();
        }
        let extracted = extract("report.docx", buffer.get_ref()).unwrap();
        assert_eq!(extracted.content, "Hello\nWorld");
        assert_eq!(extracted.title_hint, "report");
    }

    #[test]
    fn office_archives_that_expand_too_far_are_refused() {
        use std::io::Write;
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            writer
                .start_file(
                    "word/document.xml",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(&vec![b'a'; 33 * 1024 * 1024]).unwrap();
            writer.finish().unwrap();
        }
        let error = extract("bomb.docx", buffer.get_ref()).unwrap_err();
        assert!(error.contains("expands beyond"));
    }

    #[test]
    fn pdf_text_is_extracted_from_a_real_document() {
        let bytes = include_bytes!("../tests/fixtures/knowledge-sample.pdf");
        let extracted = extract("runbook.pdf", bytes).unwrap();
        assert!(extracted.content.contains("Quarterly runbook"));
        assert!(extracted
            .content
            .contains("Rotate the signing keys before the audit window."));
        assert_eq!(extracted.metadata["format"], "pdf");
    }
}
