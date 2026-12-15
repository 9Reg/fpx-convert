//! fpx-convert: parses a FlashPix (`.fpx`) image and converts it to a
//! PNG, or a JPEG made by joining the file's own JPEG tiles without
//! re-compressing, that a modern browser can display directly. See
//! `specs/0001-fpx-conversion-pipeline.md` for the behavioral spec this
//! crate implements.

#![forbid(unsafe_code)]

pub mod error;
pub mod jpeg_join;
pub mod parse;
pub mod report;
pub mod write_beside;

mod cfbf;
mod exif;
mod filetime;
mod fpx_ids;
mod jpeg_writer;
mod png_writer;
mod propset;
mod sha256;
mod subimage_header;
mod tile_decode;

use std::io::Write;

use error::Result;

/// Output image encoding a caller can request. See
/// `specs/0001-fpx-conversion-pipeline.md`'s "Output format" section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Png,
    Jpeg,
}

/// What a caller asked for: the output format and whether a JPEG must be
/// the lossless tile join (spec 0001, "Lossless-only").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConvertOptions {
    pub format: OutputFormat,
    /// With [`OutputFormat::Jpeg`]: refuse ([`error::FpxError::CannotJoin`],
    /// or [`error::FpxError::JoinRefused`] for damaged tiles) rather than
    /// fall back to decoding and re-encoding. No effect on PNG.
    pub lossless_only: bool,
    /// Written as the EXIF `Software` tag of the output (spec 0001,
    /// "Creator"). Printable ASCII U+0020 to U+007E, at most
    /// [`CREATOR_MAX`] characters, checked by [`creator_is_valid`] (the CLI
    /// does); an empty text writes no tag.
    pub creator: Option<String>,
}

/// The most characters a `--creator` text may have.
pub const CREATOR_MAX: usize = 1000;

/// Whether `text` can be an EXIF ASCII `Software` value: printable ASCII
/// (U+0020 to U+007E) and at most [`CREATOR_MAX`] characters.
pub fn creator_is_valid(text: &str) -> bool {
    text.len() <= CREATOR_MAX && text.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

/// Runs the whole parse-then-convert pipeline: given a `.fpx` file's raw
/// bytes, writes the converted image, encoded as `format`, to `writer`.
/// JPEG output is the lossless tile join when the file allows it, else a
/// re-encode. Same as [`convert_with`] without `lossless_only`.
pub fn convert<W: Write>(input: &[u8], format: OutputFormat, writer: W) -> Result<()> {
    convert_with(
        input,
        ConvertOptions {
            format,
            ..ConvertOptions::default()
        },
        writer,
    )
}

/// How a JPEG output was made (spec 0001, "Report").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JpegPath {
    /// The tiles joined without re-compressing.
    LosslessJoin,
    /// The tiles decoded and a new JPEG encoded (the fallback).
    ReEncoded,
}

impl JpegPath {
    /// The word the report uses.
    pub fn name(self) -> &'static str {
        match self {
            JpegPath::LosslessJoin => "lossless-join",
            JpegPath::ReEncoded => "re-encoded",
        }
    }
}

/// What a successful conversion tells the report (spec 0001, "Report").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    pub facts: parse::Facts,
    /// `None` for PNG output.
    pub jpeg_path: Option<JpegPath>,
    /// Tiles decoded: by the join to coefficients, or by the pixel path to
    /// pixels (a re-encode after a join that failed counts the pixel path's).
    pub tiles_decoded: usize,
}

/// Runs the pipeline with explicit [`ConvertOptions`]. Both CLI modes
/// (file-path and stdin/stdout) go through this entry point.
pub fn convert_with<W: Write>(input: &[u8], options: ConvertOptions, writer: W) -> Result<()> {
    convert_reporting(input, options, writer).map(|_| ())
}

/// [`convert_with`], and what the run found, for the report.
pub fn convert_reporting<W: Write>(
    input: &[u8],
    options: ConvertOptions,
    mut writer: W,
) -> Result<Converted> {
    let mut parsed = parse::parse(input)?;
    if let Some(creator) = options.creator.as_deref() {
        parsed.set_creator(creator);
    }
    let facts = parsed.facts();
    let mut decoded = 0;
    let jpeg_path = match options.format {
        OutputFormat::Png => {
            png_writer::write(writer, &parsed.decode_counting(&mut decoded)?)?;
            None
        }
        OutputFormat::Jpeg => {
            match jpeg_join::join_counting(&parsed.tiled_jpeg()?, parsed.exif(), &mut decoded) {
                Ok(jpeg) => {
                    writer.write_all(&jpeg)?;
                    Some(JpegPath::LosslessJoin)
                }
                Err(err) if options.lossless_only => return Err(join_refusal(err)),
                // Not joinable: decode the tiles and encode a new JPEG, as
                // before the join existed (spec 0001, "Fallback").
                Err(_) => {
                    decoded = 0; // the join's partial count is dropped
                    jpeg_writer::write(writer, &parsed.decode_counting(&mut decoded)?)?;
                    Some(JpegPath::ReEncoded)
                }
            }
        }
    };
    Ok(Converted {
        facts,
        jpeg_path,
        tiles_decoded: decoded,
    })
}

/// The error a join refusal is under `--lossless-only`: "not joinable"
/// apart from damaged or oversized data (spec 0001, "Refusal codes").
fn join_refusal(err: jpeg_join::JoinError) -> error::FpxError {
    use error::{FpxError, Refusal};
    use jpeg_join::JoinErrorKind;
    let refusal = match err.kind {
        JoinErrorKind::NotJoinable => return FpxError::CannotJoin(err.reason),
        JoinErrorKind::Internal => return FpxError::Internal(err.reason),
        JoinErrorKind::Corrupt => Refusal::CorruptTile,
        JoinErrorKind::UnsupportedCompression => Refusal::UnsupportedCompression,
        JoinErrorKind::TooLarge => Refusal::TooLarge,
    };
    FpxError::JoinRefused {
        refusal,
        reason: err.reason,
    }
}
