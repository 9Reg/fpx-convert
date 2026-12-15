//! `--creator <text>` (spec 0001, "Creator"): the built binary on synthetic
//! FlashPix files. The EXIF is read back by a small reader here that
//! shares no code with the crate.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::Spec;
use serde_json::Value;
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_fpx-convert");
const SOFTWARE: u16 = 0x0131;

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("fpx-convert-creator-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A joinable photo with a camera model and a capture date.
fn photo() -> Vec<u8> {
    common::with_image_info(
        &common::fpx(&common::make(&Spec::new(150, 100))),
        Some("Test Cam 1"),
        Some(common::FILETIME_1997),
    )
}

/// A joinable photo with no `Image Info`, so no EXIF of its own.
fn bare() -> Vec<u8> {
    common::fpx(&common::make(&Spec::new(150, 100)))
}

fn run_stdio(args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(BIN)
        .args(["--stdin", "--stdout"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A run refused before it reads leaves the pipe closed: ignore that.
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

fn run_file(args: &[&str], input: &Path, output: &Path) -> Output {
    Command::new(BIN)
        .args(args)
        .arg(input)
        .arg(output)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The TIFF payload of a PNG `eXIf` chunk or a JPEG `APP1 Exif` segment.
fn tiff(image: &[u8]) -> Option<&[u8]> {
    if image.starts_with(b"\x89PNG") {
        let mut at = 8;
        while at + 8 <= image.len() {
            let len = u32::from_be_bytes(image[at..at + 4].try_into().unwrap()) as usize;
            if &image[at + 4..at + 8] == b"eXIf" {
                return Some(&image[at + 8..at + 8 + len]);
            }
            at += 12 + len;
        }
        None
    } else {
        assert!(image.starts_with(&[0xff, 0xd8]));
        let mut at = 2;
        while at + 4 <= image.len() && image[at] == 0xff && image[at + 1] != 0xda {
            let len = u16::from_be_bytes([image[at + 2], image[at + 3]]) as usize;
            let body = &image[at + 4..at + 2 + len];
            if image[at + 1] == 0xe1 && body.starts_with(b"Exif\0\0") {
                return Some(&body[6..]);
            }
            at += 2 + len;
        }
        None
    }
}

/// IFD0's tags in file order, and the text of the `Software` tag if any.
fn ifd0(image: &[u8]) -> Option<(Vec<u16>, Option<String>)> {
    let t = tiff(image)?;
    assert_eq!(&t[..2], b"II");
    let at = u32::from_le_bytes(t[4..8].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes(t[at..at + 2].try_into().unwrap()) as usize;
    let mut tags = Vec::new();
    let mut software = None;
    for i in 0..count {
        let e = &t[at + 2 + i * 12..at + 14 + i * 12];
        let tag = u16::from_le_bytes([e[0], e[1]]);
        tags.push(tag);
        if tag == SOFTWARE {
            assert_eq!(u16::from_le_bytes([e[2], e[3]]), 2, "ASCII");
            let n = u32::from_le_bytes(e[4..8].try_into().unwrap()) as usize;
            let bytes = if n <= 4 {
                e[8..8 + n].to_vec()
            } else {
                let off = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
                t[off..off + n].to_vec()
            };
            assert_eq!(bytes.last(), Some(&0), "NUL-terminated");
            software = Some(String::from_utf8(bytes[..n - 1].to_vec()).unwrap());
        }
    }
    Some((tags, software))
}

#[test]
fn creator_is_the_software_tag_in_png_and_jpeg_in_both_modes() {
    let dir = temp_dir("both");
    let input = dir.join("in.fpx");
    std::fs::write(&input, photo()).unwrap();
    for (format, text) in [
        ("png", "lumento RENEW 1.0"),
        ("jpeg", "lumento RENEW 1.0"),
        ("png", "ab"), // inline in the IFD entry
        ("jpeg", "-- ~ \"x\" \\"),
    ] {
        let by_file = {
            let output = dir.join(format!("out-{format}"));
            let out = run_file(&["--creator", text, "--format", format], &input, &output);
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            let bytes = std::fs::read(&output).unwrap();
            std::fs::remove_file(&output).unwrap();
            bytes
        };
        let out = run_stdio(&["--format", format, "--creator", text], &photo());
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(out.stdout, by_file, "{format} {text}");
        let (tags, software) = ifd0(&by_file).unwrap();
        // Model, Software, ExifIFD pointer: IFD0's tags ascend.
        assert_eq!(tags, [0x0110, SOFTWARE, 0x8769], "{format}");
        assert_eq!(software.as_deref(), Some(text), "{format}");
    }
    assert_eq!(names(&dir), ["in.fpx"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn creator_alone_gives_a_file_without_metadata_an_exif() {
    for format in ["png", "jpeg"] {
        let plain = run_stdio(&["--format", format], &bare());
        assert_eq!(plain.status.code(), Some(0));
        assert!(tiff(&plain.stdout).is_none(), "{format}: no EXIF today");
        let out = run_stdio(&["--format", format, "--creator", "x"], &bare());
        assert_eq!(out.status.code(), Some(0));
        let (tags, software) = ifd0(&out.stdout).unwrap();
        assert_eq!(tags, [SOFTWARE]);
        assert_eq!(software.as_deref(), Some("x"));
    }
}

/// ONE calls `--stdin --stdout` (with `--format jpeg`) and depends on the
/// bytes: without `--creator` they are what they were before the option.
/// The hashes were taken from the build before `--creator` existed (`4620df6`).
#[test]
fn without_creator_the_output_bytes_are_unchanged() {
    for (format, want) in [
        (
            "png",
            "17ef0378fe90cb2f2636b2c05685c11db15ae64c3abf6f5793d85a85b45047b5",
        ),
        (
            "jpeg",
            "f65878f4720c7e409287e9177529a02271ce5013ce90066d272c0c354bdf0c8d",
        ),
    ] {
        let out = run_stdio(&["--format", format], &photo());
        assert_eq!(out.status.code(), Some(0));
        let (tags, software) = ifd0(&out.stdout).unwrap();
        assert_eq!(tags, [0x0110, 0x8769]);
        assert!(software.is_none());
        assert_eq!(sha(&out.stdout), want, "{format}");
    }
}

#[test]
fn an_empty_creator_writes_no_tag_and_changes_no_byte() {
    for format in ["png", "jpeg"] {
        let plain = run_stdio(&["--format", format], &photo());
        let empty = run_stdio(&["--format", format, "--creator", ""], &photo());
        assert_eq!(empty.status.code(), Some(0), "{empty:?}");
        assert_eq!(empty.stdout, plain.stdout, "{format}");
    }
    let dir = temp_dir("empty");
    let input = dir.join("in.fpx");
    std::fs::write(&input, bare()).unwrap();
    let out = run_file(
        &[
            "--creator",
            "",
            "--report",
            dir.join("r.json").to_str().unwrap(),
        ],
        &input,
        &dir.join("o.png"),
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report: Value =
        serde_json::from_slice(&std::fs::read(dir.join("r.json")).unwrap()).unwrap();
    assert_eq!(report["metadata"]["written"], serde_json::json!([]));
    assert!(tiff(&std::fs::read(dir.join("o.png")).unwrap()).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_report_names_software_as_written() {
    let dir = temp_dir("report");
    let input = dir.join("in.fpx");
    for (file, found, written) in [
        (
            photo(),
            serde_json::json!(["camera_model", "capture_date"]),
            serde_json::json!(["Model", "DateTimeOriginal", "Software"]),
        ),
        (
            bare(),
            serde_json::json!([]),
            serde_json::json!(["Software"]),
        ),
    ] {
        std::fs::write(&input, &file).unwrap();
        for format in ["png", "jpeg"] {
            let output = dir.join(format!("o-{format}"));
            let report = dir.join(format!("r-{format}.json"));
            let out = run_file(
                &[
                    "--report",
                    report.to_str().unwrap(),
                    "--creator",
                    "lumento RENEW 1.0",
                    "--format",
                    format,
                ],
                &input,
                &output,
            );
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            let r: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
            assert_eq!(r["metadata"]["found"], found);
            assert_eq!(r["metadata"]["written"], written);
            std::fs::remove_file(&output).unwrap();
            std::fs::remove_file(&report).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_refused_file_reports_nothing_written_and_creator_changes_nothing() {
    let dir = temp_dir("refused");
    let input = dir.join("in.fpx");
    std::fs::write(&input, b"not a compound file").unwrap();
    let report = dir.join("r.json");
    let out = run_file(
        &["--report", report.to_str().unwrap(), "--creator", "x"],
        &input,
        &dir.join("o.png"),
    );
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(names(&dir), ["in.fpx", "r.json"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn creator_after_the_double_dash_form_and_its_value_may_start_with_a_dash() {
    let dir = temp_dir("dash");
    let input = dir.join("in.fpx");
    std::fs::write(&input, bare()).unwrap();
    let output = dir.join("o.png");
    let out = Command::new(BIN)
        .args(["--creator", "--format", "--"])
        .arg(&input)
        .arg(&output)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let (_, software) = ifd0(&std::fs::read(&output).unwrap()).unwrap();
    assert_eq!(software.as_deref(), Some("--format"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn creator_limits_are_1000_printable_ascii_characters() {
    let exactly = "a".repeat(1000);
    let out = run_stdio(&["--creator", &exactly], &bare());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(ifd0(&out.stdout).unwrap().1.as_deref(), Some(&*exactly));
    // U+0020 and U+007E are the ends of the range.
    let out = run_stdio(&["--creator", " ~"], &bare());
    assert_eq!(ifd0(&out.stdout).unwrap().1.as_deref(), Some(" ~"));
}

#[test]
fn a_bad_creator_is_exit_2_before_anything_is_read_or_written() {
    let dir = temp_dir("usage");
    let input = dir.join("in.fpx");
    std::fs::write(&input, bare()).unwrap();
    let output = dir.join("o.png");
    let report = dir.join("r.json");
    let too_long = "a".repeat(1001);
    let bad: Vec<Vec<&str>> = vec![
        vec!["--creator", "a", "--creator", "b"],
        vec!["--creator", "", "--creator", ""],
        vec!["--creator", &too_long],
        vec!["--creator", "caf\u{e9}"],
        vec!["--creator", "tab\there"],
        vec!["--creator", "new\nline"],
        vec!["--creator", "del\u{7f}"],
        vec!["--creator", "\u{1f4f7}"],
        vec!["--creator"],
    ];
    for args in &bad {
        // File mode, with the report; the input is there and is not read.
        let out = Command::new(BIN)
            .args(args)
            .args(["--report", report.to_str().unwrap()])
            .arg(&input)
            .arg(&output)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with("fpx-convert: usage: "), "{err:?}");
        assert_eq!(names(&dir), ["in.fpx"], "{args:?}");
        // Stdio mode: nothing on stdout.
        let out = run_stdio(args, &bare());
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    // A creator that is not UTF-8 is the same usage error.
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let out = Command::new(BIN)
            .arg("--creator")
            .arg(std::ffi::OsStr::from_bytes(b"\xff"))
            .arg(&input)
            .arg(&output)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(names(&dir), ["in.fpx"]);
    }
    // `--creator` stands apart from `--help`-like words only as `--describe`
    // does: with it, a usage error.
    let out = Command::new(BIN)
        .args(["--describe", "--creator", "x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    std::fs::remove_dir_all(&dir).unwrap();
}
