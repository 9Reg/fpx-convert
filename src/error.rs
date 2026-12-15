use std::path::PathBuf;

/// Errors surfaced to the CLI. Every variant renders a message that names
/// what went wrong and, where relevant, which structure it came from — per
/// the spec's error-handling requirements (clear error, non-zero exit,
/// no partial output). The structure is named by a fixed label the code
/// chose (`Image Contents`, `Subimage 0000 Header`), never by a name read
/// from the file: the message reaches stderr (converter contract 2).
#[derive(Debug, thiserror::Error)]
pub enum FpxError {
    #[error("failed to read '{path}': {source}")]
    OpenInput {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    // The library's own text is left out: cfb's open errors can carry two
    // directory-entry names from the file. Only the io error's kind is shown.
    #[error("not a FlashPix (.fpx) file: not a readable compound file ({kind})", kind = .0.kind())]
    NotCompoundFile(#[source] std::io::Error),

    #[error("this doesn't look like a FlashPix file: no 'Image Contents' stream found")]
    NotFlashPix,

    #[error("malformed FlashPix file: missing expected stream or storage '{0}'")]
    MissingEntry(String),

    #[error("malformed FlashPix file: '{stream}' {reason}")]
    CorruptHeader { stream: String, reason: String },

    // The io error's own text is left out: it may carry a name from the file.
    #[error("malformed FlashPix file: could not read '{name}' ({kind})", kind = .source.kind())]
    StreamRead {
        name: String,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "malformed FlashPix file: '{stream}' is too short (need at least {needed} bytes, found {found})"
    )]
    Truncated {
        stream: String,
        needed: usize,
        found: usize,
    },

    #[error(
        "malformed FlashPix file: property {property:#x} in '{stream}' has the wrong type (expected {expected}, found {found:#x})"
    )]
    WrongPropertyType {
        stream: String,
        property: u32,
        expected: &'static str,
        found: u32,
    },

    #[error(
        "malformed FlashPix file: '{stream}' is missing required property {property:#x} ({name})"
    )]
    MissingProperty {
        stream: String,
        property: u32,
        name: &'static str,
    },

    #[error("malformed FlashPix file: no 'Resolution NNNN' storages found")]
    NoResolutions,

    #[error(
        "unsupported tile compression in '{stream}' (compression type {found}): only JPEG-compressed tiles are supported"
    )]
    UnsupportedCompression { stream: String, found: u32 },

    // The decoder's own text is left out (a library's wording may change and
    // is not ours to vouch for): a fixed class of failure only.
    #[error("failed to decode JPEG data for tile {index} in '{stream}' ({class})", class = decoder_failure_class(.source))]
    TileDecode {
        stream: String,
        index: usize,
        #[source]
        source: jpeg_decoder::Error,
    },

    /// A tile the converter's own checks refuse (too short, or its size at
    /// odds with the header's); `reason` is the code's own fixed-shape text.
    #[error("tile {index} in '{stream}' is unusable: {reason}")]
    BadTile {
        stream: String,
        index: usize,
        reason: String,
    },

    #[error(
        "tile {index} in '{stream}' decoded to an unexpected pixel format ({found:?}); only 3-channel (RGB) tiles are supported"
    )]
    UnexpectedPixelFormat {
        stream: String,
        index: usize,
        found: jpeg_decoder::PixelFormat,
    },

    #[error("image is {width}x{height}, above the {cap}-pixel limit this converter decodes")]
    ImageTooLarge { width: u32, height: u32, cap: u64 },

    #[error("failed to encode PNG output: {0}")]
    PngEncode(#[from] png::EncodingError),

    #[error("failed to encode JPEG output: {0}")]
    JpegEncode(#[from] jpeg_encoder::EncodingError),

    #[error(
        "image is {width}x{height}, too large to encode as JPEG (JPEG dimensions are limited to 65535x65535)"
    )]
    ImageTooLargeForJpeg { width: u32, height: u32 },

    /// The tiles cannot be joined into one JPEG without re-compressing
    /// (spec 0001, "Lossless JPEG"). Only returned with `--lossless-only`.
    #[error("cannot join losslessly: {0}")]
    CannotJoin(String),

    /// With `--lossless-only`, the join found the file damaged, not JPEG,
    /// or too large, rather than merely not joinable (spec 0001,
    /// "Refusal codes"). `refusal` is never [`Refusal::NotJoinable`].
    #[error("{reason}")]
    JoinRefused { refusal: Refusal, reason: String },

    /// A check the converter's own code should never fail: a bug.
    #[error("internal error: {0}")]
    Internal(String),

    #[error("failed to write output: {0}")]
    Io(#[from] std::io::Error),
}

