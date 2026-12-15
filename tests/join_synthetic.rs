//! The lossless join on synthetic FlashPix files, checked independently of
//! the crate's own decoder: the joined JPEG is decoded by `jpeg-decoder`
//! and compared with each tile decoded on its own (`common::tile_by_tile`).
//! Then the refusals: each falls back to a re-encode, and with
//! `lossless_only` is `CannotJoin` (exit 3 at the command line).

mod common;

use common::{Spec, Synthetic};
use fpx_convert::error::FpxError;
use fpx_convert::{ConvertOptions, OutputFormat, jpeg_join};
use jpeg_encoder::SamplingFactor;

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

/// Joins `s` (it must be joinable: `lossless_only` succeeds) and returns
/// the largest difference from the tile-by-tile decode, over all pixels
/// (`margin` 0) or away from tile and image edges.
fn joined_diff(s: &Synthetic, margin: usize) -> u8 {
    let jpeg = convert(&common::fpx(s), OutputFormat::Jpeg, true).expect("joins");
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);
    let (pixels, w, h, c) = common::decode(&jpeg);
    assert_eq!((w, h), (s.width as usize, s.height as usize));
    let (reference, rc) = common::tile_by_tile(s);
    assert_eq!(c, rc);
    common::max_diff(&pixels, &reference, w, h, c, s.tile as usize, margin)
}

// ---------------------------------------------------------------------------
// Joins
// ---------------------------------------------------------------------------

#[test]
fn joins_4_2_0_with_partial_edge_tiles() {
    // 150 x 100: partial tiles right and bottom, partial MCUs on both axes.
    let s = common::make(&Spec::new(150, 100));
    assert_eq!(joined_diff(&s, 3), 0);
}

#[test]
fn joins_4_4_4_exactly() {
    // No chroma upsampling: every pixel equals the tile decode, edges too.
    let s = common::make(&Spec {
        sampling: SamplingFactor::R_4_4_4,
        ..Spec::new(150, 100)
    });
    assert_eq!(joined_diff(&s, 0), 0);
}

#[test]
fn joins_4_2_2() {
    let s = common::make(&Spec {
        sampling: SamplingFactor::R_4_2_2,
        ..Spec::new(150, 100)
    });
    assert_eq!(joined_diff(&s, 3), 0);
}

#[test]
fn joins_grayscale_exactly_and_png_still_refuses_it() {
    let s = common::make(&Spec {
        gray: true,
        sampling: SamplingFactor::R_4_4_4,
        ..Spec::new(150, 100)
    });
    assert_eq!(joined_diff(&s, 0), 0);
    // The pixel path (PNG, and the JPEG fallback) decodes RGB tiles only
    // (spec 0001, "Grayscale").
    let err = convert(&common::fpx(&s), OutputFormat::Png, false).unwrap_err();
    assert!(
        matches!(err, FpxError::UnexpectedPixelFormat { .. }),
        "{err:?}"
    );
}

#[test]
fn joins_a_single_tile() {
    let s = common::make(&Spec::new(64, 64));
    assert_eq!(s.tiles.len(), 1);
    assert_eq!(joined_diff(&s, 3), 0);
}

#[test]
fn joins_an_image_smaller_than_one_mcu() {
    // 4:4:4 and grayscale have no upsampling, so every pixel must match.
    for (w, h) in [(8, 8), (1, 1), (5, 3)] {
        let s = common::make(&Spec {
            sampling: SamplingFactor::R_4_4_4,
            ..Spec::new(w, h)
        });
        assert_eq!(joined_diff(&s, 0), 0, "4:4:4 {w}x{h}");
        let s = common::make(&Spec {
            gray: true,
            ..Spec::new(w, h)
        });
        assert_eq!(joined_diff(&s, 0), 0, "gray {w}x{h}");
    }
    // 4:2:0: one 16 x 16 MCU, cropped; jpeg-decoder reads it at the size.
    for (w, h) in [(8, 8), (1, 1)] {
        let s = common::make(&Spec::new(w, h));
        let jpeg = convert(&common::fpx(&s), OutputFormat::Jpeg, true).unwrap();
        let (_, dw, dh, _) = common::decode(&jpeg);
        assert_eq!((dw, dh), (w as usize, h as usize));
    }
}

#[test]
fn joins_height_not_a_multiple_of_the_mcu() {
    // Width a whole number of tiles, height not even of 16 px MCUs.
    let s = common::make(&Spec::new(128, 72));
    assert_eq!(joined_diff(&s, 3), 0);
}

#[test]
fn joins_tiles_with_restart_intervals() {
    for interval in [1, 3] {
        let s = common::make(&Spec {
            restart: Some(interval),
            ..Spec::new(150, 100)
        });
        assert!(s.tiles[0].windows(2).any(|w| w == [0xFF, 0xDD]), "DRI");
        assert_eq!(joined_diff(&s, 3), 0, "restart interval {interval}");
    }
}

