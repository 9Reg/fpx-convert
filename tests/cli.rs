//! Runs the built binary on synthetic FlashPix files: what reaches stdout,
//! which exit code and refusal code, that an output is never overwritten,
//! and that nothing (no output, no temporary file) is left on error.
//! Exit 1 (a bug) cannot be reached from the command line; its mapping is
//! a unit test in `src/main.rs`.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::Spec;

const BIN: &str = env!("CARGO_BIN_EXE_fpx-convert");

fn run_stdio(args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(BIN)
        .args(["--stdin", "--stdout"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

/// A fresh folder for one test's files, removed by the test.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fpx-convert-cli-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn joinable() -> Vec<u8> {
    common::fpx(&common::make(&Spec::new(150, 100)))
}

/// Not joinable: the tile size is not a whole number of 16 x 16 MCUs.
fn not_joinable() -> Vec<u8> {
    common::fpx(&common::make(&Spec {
        tile: 40,
        ..Spec::new(80, 80)
    }))
}

/// Damaged: tile 0 cut to one byte, so no JPEG SOI.
fn corrupt_tile() -> Vec<u8> {
    let mut s = common::make(&Spec::new(150, 100));
    s.tiles[0].truncate(1);
    common::fpx(&s)
}

/// Runs the binary in file mode.
fn run_file(args: &[&str], input: &Path, output: &Path) -> Output {
    Command::new(BIN)
        .args(args)
        .arg(input)
        .arg(output)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// stderr is the one line `fpx-convert: <code>: <detail>`.
fn assert_refused(out: &Output, code: &str) {
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    let prefix = format!("fpx-convert: {code}: ");
    assert!(err.starts_with(&prefix), "want {prefix:?}, got {err:?}");
    assert_eq!(err.lines().count(), 1, "{err:?}");
}

fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8]) && bytes.ends_with(&[0xFF, 0xD9])
}

#[test]
fn stdio_jpeg_writes_a_jpeg_to_stdout() {
    for extra in [&[][..], &["--lossless-only"][..]] {
        let mut args = vec!["--format", "jpeg"];
        args.extend_from_slice(extra);
        let out = run_stdio(&args, &joinable());
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert!(is_jpeg(&out.stdout));
        let (_, w, h, _) = common::decode(&out.stdout);
        assert_eq!((w, h), (150, 100));
    }
}

#[test]
fn stdio_falls_back_without_lossless_only() {
    let out = run_stdio(&["--format", "jpeg"], &not_joinable());
    assert_eq!(out.status.code(), Some(0));
    assert!(is_jpeg(&out.stdout));
}

#[test]
fn stdio_lossless_only_on_a_non_joinable_file_exits_3_with_empty_stdout() {
    let out = run_stdio(&["--format", "jpeg", "--lossless-only"], &not_joinable());
    assert_refused(&out, "not_joinable");
    assert!(out.stdout.is_empty());
}

