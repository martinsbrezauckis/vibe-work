//! Exercises XLSX reading through the public local document reader.

use std::io::{Cursor, Write as _};

use vw_documents::{DocKind, LocalError, read_local};
use zip::{ZipWriter, result::ZipResult, write::SimpleFileOptions};

fn workbook(sheet: &str) -> ZipResult<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let parts = [
        (
            "_rels/.rels",
            r#"<Relationships><Relationship Id="root" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Totals" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet),
    ];
    for (name, body) in parts {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(body.as_bytes())?;
    }
    Ok(zip.finish()?.into_inner())
}

#[test]
fn truncated_worksheet_returns_a_workbook_error() -> Result<(), Box<dyn std::error::Error>> {
    let prefix = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>42"#;
    let valid = workbook(&format!("{prefix}</v></c></row></sheetData></worksheet>"))?;
    assert_eq!(read_local(DocKind::Xlsx, &valid)?, "## Sheet: Totals\n42\n");

    let result = read_local(DocKind::Xlsx, &workbook(prefix)?);
    assert!(matches!(result, Err(LocalError::Workbook(_))), "{result:?}");
    Ok(())
}
