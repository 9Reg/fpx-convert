#![forbid(unsafe_code)]

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use fpx_convert::error::FpxError;
use fpx_convert::report;
use fpx_convert::write_beside::{self, LeftBehind, WriteError};
use fpx_convert::{ConvertOptions, OutputFormat};

enum Args {
    FilePaths {
        input: PathBuf,
        output: PathBuf,
        /// `--report <path>`: where the JSON report goes.
        report: Option<PathBuf>,
        options: ConvertOptions,
    },
    Stdio {
        options: ConvertOptions,
    },
    Help,
    Version,
    /// `--describe`: the fixed JSON line on stdout.
    Describe,
}

/// The one stderr line of a usage error, after `fpx-convert: `; `--help`
/// prints the full text on stdout.
const USAGE: &str = "usage: fpx-convert [--report <report.json>] [--creator <text>] [--format png|jpeg] [--lossless-only] <input.fpx> <output> | --stdin --stdout [--creator <text>] [--format png|jpeg] [--lossless-only] | --describe (see --help)";

// Deliberately verbose and self-contained: this is the primary contract a
// caller invoking fpx-convert as a subprocess (Lumento, another program, or
// an AI coding agent wiring one up) has to go on if it only has the binary
// and not this repo. `fpx-convert --help` should answer "how do I call
// this and what can go wrong" without needing any other file.
const HELP: &str = concat!(
    "fpx-convert ",
    env!("CARGO_PKG_VERSION"),
    " — converts a FlashPix (.fpx) image to PNG or JPEG.\n",
    "\n",
    "Reads one .fpx file, decodes its best available resolution, and writes\n",
    "one image, PNG by default or JPEG with --format jpeg. Camera model and\n",
    "capture date, if present in the source file, are preserved in the\n",
    "output as EXIF (a PNG eXIf chunk, or a JPEG APP1 Exif segment).\n",
    "\n",
    "USAGE:\n",
    "  fpx-convert [--report <report.json>] [--creator <text>] [--format png|jpeg]\n",
    "              [--lossless-only] <input.fpx> <output>\n",
    "      Reads from and writes to the given file paths. --format controls\n",
    "      the output file's encoding, not its name — the output path is\n",
    "      used exactly as given, extension included.\n",
    "\n",
    "  fpx-convert --stdin --stdout [--creator <text>] [--format png|jpeg]\n",
    "              [--lossless-only]\n",
    "      Reads .fpx bytes from stdin, writes image bytes to stdout.\n",
    "      --stdin and --stdout are both required and can be given in\n",
    "      either order.\n",
    "\n",
    "  A word starting with '-' that is not an option is a usage error\n",
    "  (exit 2); '--' ends the options, so a path may start with '-' after it:\n",
    "  fpx-convert [options] -- <input.fpx> <output>\n",
    "\n",
    "  fpx-convert --describe\n",
    "      Writes one line of JSON on stdout (what the program takes and\n",
    "      makes, and the checks a caller can make); stands alone.\n",
    "\n",
    "  fpx-convert --help | -h\n",
    "  fpx-convert --version | -V\n",
    "\n",
    "OPTIONS:\n",
    "  --format png|jpeg\n",
    "      Output encoding. Defaults to png (lossless) if omitted. jpeg first\n",
    "      joins the file's own JPEG tiles into one JPEG without re-compressing\n",
    "      (the camera's coefficients are kept exactly); a file whose tiles\n",
    "      cannot be joined is decoded and re-encoded instead (lossy, fixed\n",
    "      quality, not caller-configurable).\n",
    "\n",
    "  --report <report.json>\n",
    "      File-path mode only. Writes a JSON report (UTF-8) of the run to\n",
    "      that path, under the same never-overwrite rules as the output (an\n",
    "      existing path is exit 4). A refused file (exit 3) gets a report\n",
    "      too, with the refusal's code and detail and no output.\n",
    "\n",
    "  --creator <text>\n",
    "      At most once, in both modes. Written as the EXIF Software tag of\n",
    "      the output (PNG eXIf or JPEG APP1) and named in the report's\n",
    "      metadata.written. Printable ASCII (U+0020 to U+007E), at most 1000\n",
    "      characters, else a usage error; an empty text writes no tag.\n",
    "\n",
    "  --lossless-only\n",
    "      With --format jpeg: a file whose tiles cannot be joined is refused\n",
    "      (exit code 3, not_joinable), nothing is written. No effect with png.\n",
    "\n",
    "EXIT CODES:\n",
    "  0   converted\n",
    "  1   a bug (an internal error that should never happen)\n",
    "  2   usage error (bad or missing arguments)\n",
    "  3   refused: the file cannot be converted; stderr says why as\n",
    "      'fpx-convert: <code>: <detail>', <code> one of not_cfbf,\n",
    "      not_flashpix, missing_structure, corrupt_structure,\n",
    "      unsupported_compression, unsupported_pixel_format, corrupt_tile,\n",
    "      too_large, not_joinable (--lossless-only)\n",
    "  4   the output path (or the --report path) already exists; neither is\n",
    "      ever overwritten\n",
    "  5   cannot read the input or write the output (file system)\n",
    "\n",
    "Output is written only when the conversion succeeded: on any error\n",
    "nothing is at the output path and nothing is written to stdout. The\n",
    "file is written as .fpx-convert-<pid>-<k>.tmp beside the output,\n",
    "then renamed into place; a killed run may leave such a file, or an\n",
    "empty file at the output path.\n",
    "\n",
    "SCOPE:\n",
    "  One file in, one file out, per invocation — no directory/batch mode.\n",
    "  Output is PNG or JPEG only; no other output format.\n",
    "  Only JPEG-compressed FlashPix tiles are supported; other tile\n",
    "  compression types are rejected with a clear error, not guessed at.\n",
    "\n",
    "See specs/0001-fpx-conversion-pipeline.md in the source repository for\n",
    "the full behavioral spec.",
);

