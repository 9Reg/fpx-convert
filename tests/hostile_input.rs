//! Hostile FlashPix input: each file below is hand-built from bytes and must
//! be refused with an error, never a panic, an abort or an unbounded read.

mod common;

use common::{Header, Spec};
use fpx_convert::error::{FpxError, Refusal};
use fpx_convert::{ConvertOptions, OutputFormat};

/// A tile whose `SOF0` claims `w x h`, three components, with a scan header
/// but no entropy data.
fn tile_claiming(w: u16, h: u16) -> Vec<u8> {
    let mut t = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 8];
    t.extend_from_slice(&h.to_be_bytes());
    t.extend_from_slice(&w.to_be_bytes());
    t.push(3);
    for id in 1..=3u8 {
        t.extend_from_slice(&[id, 0x11, 0]);
    }
    t.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x0C, 3]);
    for id in 1..=3u8 {
        t.extend_from_slice(&[id, 0x00]);
    }
    t.extend_from_slice(&[0, 63, 0, 0x00, 0xFF, 0xD9]);
    t
}

fn parse(fpx: &[u8]) -> Result<fpx_convert::parse::DecodedImage, FpxError> {
    fpx_convert::parse::parse_and_decode(fpx)
}

#[test]
fn tile_claiming_65535_square_is_refused_before_decoding() {
    let mut s = common::make(&Spec {
        own_tables: true,
        ..Spec::new(64, 64)
    });
    s.tiles[0] = tile_claiming(65535, 65535);
    let err = parse(&common::fpx(&s)).unwrap_err();
    assert!(matches!(err, FpxError::BadTile { index: 0, .. }), "{err:?}");
    assert_eq!(err.refusal(), Some(Refusal::CorruptTile));
    let text = err.to_string();
    assert!(
        text.contains("65535x65535") && text.contains("64x64"),
        "{text}"
    );
}

#[test]
fn header_tile_size_past_the_cap_is_refused() {
    let s = common::make(&Spec::new(64, 64));
    let fpx = common::fpx_with(
        &s,
        &Header {
            width: 64,
            height: 64,
            tile: 65535,
            tile_count: Some(1),
        },
    );
    let err = parse(&fpx).unwrap_err();
    assert!(matches!(err, FpxError::ImageTooLarge { .. }), "{err:?}");
    // And a tile side past JPEG's 65535, on its own.
    let fpx = common::fpx_with(
        &s,
        &Header {
            width: 64,
            height: 64,
            tile: u32::MAX,
            tile_count: Some(1),
        },
    );
    let err = parse(&fpx).unwrap_err();
    assert!(matches!(err, FpxError::ImageTooLarge { .. }), "{err:?}");
}

#[test]
fn bad_tile_error_carries_its_reason() {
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
    let err = parse(&fpx).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("8x8") && text.contains("64x64"), "{text}");
    assert!(!text.contains("invalid JPEG data"), "{text}");
}

#[test]
fn more_tiles_than_the_grid_holds_is_refused() {
    // Two 64 x 64 tiles, the header says a 64 x 64 image.
    let s = common::make(&Spec::new(128, 64));
    assert_eq!(s.tiles.len(), 2);
    let fpx = common::fpx_with(
        &s,
        &Header {
            width: 64,
            height: 64,
            tile: 64,
            tile_count: None,
        },
    );
    let err = parse(&fpx).unwrap_err();
    assert!(matches!(err, FpxError::CorruptHeader { .. }), "{err:?}");
    assert_eq!(err.refusal(), Some(Refusal::CorruptStructure));
}

#[test]
fn fewer_tiles_than_the_grid_is_refused_on_every_output_path() {
    // Two 64 x 64 tiles exist; the header lists one for a 128 x 64 image.
    let s = common::make(&Spec::new(128, 64));
    let fpx = common::fpx_with(
        &s,
        &Header {
            width: 128,
            height: 64,
            tile: 64,
            tile_count: Some(1),
        },
    );
    for format in [OutputFormat::Png, OutputFormat::Jpeg] {
        let mut out = Vec::new();
        let options = ConvertOptions {
            format,
            lossless_only: false,
            ..ConvertOptions::default()
        };
        let err = fpx_convert::convert_with(&fpx, options, &mut out).unwrap_err();
        assert!(matches!(err, FpxError::CorruptHeader { .. }), "{err:?}");
        assert!(out.is_empty());
    }
}

