//! Decodes a resolution's tiles into one full RGB pixel buffer.
//!
//! Tiles are JPEG-compressed but, when they share a table group, don't
//! carry their own quantization/Huffman tables (see `image_contents`).
//! What's on disk for such a tile is a *second*, headerless JPEG stream:
//! `SOI SOF SOS <entropy-coded data> EOI` with no `DQT`/`DHT` segments.
//! libfpx's own decoder handles this by concatenating the shared
//! tables-only stream with the tile stream and feeding both `SOI`/`EOI`
//! pairs straight through a marker parser that tolerates the duplication.
//! A general-purpose JPEG decoder (`jpeg-decoder`, used here) doesn't
//! tolerate that, so instead this module splices the two into one
//! ordinary, valid JPEG before decoding: `SOI` + shared `DQT`/`DHT`
//! segments + the tile's own `SOF`/`SOS`/entropy-coded data/`EOI`. This
//! reconstructs exactly the byte sequence libfpx itself writes for a
//! self-contained (non-shared-table) tile, which is why any standard
//! decoder can read it. Verified end-to-end against a real sample file.

use std::collections::HashMap;
use std::io::Cursor;

use crate::error::{FpxError, Result};
use crate::subimage_header::{COMPRESS_TYPE_JPEG, SubimageHeader};

/// Splices a shared JPEG tables-only stream (`SOI DQT.. DHT.. EOI`) with a
/// tile's headerless JPEG stream (`SOI SOF SOS <data> EOI`) into one
/// ordinary JPEG (`SOI DQT.. DHT.. SOF SOS <data> EOI`). `tile` must be
/// at least 2 bytes long (the caller checks).
fn splice_jpeg(tables: &[u8], tile: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + tables.len() + tile.len());
    out.extend_from_slice(&[0xFF, 0xD8]); // SOI
    if tables.len() > 4 {
        out.extend_from_slice(&tables[2..tables.len() - 2]); // drop tables' own SOI/EOI
    }
    out.extend_from_slice(&tile[2..]); // drop tile's own SOI, keep its EOI
    out
}

