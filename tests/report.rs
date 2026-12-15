//! `--report` and `--describe` (spec 0001, "Report" and "Describe"): the
//! built binary on synthetic FlashPix files. Reports are read back with
//! `serde_json` and hashed with `sha2`, which share no code with the crate.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::Spec;
use serde_json::Value;
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_fpx-convert");

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("fpx-convert-report-{}-{name}", std::process::id()));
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

fn joinable() -> Vec<u8> {
    common::fpx(&common::make(&Spec::new(150, 100)))
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Runs `args` with `input` and `output` last, `--report` first.
fn run_report(args: &[&str], input: &Path, output: &Path, report: &Path) -> Output {
    Command::new(BIN)
        .arg("--report")
        .arg(report)
        .args(args)
        .arg(input)
        .arg(output)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap();
    assert!(
        text.ends_with("}\n") && text.matches('\n').count() == 1,
        "one line"
    );
    serde_json::from_str(&text).unwrap()
}

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

// ---- --describe ----

/// The line in the spec's "Describe" section, with `<version>` filled in.
fn spec_describe() -> String {
    let spec = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("specs/0001-fpx-conversion-pipeline.md"),
    )
    .unwrap();
    let section = spec.split("### Describe").nth(1).expect("the section");
    let block = section.split("```json\n").nth(1).expect("its block");
    let line = block.split("\n```").next().unwrap();
    assert!(!line.contains('\n'), "the spec shows it on one line");
    format!("{}\n", line.replace("<version>", env!("CARGO_PKG_VERSION")))
}

#[test]
fn describe_is_the_spec_text_exactly_and_parses() {
    let out = run(&["--describe"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text, spec_describe());

    let d: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        keys(&d),
        [
            "contract",
            "tool",
            "version",
            "input",
            "output",
            "convert_options",
            "checks"
        ]
    );
    assert_eq!(d["contract"], 1);
    assert_eq!(d["tool"], "fpx-convert");
    assert_eq!(d["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(keys(&d["input"]), ["magic_hex", "name", "extensions"]);
    assert_eq!(d["input"]["magic_hex"][0], "d0cf11e0a1b11ae1");
    assert_eq!(d["output"]["extension"], "jpg");
    assert_eq!(
        d["convert_options"],
        serde_json::json!(["--format", "jpeg", "--lossless-only"])
    );
    let ids: Vec<&str> = d["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            assert_eq!(keys(c), ["id", "name", "scope", "evidence", "fail"]);
            assert_eq!(c["scope"], "file");
            c["id"].as_str().unwrap()
        })
        .collect();
    assert_eq!(ids, ["P1", "P2", "F1", "F2"]);
}

#[test]
fn describe_with_anything_else_is_exit_2() {
    let dir = temp_dir("describe-usage");
    let report = dir.join("r.json");
    let report = report.to_str().unwrap();
    for args in [
        &["--describe", "--format", "png"][..],
        &["--describe", "--lossless-only"],
        &["--describe", "--creator", "x"],
        &["--describe", "--report", report],
        &["--describe", "x"],
        &["--describe", "--stdin", "--stdout"],
        &["--describe", "--help"],
        &["--describe", "--version"],
        &["--describe", "--describe"],
        &["--describe", "in.fpx", "out.jpg"],
        &["--", "--describe"],
        &["--describe", "--"],
        &["--version", "--"],
        &["--help", "--"],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with("fpx-convert: usage: "), "{err:?}");
    }
    assert!(names(&dir).is_empty());
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn describe_to_a_full_stdout_is_exit_5() {
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let out = Command::new(BIN)
        .arg("--describe")
        .stdout(full)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("fpx-convert: cannot write stdout: "));
}

// ---- --report: converted ----