#[test]
fn joins_tiles_with_their_own_different_huffman_tables() {
    // Every tile carries its own tables, same quantisation. Tile 1's
    // Huffman tables are made different by re-coding it alone with optimal
    // tables (the join of one tile; `jpeg-encoder`'s own optimised mode
    // writes one scan per component, which the join refuses). The
    // coefficients are the same numbers whatever their coding, so this
    // joins losslessly.
    let mut s = common::make(&Spec {
        own_tables: true,
        ..Spec::new(150, 100)
    });
    assert!(s.tables.is_none());
    let alone = jpeg_join::TiledJpeg {
        width: 64,
        height: 64,
        tile_width: 64,
        tile_height: 64,
        tiles: vec![jpeg_join::Tile {
            compress_type: 2,
            compress_subtype: s.subtype,
            tables: None,
            data: &s.tiles[1],
        }],
    };
    let recoded = common::strip_app(&jpeg_join::join(&alone, None).unwrap());
    let dht = |t: &[u8]| {
        let at = common::find_segment(t, 0xC4).unwrap();
        let len = usize::from(u16::from_be_bytes([t[at + 2], t[at + 3]]));
        t[at..at + 2 + len].to_vec()
    };
    assert_ne!(dht(&s.tiles[0]), dht(&recoded), "tables differ");
    // The re-coded tile is the reference for tile 1 below, so hold it to the
    // original first, with the independent decoder.
    assert_eq!(
        common::decode(&recoded),
        common::decode(&s.tiles[1]),
        "re-coding tile 1 changed its pixels"
    );
    s.tiles[1] = recoded;
    assert_eq!(joined_diff(&s, 3), 0);
}

#[test]
fn bytes_after_the_last_mcu_are_ignored() {
    let clean = common::make(&Spec::new(150, 100));
    let mut padded = common::make(&Spec::new(150, 100));
    for tile in &mut padded.tiles {
        let eoi = tile.len() - 2;
        tile.splice(eoi..eoi, [0x12, 0x34, 0x00, 0x56]);
    }
    let a = convert(&common::fpx(&clean), OutputFormat::Jpeg, true).unwrap();
    let b = convert(&common::fpx(&padded), OutputFormat::Jpeg, true).unwrap();
    assert_eq!(a, b);
}

// ---------------------------------------------------------------------------
// Refusals: fallback, and CannotJoin with lossless_only
// ---------------------------------------------------------------------------

/// `s` is refused with a reason containing `reason`; without
/// `lossless_only` the re-encode fallback writes a JPEG of the right size.
fn assert_refused(s: &Synthetic, reason: &str) {
    let fpx = common::fpx(s);
    let parsed = fpx_convert::parse::parse(&fpx).unwrap();
    let err = jpeg_join::join(&parsed.tiled_jpeg().unwrap(), None).unwrap_err();
    assert!(
        err.reason.contains(reason),
        "refused for '{err}', want '{reason}'"
    );
    assert_eq!(err.kind, jpeg_join::JoinErrorKind::NotJoinable, "{err}");

    match convert(&fpx, OutputFormat::Jpeg, true) {
        Err(FpxError::CannotJoin(text)) => assert!(text.contains(reason)),
        other => panic!("lossless-only gave {other:?}"),
    }
    let jpeg = convert(&fpx, OutputFormat::Jpeg, false).expect("fallback re-encodes");
    let (_, w, h, c) = common::decode(&jpeg);
    assert_eq!((w, h, c), (s.width as usize, s.height as usize, 3));
}

#[test]
fn refuses_different_quantisation_per_tile() {
    let s = common::make(&Spec {
        own_tables: true,
        quality: |n| if n == 1 { 50 } else { 90 },
        ..Spec::new(150, 100)
    });
    assert_refused(&s, "different quantisation tables");
}

#[test]
fn refuses_different_component_ids_per_tile() {
    let mut s = common::make(&Spec::new(150, 100));
    common::set_component_ids(&mut s.tiles[1], &[0, 1, 7]);
    assert_refused(&s, "different components");
}

#[test]
fn refuses_rgb_component_ids() {
    let mut s = common::make(&Spec::new(150, 100));
    for tile in &mut s.tiles {
        common::set_component_ids(tile, b"RGB");
    }
    assert_refused(&s, "colour space other than YCbCr");
}

#[test]
fn refuses_app14_in_a_tile() {
    let mut s = common::make(&Spec::new(150, 100));
    // Adobe APP14, transform 1 (YCbCr).
    common::insert_segment(&mut s.tiles[1], 0xEE, b"Adobe\0\x64\0\0\0\0\x01");
    assert_refused(&s, "APP14");
}

#[test]
fn refuses_a_tile_size_not_a_whole_number_of_mcus() {
    let s = common::make(&Spec {
        tile: 40,
        ..Spec::new(80, 80)
    });
    assert_refused(&s, "not a whole number");
}

#[test]
fn refuses_progressive_tiles() {
    let s = common::make(&Spec {
        progressive: true,
        own_tables: true,
        ..Spec::new(150, 100)
    });
    assert_refused(&s, "not baseline");
}

#[test]
fn refuses_16_bit_quantisation_tables() {
    let mut s = common::make(&Spec::new(150, 100));
    s.tables = s.tables.as_deref().map(common::widen_dqt);
    assert_refused(&s, "16-bit quantisation table");
}