/// Decodes every tile in `header` and assembles them into one
/// `width * height * 3` RGB byte buffer. `subimage_data` is the matching
/// `Subimage 0000 Data` stream's content (28-byte FPX prefix already
/// stripped). `jpeg_tables` maps each shared-tables group index (as found
/// in a tile's `compressionSubtype`) to that group's tables-only JPEG blob.
pub fn decode_resolution(
    stream_name: &str,
    subimage_data: &[u8],
    header: &SubimageHeader,
    jpeg_tables: &HashMap<u8, Vec<u8>>,
    decoded: &mut usize,
) -> Result<Vec<u8>> {
    let width = header.width as usize;
    let height = header.height as usize;
    let tile_width = header.tile_width as usize;
    let tile_height = header.tile_height as usize;

    // Cap before allocating: the header's size is hostile input.
    let too_large = |width: u32, height: u32| FpxError::ImageTooLarge {
        width,
        height,
        cap: crate::jpeg_join::MAX_PIXELS,
    };
    if u64::from(header.width) * u64::from(header.height) > crate::jpeg_join::MAX_PIXELS {
        return Err(too_large(header.width, header.height));
    }
    // A tile is one JPEG: at most 65535 a side, and within the pixel cap too,
    // so the tile buffer sizes below cannot overflow or run away.
    if header.tile_width > u32::from(u16::MAX)
        || header.tile_height > u32::from(u16::MAX)
        || u64::from(header.tile_width) * u64::from(header.tile_height)
            > crate::jpeg_join::MAX_PIXELS
    {
        return Err(too_large(header.tile_width, header.tile_height));
    }
    let tiles_per_row = width.div_ceil(tile_width);
    let tiles_down = height.div_ceil(tile_height);
    // FlashPix tiles are 64 a side: a tile much larger than the image is a
    // decode far bigger than the image it carries.
    if tile_width > width.max(64) || tile_height > height.max(64) {
        return Err(FpxError::CorruptHeader {
            stream: crate::parse::HEADER_LABEL.to_string(),
            reason: "has a tile size far larger than the image".into(),
        });
    }
    // The grid is exact: more tiles would only be decoded and thrown away,
    // fewer would leave black holes in the image.
    if tiles_per_row
        .checked_mul(tiles_down)
        .is_none_or(|grid| header.tiles.len() != grid)
    {
        return Err(FpxError::CorruptHeader {
            stream: crate::parse::HEADER_LABEL.to_string(),
            reason: "lists a tile count that does not match its image size and tile size".into(),
        });
    }
    let tile_buffer_len = tile_width * tile_height * 3;
    let full_len = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| too_large(header.width, header.height))?;
    let mut full = vec![0u8; full_len];

    for (index, tile) in header.tiles.iter().enumerate() {
        if tile.compress_type != COMPRESS_TYPE_JPEG {
            return Err(FpxError::UnsupportedCompression {
                stream: stream_name.to_string(),
                found: tile.compress_type,
            });
        }

        let tile_end = tile.offset.checked_add(tile.size);
        let tile_bytes = tile_end
            .and_then(|end| subimage_data.get(tile.offset..end))
            .ok_or_else(|| FpxError::Truncated {
                stream: stream_name.to_string(),
                needed: tile_end.unwrap_or(usize::MAX),
                found: subimage_data.len(),
            })?;
        let bad_tile = |reason: String| FpxError::BadTile {
            stream: stream_name.to_string(),
            index,
            reason,
        };
        if tile_bytes.len() < 2 {
            return Err(bad_tile(format!(
                "the tile is {} bytes, too short for a JPEG stream",
                tile_bytes.len()
            )));
        }

        let table_index = tile.jpeg_tables_index();
        let spliced;
        let jpeg_bytes: &[u8] = if table_index == 0 {
            tile_bytes
        } else {
            let tables = jpeg_tables.get(&table_index).ok_or_else(|| {
                FpxError::MissingEntry(format!(
                    "tile {index} in '{stream_name}' references JPEG-tables group {table_index}, which is missing from 'Image Contents'"
                ))
            })?;
            spliced = splice_jpeg(tables, tile_bytes);
            &spliced
        };

        let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(jpeg_bytes));
        // Only a late limit (jpeg-decoder checks it after the planes are
        // allocated); the guard that matters is the size check below.
        decoder.set_max_decoding_buffer_size(tile_buffer_len);
        let decode_error = |source| FpxError::TileDecode {
            stream: stream_name.to_string(),
            index,
            source,
        };
        // Read the frame header first: the JPEG's own size is hostile and
        // `decode` allocates from it, so check it against the header's tile
        // size before decoding.
        decoder.read_info().map_err(decode_error)?;
        let info = decoder
            .info()
            .ok_or_else(|| bad_tile("the JPEG has no frame header".into()))?;
        if info.pixel_format != jpeg_decoder::PixelFormat::RGB24 {
            return Err(FpxError::UnexpectedPixelFormat {
                stream: stream_name.to_string(),
                index,
                found: info.pixel_format,
            });
        }
        // The copy below reads whole tile rows: the tile must decode to
        // exactly the header's tile size.
        if usize::from(info.width) != tile_width || usize::from(info.height) != tile_height {
            return Err(bad_tile(format!(
                "the tile is {}x{}, the header says {tile_width}x{tile_height}",
                info.width, info.height
            )));
        }
        let pixels = decoder.decode().map_err(decode_error)?;
        if pixels.len() != tile_buffer_len {
            return Err(bad_tile(format!(
                "the tile decoded to {} bytes, expected {tile_buffer_len}",
                pixels.len()
            )));
        }

        let col = index % tiles_per_row;
        let row = index / tiles_per_row;
        let x0 = col * tile_width;
        let y0 = row * tile_height;
        let crop_width = tile_width.min(width.saturating_sub(x0));
        let crop_height = tile_height.min(height.saturating_sub(y0));

        for ty in 0..crop_height {
            let src_start = (ty * tile_width) * 3;
            let dst_start = ((y0 + ty) * width + x0) * 3;
            let src = pixels.get(src_start..src_start + crop_width * 3);
            let dst = full.get_mut(dst_start..dst_start + crop_width * 3);
            match (src, dst) {
                (Some(src), Some(dst)) => dst.copy_from_slice(src),
                _ => return Err(bad_tile("the tile does not fit the image".into())),
            }
        }
        *decoded += 1;
    }

    Ok(full)
}