fn parse_args(raw: &[OsString]) -> std::result::Result<Args, &'static str> {
    // Pull `--format <value>` out first, wherever it appears, so it can
    // combine with either invocation shape below without doubling every
    // match arm. Paths are taken as given (a name need not be UTF-8).
    // `--` ends the options: every word after it is a path, even one that
    // starts with `-`; before it, a word starting with `-` that is not an
    // option below is a usage error, never a path (converter contract 2).
    // A repeated option is a caller's mistake, as in mdi-convert: usage error.
    let mut format = OutputFormat::default();
    let mut format_seen = false;
    let mut lossless_only = false;
    let mut lossless_seen = false;
    let mut report: Option<&OsStr> = None;
    let mut creator: Option<String> = None;
    // `--` seen: `--help`, `--version` and `--describe` stand alone, so it
    // is a usage error with them too.
    let mut ended = false;
    let mut flags: Vec<&str> = Vec::new();
    let mut paths: Vec<&OsStr> = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let word = raw[i].as_os_str();
        if word == "--" {
            ended = true;
            paths.extend(raw[i + 1..].iter().map(OsString::as_os_str));
            break;
        } else if word == "--lossless-only" {
            if std::mem::replace(&mut lossless_seen, true) {
                return Err(USAGE);
            }
            lossless_only = true;
            i += 1;
        } else if word == "--report" {
            // The next word is the value, whatever it starts with.
            let Some(value) = raw.get(i + 1) else {
                return Err(USAGE);
            };
            if report.replace(value.as_os_str()).is_some() {
                return Err(USAGE);
            }
            i += 2;
        } else if word == "--creator" {
            // The next word is the value, whatever it starts with; it is
            // checked before anything is read (spec 0001, "Creator").
            let Some(value) = raw.get(i + 1).and_then(|v| v.to_str()) else {
                return Err(USAGE);
            };
            if creator.is_some() || !fpx_convert::creator_is_valid(value) {
                return Err(USAGE);
            }
            creator = Some(value.to_owned());
            i += 2;
        } else if word == "--format" {
            if std::mem::replace(&mut format_seen, true) {
                return Err(USAGE);
            }
            format = match raw.get(i + 1).and_then(|v| v.to_str()) {
                Some("png") => OutputFormat::Png,
                Some("jpeg") => OutputFormat::Jpeg,
                _ => return Err(USAGE),
            };
            i += 2;
        } else {
            match word.to_str() {
                Some(
                    w @ ("--help" | "-h" | "--version" | "-V" | "--stdin" | "--stdout"
                    | "--describe"),
                ) => flags.push(w),
                _ if word.as_encoded_bytes().starts_with(b"-") && word != "-" => {
                    return Err(USAGE);
                }
                _ => paths.push(word),
            }
            i += 1;
        }
    }

    let describe_alone =
        !ended && !format_seen && !lossless_seen && report.is_none() && creator.is_none();
    let options = ConvertOptions {
        format,
        lossless_only,
        creator,
    };
    match (flags.as_slice(), paths.as_slice()) {
        (["--help" | "-h"], []) if !ended => Ok(Args::Help),
        (["--version" | "-V"], []) if !ended => Ok(Args::Version),
        // `--describe` stands alone: no other option, flag or path.
        (["--describe"], []) if describe_alone => Ok(Args::Describe),
        // `--report` is for file-path mode only.
        (["--stdin", "--stdout"] | ["--stdout", "--stdin"], []) if report.is_none() => {
            Ok(Args::Stdio { options })
        }
        // The output and the report at one path as given: a usage error
        // (two spellings of one file meet at the second claim, exit 4).
        ([], [input, output]) if report != Some(*output) => Ok(Args::FilePaths {
            input: (*input).into(),
            output: (*output).into(),
            report: report.map(PathBuf::from),
            options,
        }),
        _ => Err(USAGE),
    }
}