#[test]
fn tile_far_larger_than_the_image_is_refused() {
    // A 1 x 1 image with one 8192 x 8192 tile: ~64 Mpx decoded for one pixel.
    let s = common::make(&Spec::new(64, 64));
    let fpx = common::fpx_with(
        &s,
        &Header {
            width: 1,
            height: 1,
            tile: 8192,
            tile_count: Some(1),
        },
    );
    let err = parse(&fpx).unwrap_err();
    assert!(matches!(err, FpxError::CorruptHeader { .. }), "{err:?}");
}

#[test]
fn tile_count_past_the_header_stream_is_refused() {
    let s = common::make(&Spec::new(64, 64));
    let fpx = common::fpx_with(
        &s,
        &Header {
            width: 64,
            height: 64,
            tile: 64,
            tile_count: Some(u32::MAX),
        },
    );
    let err = parse(&fpx).unwrap_err();
    assert!(matches!(err, FpxError::Truncated { .. }), "{err:?}");
}

#[test]
fn many_resolutions_sharing_one_header_chain_are_bounded() {
    use std::io::{Cursor, Write};

    // A valid header (no tiles) padded to ~100 KB so it lives in the FAT.
    let mut header = vec![0u8; 28];
    for v in [36u32, 8, 8, 0, 8, 8, 3, 36, 16] {
        header.extend_from_slice(&v.to_le_bytes());
    }
    let small = header.clone();
    header.resize(100_000, 0);

    let root = "/Data Object Store 000001";
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    cf.create_storage(root).unwrap();
    cf.create_stream(format!("{root}/\u{5}Image Contents"))
        .unwrap()
        .write_all(&common_property_set())
        .unwrap();
    const COUNT: usize = 40;
    for i in 0..COUNT {
        let storage = format!("{root}/Resolution {i:04}");
        cf.create_storage(&storage).unwrap();
        let content = if i == 0 { &header } else { &small };
        cf.create_stream(format!("{storage}/Subimage 0000 Header"))
            .unwrap()
            .write_all(content)
            .unwrap();
    }
    let mut bytes = cf.into_inner().into_inner();

    // Point every header stream's directory entry at the first one's chain.
    let name: Vec<u8> = "Subimage 0000 Header"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let entries: Vec<usize> = (0..bytes.len().saturating_sub(name.len()))
        .filter(|&p| bytes[p..p + name.len()] == name[..])
        .collect();
    assert_eq!(entries.len(), COUNT);
    let big = *entries
        .iter()
        .find(|&&e| bytes[e + 120] != small.len() as u8)
        .unwrap();
    let (start, size) = (
        bytes[big + 116..big + 120].to_vec(),
        bytes[big + 120..big + 128].to_vec(),
    );
    for &e in entries.iter().filter(|&&e| e != big) {
        bytes[e + 116..e + 120].copy_from_slice(&start);
        bytes[e + 120..e + 128].copy_from_slice(&size);
    }
    // One read of the shared chain fits the file; a second does not.
    assert!(bytes.len() < 2 * header.len());
    let err = fpx_convert::parse::parse(&bytes).unwrap_err();
    assert!(
        matches!(&err, FpxError::CorruptHeader { reason, .. } if reason.contains("together hold more bytes")),
        "{err:?}"
    );
    assert_eq!(err.refusal(), Some(Refusal::CorruptStructure));
}

/// An `Image Contents` property set with no properties.
fn common_property_set() -> Vec<u8> {
    let mut b = vec![0xFE, 0xFF, 0, 0, 0, 0, 0, 0];
    b.extend_from_slice(&[0u8; 16]);
    b.extend_from_slice(&1u32.to_le_bytes());
    b.extend_from_slice(&[0u8; 16]);
    b.extend_from_slice(&48u32.to_le_bytes());
    b.extend_from_slice(&8u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b
}
