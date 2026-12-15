//! Hostile FlashPix files that the join refuses and the pixel path (PNG,
//! and the JPEG fallback after a refusal) must then refuse too: an error,
//! never a panic or an unbounded allocation; and each is its own refusal
//! code, not "not joinable", under `--lossless-only`.

mod common;

use common::{Header, Spec};
use fpx_convert::error::{FpxError, Refusal};
use fpx_convert::{ConvertOptions, OutputFormat};

fn convert(fpx: &[u8], format: OutputFormat, lossless_only: bool) -> Result<Vec<u8>, FpxError> {
    let mut out = Vec::new();
    fpx_convert::convert_with(
        fpx,
        ConvertOptions {
            format,
            lossless_only,
            ..ConvertOptions::default()
        },
        &mut out,
    )?;
    Ok(out)
}

/// JPEG (join refused, then fallback) and PNG both fail with an error
/// `check` accepts; `--lossless-only` gives the join's own refusal, never
/// `CannotJoin` (not joinable is for valid tiles; spec 0001, "Refusal codes").
fn assert_fails(fpx: &[u8], check: fn(&FpxError) -> bool, lossless: Refusal) {
    for format in [OutputFormat::Jpeg, OutputFormat::Png] {
        let err = convert(fpx, format, false).unwrap_err();
        assert!(check(&err), "{format:?}: {err:?}");
    }
    let err = convert(fpx, OutputFormat::Jpeg, true).unwrap_err();
    assert!(
        matches!(err, FpxError::JoinRefused { refusal, .. } if refusal == lossless),
        "{err:?}"
    );
}

#[test]
fn tile_smaller_than_the_header_tile_size_is_an_error() {
    // The header says 64 x 64 tiles; the one tile is an 8 x 8 JPEG.
    let s = common::make(&Spec {
        tile: 8,
        ..Spec::new(8, 8)
    });
    let fpx = common::fpx_with(
        &s,
        &Header {
            width: 64,
            height: 64,
            tile: 64,
            tile_count: None,
        },
    );
    assert_fails(
        &fpx,
        |e| matches!(e, FpxError::BadTile { index: 0, .. }),
        Refusal::CorruptTile,
    );
}

#[test]
fn tile_of_zero_or_one_byte_is_an_error() {
    for len in [0, 1] {
        let mut s = common::make(&Spec::new(64, 64));
        s.tiles[0].truncate(len);
        assert_fails(
            &common::fpx(&s),
            |e| matches!(e, FpxError::BadTile { index: 0, .. }),
            Refusal::CorruptTile,
        );
    }
}

#[test]
fn huge_image_is_refused_before_allocating() {
    // 65535 x 65535 would need 12.9 GB of RGB; no tiles at all.
    let s = common::make(&Spec::new(64, 64));
    let fpx = common::fpx_with(
        &s,
        &Header {
            width: 65535,
            height: 65535,
            tile: 64,
            tile_count: Some(0),
        },
    );
    assert_fails(
        &fpx,
        |e| matches!(e, FpxError::ImageTooLarge { .. }),
        Refusal::TooLarge,
    );
}