/// Why a run failed, and so its exit code (spec 0001, "Exit codes").
#[derive(Debug)]
enum Failure {
    /// Exit 3, or 1 / 5 for the variants that are not the file's fault.
    Convert(FpxError),
    /// Exit 4: the output path exists.
    Exists(PathBuf),
    /// Exit 5: the input (a path, or stdin) could not be read.
    Read(String, io::Error),
    /// Exit 5: the output (a path, or stdout) could not be written.
    Write(String, io::Error),
}

impl Failure {
    fn exit_code(&self) -> u8 {
        match self {
            Failure::Convert(err) => match (err.refusal(), err) {
                (Some(_), _) => 3,
                (None, FpxError::OpenInput { .. } | FpxError::Io(_)) => 5,
                (None, _) => 1,
            },
            Failure::Exists(_) => 4,
            Failure::Read(..) | Failure::Write(..) => 5,
        }
    }

    /// The one line on stderr, after `fpx-convert: `.
    fn line(&self) -> String {
        match self {
            Failure::Convert(err) => match err.refusal() {
                Some(refusal) => format!("{}: {err}", refusal.code()),
                None if self.exit_code() == 1 => format!("bug: {err}"),
                None => err.to_string(),
            },
            Failure::Exists(path) => format!("{}: already exists", path.display()),
            Failure::Read(what, err) => format!("cannot read {what}: {err}"),
            Failure::Write(what, err) => format!("cannot write {what}: {err}"),
        }
    }
}

fn main() -> ExitCode {
    // A panic is a bug: one line naming where, exit 1, never the default
    // multi-line report. `Drop` removes the run's own files on the way out.
    std::panic::set_hook(Box::new(|info| {
        let place = info
            .location()
            .map_or_else(String::new, |l| format!(" at {}:{}", l.file(), l.line()));
        say(&format!("bug: panic{place}"));
    }));
    std::panic::catch_unwind(run).unwrap_or(ExitCode::from(1))
}