#[test]
fn stdio_error_writes_nothing_to_stdout() {
    for format in ["jpeg", "png"] {
        let out = run_stdio(&["--format", format], b"not a FlashPix file");
        assert_refused(&out, "not_cfbf");
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn a_corrupt_tile_is_corrupt_tile_not_not_joinable() {
    for args in [
        &["--format", "jpeg", "--lossless-only"][..],
        &["--format", "jpeg"][..],
        &["--format", "png"][..],
    ] {
        let out = run_stdio(args, &corrupt_tile());
        assert_refused(&out, "corrupt_tile");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn usage_errors_exit_2_and_write_nothing() {
    let dir = temp_dir("usage");
    let output = dir.join("out.png");
    let output = output.to_str().unwrap();
    for args in [
        &[][..],
        &["--format"][..],
        &["--format", "gif", "in.fpx", output][..],
        &["in.fpx", output, "extra"][..],
        &["--stdin"][..],
        &["--format", "png", "--format", "jpeg", "in.fpx", output][..],
        &["--lossless-only", "--lossless-only", "in.fpx", output][..],
    ] {
        let out = Command::new(BIN)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        // One line, prefixed, as every other fault (converter contract 2).
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with("fpx-convert: usage: "), "{err:?}");
        assert_eq!(err.lines().count(), 1, "{err:?}");
    }
    assert!(names(&dir).is_empty());
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn file_mode_converts_and_leaves_only_the_output() {
    let dir = temp_dir("converts");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let output = dir.join("out.jpg");
    let out = run_file(&["--format", "jpeg"], &input, &output);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    assert!(is_jpeg(&std::fs::read(&output).unwrap()));
    assert_eq!(names(&dir), ["in.fpx", "out.jpg"]);

    // Without --lossless-only a non-joinable file is re-encoded.
    std::fs::write(&input, not_joinable()).unwrap();
    let output2 = dir.join("out2.jpg");
    let out = run_file(&["--format", "jpeg"], &input, &output2);
    assert_eq!(out.status.code(), Some(0));
    assert!(is_jpeg(&std::fs::read(&output2).unwrap()));

    for f in [&input, &output, &output2] {
        std::fs::remove_file(f).unwrap();
    }
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn an_existing_output_is_exit_4_and_untouched() {
    let dir = temp_dir("exists");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let output = dir.join("out.jpg");
    std::fs::write(&output, b"keep me").unwrap();
    // Even a file that would be refused: the early check comes first.
    for args in [&["--format", "jpeg"][..], &["--lossless-only"][..]] {
        let out = run_file(args, &input, &output);
        assert_eq!(out.status.code(), Some(4), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.ends_with(": already exists\n"), "{err:?}");
        assert_eq!(std::fs::read(&output).unwrap(), b"keep me");
        assert_eq!(names(&dir), ["in.fpx", "out.jpg"]);
    }

    // A dangling link at the output name is there too: exit 4, not followed.
    #[cfg(unix)]
    {
        let link = dir.join("link.jpg");
        let target = dir.join("nowhere.jpg");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let out = run_file(&[], &input, &link);
        assert_eq!(out.status.code(), Some(4));
        assert!(!target.exists());
        std::fs::remove_file(&link).unwrap();
    }

    for f in [&input, &output] {
        std::fs::remove_file(f).unwrap();
    }
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn a_refusal_leaves_no_output_and_no_temporary_file() {
    let dir = temp_dir("refused");
    let cases: [(&[&str], Vec<u8>, &str); 3] = [
        (
            &["--format", "jpeg", "--lossless-only"],
            not_joinable(),
            "not_joinable",
        ),
        (
            &["--format", "jpeg"],
            b"not a FlashPix file".to_vec(),
            "not_cfbf",
        ),
        (&["--format", "png"], corrupt_tile(), "corrupt_tile"),
    ];
    for (args, bytes, code) in cases {
        let input = dir.join("in.fpx");
        std::fs::write(&input, bytes).unwrap();
        let output = dir.join("out.jpg");
        let out = run_file(args, &input, &output);
        assert_refused(&out, code);
        assert_eq!(names(&dir), ["in.fpx"], "{code}");
        std::fs::remove_file(&input).unwrap();
    }
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn file_system_faults_are_exit_5_with_nothing_left() {
    let dir = temp_dir("io");
    let output = dir.join("out.png");

    // No such input.
    let out = run_file(&[], &dir.join("missing.fpx"), &output);
    assert_eq!(out.status.code(), Some(5));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("fpx-convert: cannot read "), "{err:?}");

    // The input is a folder.
    let sub = dir.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let out = run_file(&[], &sub, &output);
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a regular file"));

    // The output's folder does not exist: converted, then not written.
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let out = run_file(&[], &input, &dir.join("no-such-folder").join("out.png"));
    assert_eq!(out.status.code(), Some(5));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("fpx-convert: cannot write "), "{err:?}");

    assert_eq!(names(&dir), ["in.fpx", "sub"]);
    std::fs::remove_file(&input).unwrap();
    std::fs::remove_dir(&sub).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

/// Paths are taken as bytes: a name that is not UTF-8 is written as given.
#[cfg(target_os = "linux")]
#[test]
fn a_non_utf8_output_name_is_written() {
    use std::os::unix::ffi::OsStrExt;
    let dir = temp_dir("bytes");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let output = dir.join(std::ffi::OsStr::from_bytes(b"out-\xff.png"));
    let out = run_file(&[], &input, &output);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(std::fs::read(&output).unwrap().starts_with(b"\x89PNG"));
    for f in [&input, &output] {
        std::fs::remove_file(f).unwrap();
    }
    std::fs::remove_dir(&dir).unwrap();
}

/// A folder that can be written and searched but not listed (mode 0300):
/// the folder's flush cannot open it, which is no fault of the output.
#[cfg(unix)]
#[test]
fn an_unlistable_folder_still_gets_its_output() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("unlistable");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let drop = dir.join("drop");
    std::fs::create_dir(&drop).unwrap();
    let set = |mode| std::fs::set_permissions(&drop, std::fs::Permissions::from_mode(mode));
    set(0o300).unwrap();
    // Root lists any folder: the case cannot be made.
    let can_list = std::fs::read_dir(&drop).is_ok();
    let output = drop.join("out.jpg");
    let out = (!can_list).then(|| run_file(&["--format", "jpeg"], &input, &output));
    set(0o700).unwrap();
    if let Some(out) = out {
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        assert_eq!(names(&drop), ["out.jpg"]);
        assert!(is_jpeg(&std::fs::read(&output).unwrap()));
    }
    for f in [&input, &output] {
        let _ = std::fs::remove_file(f);
    }
    std::fs::remove_dir(&drop).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

/// Two runs to one output: one converts (0), the other finds the name
/// taken (4); the output is whole and no temporary file stays.
#[test]
fn two_runs_to_one_output_are_one_0_and_one_4() {
    let dir = temp_dir("race");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    for round in 0..20 {
        let output = dir.join(format!("out{round}.jpg"));
        let kids: Vec<_> = (0..2)
            .map(|_| {
                Command::new(BIN)
                    .args(["--format", "jpeg"])
                    .arg(&input)
                    .arg(&output)
                    .stdin(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let mut codes: Vec<_> = kids
            .into_iter()
            .map(|k| k.wait_with_output().unwrap().status.code())
            .collect();
        codes.sort();
        assert_eq!(codes, [Some(0), Some(4)], "round {round}");
        assert!(is_jpeg(&std::fs::read(&output).unwrap()), "round {round}");
        std::fs::remove_file(&output).unwrap();
        assert_eq!(names(&dir), ["in.fpx"], "round {round}");
    }
    std::fs::remove_file(&input).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

/// A mistyped option is exit 2 and nothing is written; `--` ends the
/// options, so a path may start with `-` after it.
#[test]
fn a_mistyped_option_is_exit_2_and_double_dash_ends_the_options() {
    let dir = temp_dir("args");
    let input = dir.join("in.fpx");
    std::fs::write(&input, joinable()).unwrap();
    let out = Command::new(BIN)
        .arg(&input)
        .arg("--lossles")
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(names(&dir), ["in.fpx"]);

    let out = Command::new(BIN)
        .args(["--", "in.fpx", "--out.png"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(names(&dir), ["--out.png", "in.fpx"]);
    std::fs::remove_file(dir.join("--out.png")).unwrap();
    std::fs::remove_file(&input).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn help_prints_the_full_usage_on_stdout() {
    let out = Command::new(BIN).arg("--help").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("USAGE:") && text.contains("EXIT CODES:"));
}

#[test]
fn a_refusal_names_no_storage_from_the_file() {
    // The storage holding the image is named by the file; its name must
    // not reach stderr, whichever structure is found damaged.
    let s = common::make(&Spec::new(150, 100));
    let zero_width = common::Header {
        width: 0,
        height: s.height,
        tile: s.tile,
        tile_count: None,
    };
    let bad_count = common::Header {
        width: s.width,
        height: s.height,
        tile: s.tile,
        tile_count: Some(1_000_000),
    };
    for header in [&zero_width, &bad_count] {
        let bytes = common::fpx_in(&s, header, "/Zq9MarkerStore");
        let out = run_stdio(&[], &bytes);
        assert_refused(&out, "corrupt_structure");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("Zq9Marker"), "{err:?}");
        assert!(err.contains("Subimage 0000 Header"), "{err:?}");
    }
}

/// Every offset where `needle` (as UTF-16LE) occurs in `bytes`.
fn utf16_positions(bytes: &[u8], needle: &str) -> Vec<usize> {
    let pat: Vec<u8> = needle.encode_utf16().flat_map(u16::to_le_bytes).collect();
    (0..bytes.len().saturating_sub(pat.len()))
        .filter(|&i| bytes[i..].starts_with(&pat))
        .collect()
}

fn write_utf16(bytes: &mut [u8], at: usize, text: &str) {
    for (i, unit) in text.encode_utf16().enumerate() {
        bytes[at + 2 * i..at + 2 * i + 2].copy_from_slice(&unit.to_le_bytes());
    }
}

#[test]
fn a_mis_ordered_directory_prints_no_name_from_the_file() {
    // cfb's open error for sibling names out of order quotes both names.
    // Three streams make a tree (middle, with a child each side); the first
    // is renamed in the bytes so it sorts after its parent.
    let mut cf = cfb::CompoundFile::create(std::io::Cursor::new(Vec::new())).unwrap();
    for name in ["Zq9MarkerA", "Zq9MarkerB", "Zq9MarkerC"] {
        cf.create_stream(format!("/{name}")).unwrap();
    }
    let mut bytes = cf.into_inner().into_inner();
    let at = utf16_positions(&bytes, "Zq9MarkerA");
    assert_eq!(at.len(), 1);
    write_utf16(&mut bytes, at[0], "Zq9MarkerZ");
    let out = run_stdio(&[], &bytes);
    assert_refused(&out, "not_cfbf");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("Zq9Marker"), "{err:?}");
    assert!(err.contains("not a readable compound file ("), "{err:?}");
}

/// A version-4 compound file whose `Image Contents` stream, in a storage
/// named `Zq9MarkerStore`, declares `declared` bytes.
fn declared_length_file(declared: u64) -> Vec<u8> {
    let mut cf =
        cfb::CompoundFile::create_with_version(cfb::Version::V4, std::io::Cursor::new(Vec::new()))
            .unwrap();
    cf.create_storage("/Zq9MarkerStore").unwrap();
    let mut stream = cf
        .create_stream("/Zq9MarkerStore/\u{5}Image Contents")
        .unwrap();
    stream.write_all(&[7u8; 5000]).unwrap();
    drop(stream);
    let mut bytes = cf.into_inner().into_inner();
    let at = utf16_positions(&bytes, "\u{5}Image Contents");
    assert_eq!(at.len(), 1);
    // The directory entry is 128 bytes, the stream size its last 8.
    bytes[at[0] + 120..at[0] + 128].copy_from_slice(&declared.to_le_bytes());
    bytes
}

#[test]
fn a_declared_stream_length_past_the_file_is_a_refusal_not_an_abort() {
    let bytes = declared_length_file(u64::MAX >> 1);
    let out = run_stdio(&[], &bytes);
    assert_refused(&out, "corrupt_structure");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("could not read 'Image Contents' (invalid data)"),
        "{err:?}"
    );
    assert!(!err.contains("Zq9Marker"), "{err:?}");
}

#[test]
fn a_stream_cut_short_by_its_chain_says_only_the_error_kind() {
    // Declared within the file's size, but the sector chain ends sooner.
    let probe = declared_length_file(0);
    let bytes = declared_length_file(probe.len() as u64);
    let out = run_stdio(&[], &bytes);
    assert_refused(&out, "corrupt_structure");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("could not read 'Image Contents' ("), "{err:?}");
    assert!(err.trim_end().ends_with(')'), "{err:?}");
    assert!(!err.contains("Zq9Marker"), "{err:?}");
}
