//! RFC 4180 CSV for administrator imports: quoted fields, CRLF or LF records,
//! at most 2000 data rows. An optional header row is recognised by its first cell.
use crate::Error;
use http::StatusCode;

pub const MAX_ROWS: usize = 2000;
const MAX_BYTES: usize = 1024 * 1024;
const HEADERS: &[&str] = &["username", "学号", "工号", "学号或工号", "学号/工号"];

/// A data row with its 1-based number (header excluded) and trimmed cells.
#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub number: u32,
    pub cells: Vec<String>,
}

fn invalid(detail: impl Into<String>) -> Error {
    Error::new(StatusCode::UNPROCESSABLE_ENTITY, "csv_invalid", detail)
}

pub fn parse(text: &str) -> Result<Vec<Row>, Error> {
    if text.len() > MAX_BYTES {
        return Err(invalid("CSV exceeds 1 MiB"));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut field_started = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if !field_started => {
                quoted = true;
                field_started = true;
            }
            '"' => return Err(invalid("A quote may only start a field")),
            ',' => {
                record.push(std::mem::take(&mut field));
                field_started = false;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                record.push(std::mem::take(&mut field));
                field_started = false;
                push_record(&mut records, std::mem::take(&mut record))?;
            }
            c if c.is_control() && c != '\t' => {
                return Err(invalid("CSV contains control characters"));
            }
            c => {
                field.push(c);
                field_started = true;
            }
        }
    }
    if quoted {
        return Err(invalid("Unterminated quoted field"));
    }
    if field_started || !record.is_empty() {
        record.push(field);
        push_record(&mut records, record)?;
    }
    let skip = records.first().is_some_and(|first| {
        first
            .first()
            .is_some_and(|cell| HEADERS.contains(&cell.trim().to_lowercase().as_str()))
    });
    let rows: Vec<Row> = records
        .into_iter()
        .skip(usize::from(skip))
        .enumerate()
        .map(|(index, cells)| Row {
            number: u32::try_from(index + 1).unwrap_or(u32::MAX),
            cells: cells.into_iter().map(|c| c.trim().to_owned()).collect(),
        })
        .collect();
    if rows.is_empty() {
        return Err(invalid("CSV contains no data rows"));
    }
    if rows.len() > MAX_ROWS {
        return Err(invalid(format!("CSV exceeds {MAX_ROWS} data rows")));
    }
    Ok(rows)
}

fn push_record(records: &mut Vec<Vec<String>>, record: Vec<String>) -> Result<(), Error> {
    // Blank lines carry no data.
    if record.iter().all(|c| c.trim().is_empty()) {
        return Ok(());
    }
    if records.len() > MAX_ROWS {
        return Err(invalid(format!("CSV exceeds {MAX_ROWS} data rows")));
    }
    records.push(record);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{MAX_ROWS, parse};

    #[test]
    fn header_quotes_and_line_endings() -> Result<(), crate::Error> {
        let rows =
            parse("username,displayName\r\n2021001,\"Li, \"\"Lei\"\"\"\n\n2021002, 王芳 \n")?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].number, 1);
        assert_eq!(rows[0].cells, vec!["2021001", "Li, \"Lei\""]);
        assert_eq!(rows[1].cells, vec!["2021002", "王芳"]);
        let rows = parse("学号,姓名\n2021003,张三")?;
        assert_eq!(rows[0].cells[0], "2021003");
        Ok(())
    }

    #[test]
    fn rejects_malformed_and_oversized_input() {
        for bad in ["a,\"b", "a,b\"c\n", "", "\n\n", "a\u{0}b"] {
            let error = parse(bad).err();
            assert_eq!(
                error.map(|e| e.code),
                Some("csv_invalid".to_owned()),
                "{bad:?}"
            );
        }
        let too_many = "x\n".repeat(MAX_ROWS + 1);
        assert_eq!(
            parse(&too_many).err().map(|e| e.code),
            Some("csv_invalid".to_owned())
        );
        assert!(parse(&"x\n".repeat(MAX_ROWS)).is_ok());
    }
}