fn run() -> ExitCode {
    let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    let args = match parse_args(&raw) {
        Ok(args) => args,
        Err(usage) => {
            say(usage);
            return ExitCode::from(2);
        }
    };

    let mut left_behind = Vec::new();
    let result = match args {
        Args::FilePaths {
            input,
            output,
            report,
            options,
        } => run_file(
            &input,
            &output,
            report.as_deref(),
            options,
            &mut left_behind,
        ),
        Args::Stdio { options } => run_stdio(options),
        Args::Help => return print_stdout(HELP),
        Args::Describe => return print_stdout(report::DESCRIBE.trim_end_matches('\n')),
        Args::Version => {
            return print_stdout(concat!("fpx-convert ", env!("CARGO_PKG_VERSION")));
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            say(&failure.line());
            for file in &left_behind {
                say(&left_behind_line(file));
            }
            ExitCode::from(failure.exit_code())
        }
    }
}

/// The line naming a file that stays after a fault, after `fpx-convert: `.
fn left_behind_line(file: &LeftBehind) -> String {
    let whose = if file.ours { "ours" } else { "not ours" };
    format!("left behind ({whose}): {}", file.path.display())
}

/// `--help` and `--version`: a stdout that cannot be written is exit 5.
fn print_stdout(text: &str) -> ExitCode {
    let mut out = io::stdout().lock();
    match writeln!(out, "{text}").and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            say(&Failure::Write("stdout".into(), err).line());
            ExitCode::from(5)
        }
    }
}

/// One line on stderr, prefixed `fpx-convert: `; every control character
/// (a newline in a path, too) is written `\u{..}`, so one fault is one line.
fn say(line: &str) {
    let escaped: String = line
        .chars()
        .map(|c| {
            if c.is_control() {
                c.escape_unicode().to_string()
            } else {
                c.to_string()
            }
        })
        .collect();
    eprintln!("fpx-convert: {escaped}");
}

// Exit codes are decided in this order: 2 (arguments), 4 (the early
// check), 5 (reading the input), 3 or 1 (converting, in memory), 4 or 5
// (writing), 0. Nothing is written before the input is read and converted.
// A refused file (3) writes the report alone, when `--report` is given.
fn run_file(
    input: &Path,
    output: &Path,
    report_path: Option<&Path>,
    options: ConvertOptions,
    left_behind: &mut Vec<LeftBehind>,
) -> Result<(), Failure> {
    let name = |p: &Path| p.display().to_string();
    // The early check of the output and the report: one that exists is
    // exit 4, even when the other's look-up met a fault (else that is 5).
    let mut fault = None;
    let mut exists = None;
    for path in std::iter::once(output).chain(report_path) {
        match write_beside::exists(path) {
            Ok(true) => exists = exists.or(Some(path)),
            Ok(false) => {}
            Err(err) => fault = fault.or(Some(Failure::Write(name(path), err))),
        }
    }
    if let Some(path) = exists {
        return Err(Failure::Exists(path.to_path_buf()));
    }
    if let Some(fault) = fault {
        return Err(fault);
    }
    let bytes = read_input(input).map_err(|err| Failure::Read(name(input), err))?;
    let mut converted = Vec::new();
    let done = match fpx_convert::convert_reporting(&bytes, options, &mut converted) {
        Ok(done) => done,
        Err(err) => {
            if let (Some(refusal), Some(path)) = (err.refusal(), report_path) {
                let text = report::refused(&bytes, refusal.code(), &err.to_string());
                write_beside::write_new(path, text.as_bytes())
                    .map_err(|failure| write_failure(failure, &[path], left_behind))?;
            }
            return Err(Failure::Convert(err));
        }
    };
    match report_path {
        None => write_beside::write_new(output, &converted)
            .map_err(|failure| write_failure(failure, &[output], left_behind)),
        Some(path) => {
            let text = report::converted(&bytes, &converted, &done);
            write_beside::write_all_new(&[(output, &converted), (path, text.as_bytes())])
                .map_err(|failure| write_failure(failure, &[output, path], left_behind))
        }
    }
}