/// A fixed description of a JPEG decoder failure, never the decoder's text.
fn decoder_failure_class(error: &jpeg_decoder::Error) -> &'static str {
    match error {
        jpeg_decoder::Error::Format(_) => "invalid JPEG data",
        jpeg_decoder::Error::Unsupported(_) => "unsupported JPEG feature",
        jpeg_decoder::Error::Io(_) => "unreadable JPEG data",
        _ => "JPEG decoder failure",
    }
}

pub type Result<T> = std::result::Result<T, FpxError>;

/// Why a file is refused: a fixed list, each with a stable code a caller
/// can match on (spec 0001, "Refusal codes"). Printed on stderr as
/// `fpx-convert: <code>: <detail>`, exit code 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not a compound file (CFBF) at all.
    NotCfbf,
    /// A compound file, but not FlashPix (no `Image Contents`).
    NotFlashpix,
    /// A stream, storage, property or resolution FlashPix requires is absent.
    MissingStructure,
    /// A FlashPix structure is present but damaged (cut short, wrong type,
    /// unreadable).
    CorruptStructure,
    /// Tiles compressed other than as JPEG.
    UnsupportedCompression,
    /// Tiles that decode to something other than 3-channel RGB (the pixel
    /// path's limit).
    UnsupportedPixelFormat,
    /// Damaged tile data: a JPEG stream that does not decode.
    CorruptTile,
    /// Past a size limit (the pixel cap, or JPEG's 65535 a side).
    TooLarge,
    /// With `--lossless-only`: valid tiles the join cannot carry without loss.
    NotJoinable,
}

impl Refusal {
    /// The stable snake_case code, as printed on stderr.
    pub fn code(self) -> &'static str {
        match self {
            Refusal::NotCfbf => "not_cfbf",
            Refusal::NotFlashpix => "not_flashpix",
            Refusal::MissingStructure => "missing_structure",
            Refusal::CorruptStructure => "corrupt_structure",
            Refusal::UnsupportedCompression => "unsupported_compression",
            Refusal::UnsupportedPixelFormat => "unsupported_pixel_format",
            Refusal::CorruptTile => "corrupt_tile",
            Refusal::TooLarge => "too_large",
            Refusal::NotJoinable => "not_joinable",
        }
    }

    /// Every refusal, in the order above.
    pub const ALL: [Refusal; 9] = [
        Refusal::NotCfbf,
        Refusal::NotFlashpix,
        Refusal::MissingStructure,
        Refusal::CorruptStructure,
        Refusal::UnsupportedCompression,
        Refusal::UnsupportedPixelFormat,
        Refusal::CorruptTile,
        Refusal::TooLarge,
        Refusal::NotJoinable,
    ];
}

impl FpxError {
    /// The refusal this error is, or `None` when it is not the file's
    /// fault: an I/O error (exit 5) or a bug (exit 1).
    pub fn refusal(&self) -> Option<Refusal> {
        match self {
            FpxError::NotCompoundFile(_) => Some(Refusal::NotCfbf),
            FpxError::NotFlashPix => Some(Refusal::NotFlashpix),
            FpxError::MissingEntry(_)
            | FpxError::MissingProperty { .. }
            | FpxError::NoResolutions => Some(Refusal::MissingStructure),
            FpxError::StreamRead { .. }
            | FpxError::Truncated { .. }
            | FpxError::CorruptHeader { .. }
            | FpxError::WrongPropertyType { .. } => Some(Refusal::CorruptStructure),
            FpxError::UnsupportedCompression { .. } => Some(Refusal::UnsupportedCompression),
            FpxError::UnexpectedPixelFormat { .. } => Some(Refusal::UnsupportedPixelFormat),
            FpxError::TileDecode { .. } | FpxError::BadTile { .. } => Some(Refusal::CorruptTile),
            FpxError::ImageTooLarge { .. } | FpxError::ImageTooLargeForJpeg { .. } => {
                Some(Refusal::TooLarge)
            }
            FpxError::CannotJoin(_) => Some(Refusal::NotJoinable),
            FpxError::JoinRefused { refusal, .. } => Some(*refusal),
            FpxError::OpenInput { .. }
            | FpxError::Io(_)
            | FpxError::PngEncode(_)
            | FpxError::JpegEncode(_)
            | FpxError::Internal(_) => None,
        }
    }
}