#[test]
fn a_converted_report_has_the_core_and_the_hashes_of_the_files() {
    let dir = temp_dir("converted");
    let input = dir.join("in.fpx");
    let fpx = common::with_image_info(&joinable(), Some("Test Cam 1"), Some(common::FILETIME_1997));
    std::fs::write(&input, &fpx).unwrap();
    for (format, path) in [("jpeg", "lossless-join"), ("png", "")] {
        let output = dir.join(format!("out.{format}"));
        let report = dir.join(format!("{format}.json"));
        let out = run_report(
            &["--format", format, "--lossless-only"],
            &input,
            &output,
            &report,
        );
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());

        let r = json(&report);
        assert_eq!(
            keys(&r),
            [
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
                "metadata"
            ]
        );
        assert_eq!(r["report_version"], 1);
        assert_eq!(r["contract"], 1);
        assert_eq!(r["tool"], "fpx-convert");
        assert_eq!(r["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(r["result"], "converted");
        assert!(r["refusal"].is_null());
        assert_eq!(keys(&r["input"]), ["bytes", "sha256"]);
        assert_eq!(r["input"]["bytes"], fpx.len());
        assert_eq!(r["input"]["sha256"], sha(&fpx));
        let written = std::fs::read(&output).unwrap();
        assert_eq!(keys(&r["output"]), ["bytes", "sha256", "units"]);
        assert_eq!(r["output"]["bytes"], written.len());
        assert_eq!(r["output"]["sha256"], sha(&written));
        assert_eq!(r["output"]["units"], 1);
        assert_eq!(r["dates"]["created"], "1997-12-25T15:29:39");
        assert_eq!(r["dates"]["created_from"], "fpx-capture-date");
        assert_eq!(
            keys(&r["image"]),
            ["width", "height", "resolution", "tiles"]
        );
        assert_eq!(r["image"]["width"], 150);
        assert_eq!(r["image"]["height"], 100);
        assert_eq!(r["image"]["resolution"], 0);
        assert_eq!(r["image"]["tiles"]["count"], 6);
        assert_eq!(r["image"]["tiles"]["decoded"], 6);
        assert_eq!(
            r["metadata"],
            serde_json::json!({"found": ["camera_model", "capture_date"],
                               "written": ["Model", "DateTimeOriginal"]})
        );
        if path.is_empty() {
            assert!(r["jpeg"].is_null(), "png has no jpeg path");
        } else {
            assert_eq!(r["jpeg"], serde_json::json!({ "path": path }));
        }
    }
    // Only the inputs, the two outputs and their reports are there.
    assert_eq!(
        names(&dir),
        ["in.fpx", "jpeg.json", "out.jpeg", "out.png", "png.json"]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_re_encoded_jpeg_says_so_and_a_file_without_metadata_has_null_dates() {
    let dir = temp_dir("reencoded");
    let input = dir.join("in.fpx");
    // Not joinable (the tile is not a whole number of MCUs), no Image Info.
    let s = common::make(&Spec {
        tile: 40,
        ..Spec::new(80, 80)
    });
    std::fs::write(&input, common::fpx(&s)).unwrap();
    let (output, report) = (dir.join("out.jpg"), dir.join("r.json"));
    let out = run_report(&["--format", "jpeg"], &input, &output, &report);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = json(&report);
    assert_eq!(r["jpeg"]["path"], "re-encoded");
    assert_eq!(r["image"]["tiles"]["decoded"], r["image"]["tiles"]["count"]);
    assert!(r["dates"]["created"].is_null() && r["dates"]["created_from"].is_null());
    assert_eq!(
        r["metadata"],
        serde_json::json!({"found": [], "written": []})
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_join_refused_at_a_later_tile_reports_each_tile_decoded_once() {
    let dir = temp_dir("later-refusal");
    let input = dir.join("in.fpx");
    // Tile 1 has other quantisation tables than tile 0: the join decodes
    // tile 0, refuses tile 1, and the re-encode decodes every tile again.
    let s = common::make(&Spec {
        own_tables: true,
        quality: |n| if n == 0 { 90 } else { 40 },
        ..Spec::new(128, 64)
    });
    std::fs::write(&input, common::fpx(&s)).unwrap();
    let (output, report) = (dir.join("out.jpg"), dir.join("r.json"));
    let out = run_report(&["--format", "jpeg"], &input, &output, &report);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = json(&report);
    assert_eq!(r["jpeg"]["path"], "re-encoded");
    assert_eq!(r["image"]["tiles"]["count"], 2);
    assert_eq!(r["image"]["tiles"]["decoded"], 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_date_exif_cannot_hold_is_found_and_not_written() {
    let dir = temp_dir("zero-date");
    let input = dir.join("in.fpx");
    std::fs::write(&input, common::with_image_info(&joinable(), None, Some(0))).unwrap();
    let (output, report) = (dir.join("out.png"), dir.join("r.json"));
    let out = run_report(&[], &input, &output, &report);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = json(&report);
    assert_eq!(
        r["metadata"],
        serde_json::json!({"found": ["capture_date"], "written": []})
    );
    assert!(r["dates"]["created"].is_null());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_report_is_written_whatever_its_name_starts_with() {
    // `--report`'s value is the next argument, whatever it starts with.
    let dir = temp_dir("dash-name");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let out = Command::new(BIN)
        .current_dir(&dir)
        .args(["--report", "--r.json", "in.fpx", "out.png"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(names(&dir), ["--r.json", "in.fpx", "out.png"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---- --report: refused ----

fn no_resolutions() -> Vec<u8> {
    let mut cf = cfb::CompoundFile::create(std::io::Cursor::new(Vec::new())).unwrap();
    cf.create_storage("/Data Object Store 000001").unwrap();
    let mut set = Vec::new();
    set.extend_from_slice(&0xFFFEu16.to_le_bytes());
    set.extend_from_slice(&[0u8; 26]);
    set[24..28].copy_from_slice(&1u32.to_le_bytes());
    set.extend_from_slice(&[0u8; 16]);
    set.extend_from_slice(&48u32.to_le_bytes());
    set.extend_from_slice(&8u32.to_le_bytes());
    set.extend_from_slice(&0u32.to_le_bytes());
    cf.create_stream("/Data Object Store 000001/\u{5}Image Contents")
        .unwrap()
        .write_all(&set)
        .unwrap();
    cf.into_inner().into_inner()
}

/// One synthetic file for each refusal code that can be made without a
/// real photo: (code, the file, the options).
fn refusals() -> Vec<(&'static str, Vec<u8>, &'static [&'static str])> {
    let base = common::make(&Spec::new(150, 100));
    let unsupported_compression = common::Synthetic {
        compression: 1,
        ..common::make(&Spec::new(150, 100))
    };
    let mut corrupt_tile = common::make(&Spec::new(150, 100));
    corrupt_tile.tiles[0].truncate(1);
    let zero_width = common::Header {
        width: 0,
        height: base.height,
        tile: base.tile,
        tile_count: None,
    };
    let too_large = common::Header {
        width: 70_000,
        height: 70_000,
        tile: base.tile,
        tile_count: None,
    };
    let gray = common::make(&Spec {
        gray: true,
        ..Spec::new(150, 100)
    });
    let mut cf = cfb::CompoundFile::create(std::io::Cursor::new(Vec::new())).unwrap();
    cf.create_stream("/Unrelated")
        .unwrap()
        .write_all(b"hi")
        .unwrap();
    let png: &[&str] = &[];
    let lossless: &[&str] = &["--format", "jpeg", "--lossless-only"];
    vec![
        ("not_cfbf", b"not a compound file".to_vec(), png),
        ("not_flashpix", cf.into_inner().into_inner(), png),
        ("missing_structure", no_resolutions(), png),
        (
            "corrupt_structure",
            common::fpx_with(&base, &zero_width),
            png,
        ),
        (
            "unsupported_compression",
            common::fpx(&unsupported_compression),
            png,
        ),
        ("unsupported_pixel_format", common::fpx(&gray), png),
        ("corrupt_tile", common::fpx(&corrupt_tile), png),
        ("too_large", common::fpx_with(&base, &too_large), png),
        (
            "not_joinable",
            common::fpx(&common::make(&Spec {
                tile: 40,
                ..Spec::new(80, 80)
            })),
            lossless,
        ),
    ]
}

#[test]
fn every_refusal_kind_writes_a_report_with_its_code_and_no_output() {
    let dir = temp_dir("refused");
    let mut seen = Vec::new();
    for (code, bytes, args) in refusals() {
        let input = dir.join("in.fpx");
        std::fs::write(&input, &bytes).unwrap();
        let (output, report) = (dir.join("out.bin"), dir.join("r.json"));
        let out = run_report(args, &input, &output, &report);
        assert_eq!(out.status.code(), Some(3), "{code}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            err.starts_with(&format!("fpx-convert: {code}: ")),
            "{code}: {err:?}"
        );

        let r = json(&report);
        assert_eq!(r["result"], "refused");
        assert_eq!(r["refusal"]["code"], code);
        assert_eq!(keys(&r["refusal"]), ["code", "detail"]);
        // The detail is the stderr line's words after the code.
        let detail = err
            .trim_end()
            .strip_prefix(&format!("fpx-convert: {code}: "))
            .unwrap();
        assert_eq!(r["refusal"]["detail"], detail);
        for key in ["output", "dates", "image", "jpeg", "metadata"] {
            assert!(r[key].is_null(), "{code}: {key}");
        }
        assert_eq!(r["input"]["bytes"], bytes.len());
        assert_eq!(r["input"]["sha256"], sha(&bytes));
        // The report alone: no output, no temporary file.
        assert_eq!(names(&dir), ["in.fpx", "r.json"], "{code}");
        std::fs::remove_file(&input).unwrap();
        std::fs::remove_file(&report).unwrap();
        seen.push(code);
    }
    // Every code of the spec's list but none is a bug or a file-system fault.
    for refusal in fpx_convert::error::Refusal::ALL {
        assert!(seen.contains(&refusal.code()), "{}", refusal.code());
    }
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn a_refusal_without_a_report_option_writes_no_report() {
    let dir = temp_dir("refused-plain");
    let input = dir.join("in.fpx");
    std::fs::write(&input, b"not a compound file").unwrap();
    let out = run(&[
        input.to_str().unwrap(),
        dir.join("out.png").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(names(&dir), ["in.fpx"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---- --report: never overwritten, usage, faults ----

#[test]
fn an_existing_report_is_exit_4_before_anything_is_read() {
    let dir = temp_dir("report-exists");
    // The input does not exist: were it read first, the exit would be 5.
    let input = dir.join("missing.fpx");
    let (output, report) = (dir.join("out.png"), dir.join("r.json"));
    std::fs::write(&report, b"keep me").unwrap();
    let out = run_report(&[], &input, &output, &report);
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        err,
        format!("fpx-convert: {}: already exists\n", report.display())
    );
    assert_eq!(std::fs::read(&report).unwrap(), b"keep me");
    assert_eq!(names(&dir), ["r.json"]);

    // The output existing, too, is 4; and a refusable file's report is not written.
    std::fs::remove_file(&report).unwrap();
    std::fs::write(&output, b"keep me too").unwrap();
    std::fs::write(&input, b"not a compound file").unwrap();
    let out = run_report(&[], &input, &output, &report);
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(names(&dir), ["missing.fpx", "out.png"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_dangling_link_at_the_report_is_exit_4_and_not_followed() {
    let dir = temp_dir("report-link");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let (link, target) = (dir.join("r.json"), dir.join("nowhere.json"));
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let out = run_report(&[], &input, &dir.join("out.png"), &link);
    assert_eq!(out.status.code(), Some(4));
    assert!(!target.exists());
    assert_eq!(names(&dir), ["in.fpx", "r.json"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_report_with_stdin_or_stdout_is_a_usage_error() {
    let dir = temp_dir("report-stdio");
    let report = dir.join("r.json");
    let report = report.to_str().unwrap();
    for args in [
        &["--stdin", "--stdout", "--report", report][..],
        &["--report", report, "--stdout", "--stdin"],
        &["--stdin", "--report", report, "in.fpx", "out.png"],
        &["--stdout", "--report", report, "in.fpx", "out.png"],
        &["--report"],
        &["--report", report, "--report", report, "in.fpx", "out.png"],
        // The output and the report at one path as given.
        &["--report", "same", "in.fpx", "same"],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("fpx-convert: usage: "));
    }
    assert!(names(&dir).is_empty());
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn escaping_a_control_character_in_a_path_in_stderr_not_in_the_report() {
    // The report holds no path; the one fault line escapes it (spec 0001
    // "Exit codes"). A report path with a newline in it is written there.
    let dir = temp_dir("control");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let report = dir.join("r\nx.json");
    let out = run_report(&[], &input, &dir.join("out.png"), &report);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = json(&report);
    assert_eq!(r["result"], "converted");
    // Existing now: exit 4, and its one line shows the newline as \u{a}.
    let out = run_report(&[], &input, &dir.join("out2.png"), &report);
    assert_eq!(out.status.code(), Some(4));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("r\\u{a}x.json: already exists"), "{err:?}");
    assert_eq!(err.lines().count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn an_existing_output_is_exit_4_even_when_the_report_lookup_faults() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("early-order");
    let locked = dir.join("locked");
    std::fs::create_dir(&locked).unwrap();
    let output = dir.join("out.png");
    std::fs::write(&output, b"keep me").unwrap();
    let report = locked.join("r.json");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root can look inside anyway: then there is no fault to order.
    if std::fs::symlink_metadata(&report).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
        let out = run_report(&[], &dir.join("in.fpx"), &output, &report);
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        // And with no existing path the fault is 5.
        let out = run_report(&[], &dir.join("in.fpx"), &dir.join("fresh.png"), &report);
        assert_eq!(out.status.code(), Some(5), "{out:?}");
    }
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_report_that_cannot_be_written_removes_the_output_too() {
    // The report's folder is missing: the run fails (5) and neither file stays.
    let dir = temp_dir("report-io");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let report = dir.join("no-such-folder").join("r.json");
    let out = run_report(&[], &input, &dir.join("out.png"), &report);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    // The fault line names the report's path, not the output's.
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("cannot write {}", report.display())),
        "{err:?}"
    );
    assert_eq!(names(&dir), ["in.fpx"]);

    // A refused file whose report cannot be written is that fault, 5, not 3.
    std::fs::write(&input, b"not a compound file").unwrap();
    let out = run_report(&[], &input, &dir.join("out.png"), &report);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert_eq!(names(&dir), ["in.fpx"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stdio_mode_is_unchanged_by_the_report_option_existing() {
    let mut child = Command::new(BIN)
        .args(["--stdin", "--stdout", "--format", "jpeg"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&joinable()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.starts_with(&[0xFF, 0xD8]));
    assert!(out.stderr.is_empty());
}