/// A failed write as a [`Failure`], naming the file of the run it is at.
fn write_failure(
    failure: write_beside::WriteFailure,
    paths: &[&Path],
    left_behind: &mut Vec<LeftBehind>,
) -> Failure {
    *left_behind = failure.left_behind;
    let path = paths
        .get(failure.index)
        .or(paths.first())
        .copied()
        .unwrap_or(Path::new(""));
    match failure.error {
        WriteError::Exists => Failure::Exists(path.to_path_buf()),
        WriteError::Io(err) => Failure::Write(path.display().to_string(), err),
    }
}

/// Reads the whole input, which must be a regular file (a link to one is
/// followed): checked before it is opened (a FIFO's open waits for a
/// writer) and again on the opened handle.
fn read_input(path: &Path) -> io::Result<Vec<u8>> {
    let not_regular = || io::Error::other("not a regular file");
    if !std::fs::metadata(path)?.is_file() {
        return Err(not_regular());
    }
    let mut file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn run_stdio(options: ConvertOptions) -> Result<(), Failure> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .read_to_end(&mut bytes)
        .map_err(|err| Failure::Read("stdin".into(), err))?;
    let mut converted = Vec::new();
    fpx_convert::convert_with(&bytes, options, &mut converted).map_err(Failure::Convert)?;
    let mut out = io::stdout().lock();
    out.write_all(&converted)
        .and_then(|()| out.flush())
        .map_err(|err| Failure::Write("stdout".into(), err))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(strs: &[&str]) -> Vec<OsString> {
        strs.iter().map(OsString::from).collect()
    }

    #[test]
    fn file_paths_default_to_png() {
        let parsed = parse_args(&args(&["in.fpx", "out.png"])).unwrap();
        assert!(matches!(
            parsed,
            Args::FilePaths {
                options: ConvertOptions {
                    format: OutputFormat::Png,
                    lossless_only: false,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn file_paths_with_format_jpeg_before_positionals() {
        let parsed = parse_args(&args(&["--format", "jpeg", "in.fpx", "out.jpg"])).unwrap();
        match parsed {
            Args::FilePaths {
                input,
                output,
                options,
                ..
            } => {
                assert_eq!(input, PathBuf::from("in.fpx"));
                assert_eq!(output, PathBuf::from("out.jpg"));
                assert_eq!(options.format, OutputFormat::Jpeg);
            }
            _ => panic!("expected FilePaths"),
        }
    }

    #[test]
    fn file_paths_with_format_after_positionals() {
        let parsed = parse_args(&args(&["in.fpx", "out.jpg", "--format", "jpeg"])).unwrap();
        assert!(matches!(
            parsed,
            Args::FilePaths {
                options: ConvertOptions {
                    format: OutputFormat::Jpeg,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn stdio_with_format() {
        let parsed = parse_args(&args(&["--stdin", "--stdout", "--format", "jpeg"])).unwrap();
        assert!(matches!(
            parsed,
            Args::Stdio {
                options: ConvertOptions {
                    format: OutputFormat::Jpeg,
                    ..
                }
            }
        ));
    }

    #[test]
    fn stdio_defaults_to_png() {
        let parsed = parse_args(&args(&["--stdout", "--stdin"])).unwrap();
        assert!(matches!(
            parsed,
            Args::Stdio {
                options: ConvertOptions {
                    format: OutputFormat::Png,
                    ..
                }
            }
        ));
    }

    #[test]
    fn lossless_only_anywhere_in_both_modes() {
        let parsed = parse_args(&args(&[
            "--lossless-only",
            "--format",
            "jpeg",
            "in.fpx",
            "out.jpg",
        ]))
        .unwrap();
        assert!(matches!(
            parsed,
            Args::FilePaths {
                options: ConvertOptions {
                    format: OutputFormat::Jpeg,
                    lossless_only: true,
                    ..
                },
                ..
            }
        ));
        let parsed = parse_args(&args(&[
            "--stdin",
            "--stdout",
            "--format",
            "jpeg",
            "--lossless-only",
        ]))
        .unwrap();
        assert!(matches!(
            parsed,
            Args::Stdio {
                options: ConvertOptions {
                    lossless_only: true,
                    ..
                }
            }
        ));
    }

    #[test]
    fn lossless_only_defaults_off() {
        let parsed = parse_args(&args(&["--format", "jpeg", "in.fpx", "out.jpg"])).unwrap();
        assert!(matches!(
            parsed,
            Args::FilePaths {
                options: ConvertOptions {
                    lossless_only: false,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn every_error_variant_has_its_exit_code() {
        use fpx_convert::error::Refusal;
        let code = |err: FpxError| Failure::Convert(err).exit_code();
        let io = || io::Error::other("x");
        // Refused: the file's fault, exit 3.
        assert_eq!(code(FpxError::CannotJoin("x".into())), 3);
        assert_eq!(code(FpxError::NotFlashPix), 3);
        assert_eq!(code(FpxError::NotCompoundFile(io())), 3);
        assert_eq!(code(FpxError::NoResolutions), 3);
        assert_eq!(
            code(FpxError::BadTile {
                stream: "x".into(),
                index: 0,
                reason: "x".into(),
            }),
            3
        );
        assert_eq!(
            code(FpxError::TileDecode {
                stream: "x".into(),
                index: 0,
                source: jpeg_decoder::Error::Format("x".into()),
            }),
            3
        );
        let header = FpxError::CorruptHeader {
            stream: "x".into(),
            reason: "x".into(),
        };
        assert_eq!(code(header), 3);
        assert_eq!(code(FpxError::MissingEntry("x".into())), 3);
        for refusal in Refusal::ALL {
            let err = FpxError::JoinRefused {
                refusal,
                reason: "x".into(),
            };
            assert_eq!(code(err), 3);
        }
        // A bug: exit 1.
        assert_eq!(code(FpxError::Internal("x".into())), 1);
        // The file system: exit 5.
        assert_eq!(code(FpxError::Io(io())), 5);
        let open = FpxError::OpenInput {
            path: "x".into(),
            source: io(),
        };
        assert_eq!(code(open), 5);
        assert_eq!(Failure::Exists("x".into()).exit_code(), 4);
        assert_eq!(Failure::Read("x".into(), io()).exit_code(), 5);
        assert_eq!(Failure::Write("x".into(), io()).exit_code(), 5);
    }

    #[test]
    fn left_behind_lines_say_whose() {
        let line = |ours| {
            left_behind_line(&LeftBehind {
                path: PathBuf::from("/d/out.jpg"),
                ours,
            })
        };
        assert_eq!(line(true), "left behind (ours): /d/out.jpg");
        assert_eq!(line(false), "left behind (not ours): /d/out.jpg");
    }

    #[test]
    fn a_refusal_line_starts_with_its_code() {
        let line = Failure::Convert(FpxError::NotFlashPix).line();
        assert!(line.starts_with("not_flashpix: "), "{line}");
        let line = Failure::Convert(FpxError::Internal("x".into())).line();
        assert!(line.starts_with("bug: "), "{line}");
    }

    #[test]
    fn refusal_codes_are_distinct_snake_case() {
        use fpx_convert::error::Refusal;
        let codes: Vec<&str> = Refusal::ALL.iter().map(|r| r.code()).collect();
        for (i, code) in codes.iter().enumerate() {
            assert!(code.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
            assert!(!codes[..i].contains(code));
        }
    }

    #[test]
    fn unknown_format_value_is_usage_error() {
        assert!(parse_args(&args(&["--format", "gif", "in.fpx", "out.gif"])).is_err());
    }

    #[test]
    fn format_flag_missing_value_is_usage_error() {
        assert!(parse_args(&args(&["in.fpx", "out.png", "--format"])).is_err());
    }

    #[test]
    fn a_mistyped_option_is_a_usage_error_in_either_position() {
        for words in [
            &["in.fpx", "--lossles"][..],
            &["--lossles", "in.fpx", "out.png"],
            &["in.fpx", "out.png", "--lossles"],
            &["in.fpx", "-x"],
            &["--stdin", "--stdout", "--bogus"],
        ] {
            assert!(parse_args(&args(words)).is_err(), "{words:?}");
        }
    }

    #[test]
    fn a_repeated_option_is_a_usage_error() {
        for words in [
            &["--format", "png", "--format", "jpeg", "in.fpx", "out"][..],
            &[
                "--format", "jpeg", "--format", "jpeg", "--stdin", "--stdout",
            ],
            &["--lossless-only", "--lossless-only", "in.fpx", "out"],
        ] {
            assert!(parse_args(&args(words)).is_err(), "{words:?}");
        }
    }

    #[test]
    fn double_dash_ends_the_options() {
        let parsed = parse_args(&args(&["--", "--in.fpx", "-out.png"])).unwrap();
        match parsed {
            Args::FilePaths { input, output, .. } => {
                assert_eq!(input, PathBuf::from("--in.fpx"));
                assert_eq!(output, PathBuf::from("-out.png"));
            }
            _ => panic!("expected FilePaths"),
        }
        // Options before it still count; words after it are never options.
        let parsed = parse_args(&args(&["--format", "jpeg", "--", "a", "b"])).unwrap();
        assert!(matches!(
            parsed,
            Args::FilePaths {
                options: ConvertOptions {
                    format: OutputFormat::Jpeg,
                    ..
                },
                ..
            }
        ));
        assert!(parse_args(&args(&["--", "--help"])).is_err());
        assert!(parse_args(&args(&["--", "a"])).is_err());
    }

    #[test]
    fn help_and_version_still_work() {
        assert!(matches!(parse_args(&args(&["--help"])), Ok(Args::Help)));
        assert!(matches!(parse_args(&args(&["-h"])), Ok(Args::Help)));
        assert!(matches!(
            parse_args(&args(&["--version"])),
            Ok(Args::Version)
        ));
        assert!(matches!(parse_args(&args(&["-V"])), Ok(Args::Version)));
    }

    #[test]
    fn creator_is_taken_once_in_both_modes() {
        let Ok(Args::FilePaths { options, .. }) =
            parse_args(&args(&["--creator", "x y", "in.fpx", "out.png"]))
        else {
            panic!("expected FilePaths");
        };
        assert_eq!(options.creator.as_deref(), Some("x y"));
        let Ok(Args::Stdio { options }) =
            parse_args(&args(&["--stdin", "--creator", "--x", "--stdout"]))
        else {
            panic!("expected Stdio");
        };
        assert_eq!(options.creator.as_deref(), Some("--x"));
        assert!(parse_args(&args(&["--creator", "a", "--creator", "b", "i", "o"])).is_err());
    }

    #[test]
    fn creator_must_be_printable_ascii_of_at_most_1000_characters() {
        let long = "a".repeat(1000);
        let too_long = "a".repeat(1001);
        for (text, ok) in [
            ("", true),
            (" ~", true),
            (long.as_str(), true),
            (too_long.as_str(), false),
            ("tab\t", false),
            ("del\u{7f}", false),
            ("caf\u{e9}", false),
            ("new\nline", false),
        ] {
            let parsed = parse_args(&args(&["--creator", text, "i", "o"]));
            assert_eq!(parsed.is_ok(), ok, "{text:?}");
        }
        assert!(parse_args(&args(&["i", "o", "--creator"])).is_err());
    }

    #[test]
    fn describe_stands_alone_without_creator_too() {
        assert!(parse_args(&args(&["--describe", "--creator", "x"])).is_err());
    }
}
