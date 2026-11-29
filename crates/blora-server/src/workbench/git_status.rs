// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Decoder for NUL-delimited Git porcelain status output.

use super::*;

pub(super) fn parse(raw: &[u8]) -> Result<Vec<Value>, ApiError> {
    let mut records = raw
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    let mut files = Vec::new();
    while let Some(record) = records.next() {
        if record.len() < 4 || record[2] != b' ' {
            return Err(ApiError("invalid Git status".to_owned()));
        }
        let text = |bytes: &[u8]| {
            std::str::from_utf8(bytes)
                .map(str::to_owned)
                .map_err(|_| ApiError("Git file name is not UTF-8".to_owned()))
        };
        let status = text(&record[..2])?;
        let path = text(&record[3..])?;
        let renamed = record[..2].iter().any(|byte| matches!(byte, b'R' | b'C'));
        let old_path = if renamed {
            Some(text(
                records
                    .next()
                    .ok_or_else(|| ApiError("invalid Git rename".to_owned()))?,
            )?)
        } else {
            None
        };
        files.push(json!({"path": path, "old_path": old_path, "status": status}));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::parse;
    use serde_json::json;

    #[test]
    fn preserves_unicode_rename_and_special_names() {
        let raw = "R  新 文件.txt\0旧 文件.txt\0?? quote\"\nfile.txt\0 M src/a.rs\0";
        let files = match parse(raw.as_bytes()) {
            Ok(files) => files,
            Err(_) => panic!("valid porcelain status should parse"),
        };
        assert_eq!(files.len(), 3);
        assert_eq!(
            files[0],
            json!({"path":"新 文件.txt", "old_path":"旧 文件.txt", "status":"R "})
        );
        assert_eq!(files[1]["path"], "quote\"\nfile.txt");
        assert!(files[2]["old_path"].is_null());
        assert!(parse(b"R  new\0").is_err());
        assert!(parse(b"?? \xff\0").is_err());
    }
}
