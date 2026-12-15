//! The `--report` JSON and the `--describe` line (spec 0001, "Report" and
//! "Describe"; the shared core is the converter contract's §3 and §4,
//! `lumento-renew/specs/CONVERTER-CONTRACT.md`, and the way it is written
//! is mdi-convert spec 0001 §5's, copied: no code is shared).

use crate::sha256;
use crate::{Converted, JpegPath};

/// The report's own version: changes whenever a caller would need to.
pub const REPORT_VERSION: u32 = 1;
/// The converter contract's version this program follows.
pub const CONTRACT: u32 = 1;

/// The one line `--describe` writes, newline included. Fixed text: only
/// `version` is the crate's.
pub const DESCRIBE: &str = concat!(
    r#"{"contract":1,"tool":"fpx-convert","version":""#,
    env!("CARGO_PKG_VERSION"),
    r#"","input":{"magic_hex":["d0cf11e0a1b11ae1"],"name":"FlashPix photo","extensions":["fpx"]},"#,
    r#""output":{"extension":"jpg","name":"JPEG"},"#,
    r#""convert_options":["--format","jpeg","--lossless-only"],"#,
    r#""checks":["#,
    r#"{"id":"P1","name":"Photo size","scope":"file","evidence":"report: image.width, image.height; renew: the JPEG's size (ImageIO)","fail":"the photo's size differs from the original"},"#,
    r#"{"id":"P2","name":"Date and camera kept","scope":"file","evidence":"report: metadata.found, metadata.written","fail":"the photo's date or camera was not kept"},"#,
    r#"{"id":"F1","name":"One photo","scope":"file","evidence":"report: output.units","fail":"the photo was not written"},"#,
    r#"{"id":"F2","name":"JPEG opens","scope":"file","evidence":"renew: the JPEG opens in ImageIO","fail":"the JPEG does not open"}"#,
    "]}\n",
);

/// A JSON string literal: `"` and `\` escaped, every control character
/// U+0000 to U+001F written `\u00XX`, nothing else escaped.
fn string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn strings(out: &mut String, items: &[&str]) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        string(out, item);
    }
    out.push(']');
}

/// The start of every report: the core's first keys and `result`.
fn head(input: &[u8], result: &str) -> String {
    let mut out = format!(
        "{{\"report_version\":{REPORT_VERSION},\"contract\":{CONTRACT},\"tool\":\"fpx-convert\",\"version\":\"{}\",\"input\":{{\"bytes\":{},\"sha256\":\"{}\"}},\"result\":\"{result}\",",
        env!("CARGO_PKG_VERSION"),
        input.len(),
        sha256::hex(input),
    );
    out.push_str("\"refusal\":");
    out
}

/// The report of a converted file: `output` is the bytes written.
pub fn converted(input: &[u8], output: &[u8], done: &Converted) -> String {
    let f = &done.facts;
    let mut out = head(input, "converted");
    out.push_str(&format!(
        "null,\"output\":{{\"bytes\":{},\"sha256\":\"{}\",\"units\":1}},",
        output.len(),
        sha256::hex(output),
    ));
    out.push_str("\"dates\":{\"created\":");
    match &f.created {
        Some(created) => {
            string(&mut out, created);
            out.push_str(",\"created_from\":\"fpx-capture-date\"}");
        }
        None => out.push_str("null,\"created_from\":null}"),
    }
    out.push_str(&format!(
        ",\"image\":{{\"width\":{},\"height\":{},\"resolution\":{},\"tiles\":{{\"count\":{},\"decoded\":{}}}}},",
        f.width, f.height, f.resolution, f.tiles, done.tiles_decoded,
    ));
    out.push_str("\"jpeg\":");
    match done.jpeg_path {
        Some(path) => out.push_str(&format!("{{\"path\":\"{}\"}}", JpegPath::name(path))),
        None => out.push_str("null"),
    }
    out.push_str(",\"metadata\":{\"found\":");
    strings(&mut out, &f.metadata_found);
    out.push_str(",\"written\":");
    strings(&mut out, &f.exif_written);
    out.push_str("}}\n");
    out
}

/// The report of a refused file: nothing past the core but `null`s.
pub fn refused(input: &[u8], code: &str, detail: &str) -> String {
    let mut out = head(input, "refused");
    out.push_str("{\"code\":");
    string(&mut out, code);
    out.push_str(",\"detail\":");
    string(&mut out, detail);
    out.push_str(
        "},\"output\":null,\"dates\":null,\"image\":null,\"jpeg\":null,\"metadata\":null}\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::Facts;

    fn facts() -> Facts {
        Facts {
            width: 8,
            height: 4,
            resolution: 5,
            tiles: 2,
            metadata_found: vec!["camera_model", "capture_date"],
            exif_written: vec!["Model", "DateTimeOriginal"],
            created: Some("1997-12-25T15:29:39".into()),
        }
    }

    #[test]
    fn escaping_is_quote_backslash_and_controls_only() {
        let mut out = String::new();
        string(&mut out, "a\"b\\c\nd\u{1f}e\u{7f}é");
        assert_eq!(out, "\"a\\\"b\\\\c\\u000ad\\u001fe\u{7f}é\"");
    }

    #[test]
    fn describe_is_one_json_line() {
        assert!(DESCRIBE.ends_with("}\n"));
        assert_eq!(DESCRIBE.matches('\n').count(), 1);
    }

    #[test]
    fn a_converted_report_has_its_keys_in_order() {
        let done = Converted {
            facts: facts(),
            jpeg_path: Some(JpegPath::LosslessJoin),
            tiles_decoded: 2,
        };
        let text = converted(b"in", b"out", &done);
        let keys = [
            "report_version",
            "contract",
            "tool",
            "version",
            "input",
            "result",
            "refusal",
            "output",
            "dates",
            "image",
            "jpeg",
            "metadata",
        ];
        let mut at = 0;
        for key in keys {
            let found = text[at..].find(&format!("\"{key}\":")).expect(key);
            at += found;
        }
        assert!(text.contains("\"units\":1"));
        assert!(text.contains("\"path\":\"lossless-join\""));
    }

    #[test]
    fn a_png_report_has_a_null_jpeg_and_no_date_is_null() {
        let mut f = facts();
        f.created = None;
        let done = Converted {
            facts: f,
            jpeg_path: None,
            tiles_decoded: 2,
        };
        let text = converted(b"in", b"out", &done);
        assert!(text.contains("\"jpeg\":null"));
        assert!(text.contains("\"dates\":{\"created\":null,\"created_from\":null}"));
    }

    #[test]
    fn a_refused_report_has_null_output_and_dates() {
        let text = refused(b"in", "not_cfbf", "a \"detail\"\n");
        assert!(text.contains("\"result\":\"refused\""));
        assert!(text.contains(
            "\"refusal\":{\"code\":\"not_cfbf\",\"detail\":\"a \\\"detail\\\"\\u000a\"}"
        ));
        assert!(text.contains("\"output\":null,\"dates\":null"));
    }
}
