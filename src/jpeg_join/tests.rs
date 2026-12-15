//! Unit tests for the tile join. Synthetic tiles are made with the
//! `jpeg-encoder` crate (already a dependency): each 64 × 64 tile is
//! encoded as its own 4:2:0 JPEG, then split the way FlashPix stores it —
//! one shared `SOI DQT DHT EOI` blob and per tile `SOI SOF0 SOS … EOI`.

use std::io::Cursor;

use jpeg_encoder::{ColorType, Encoder, SamplingFactor};

use super::*;

/// Small deterministic generator (no `rand` dependency).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

/// Splits a whole JPEG into (tables-only blob, tables-free stream).
fn split_jpeg(jpeg: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut tables = vec![0xFF, 0xD8];
    let mut stream = vec![0xFF, 0xD8];
    let mut pos = 2;
    loop {
        assert_eq!(jpeg[pos], 0xFF);
        let marker = jpeg[pos + 1];
        let len = usize::from(u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]));
        let segment = &jpeg[pos..pos + 2 + len];
        match marker {
            0xDB | 0xC4 => tables.extend_from_slice(segment),
            0xDA => {
                stream.extend_from_slice(&jpeg[pos..]);
                break;
            }
            0xE0..=0xEF => {}
            _ => stream.extend_from_slice(segment),
        }
        pos += 2 + len;
    }
    tables.extend_from_slice(&[0xFF, 0xD9]);
    (tables, stream)
}

/// Pixel at global (x, y): smooth gradients plus some texture, so blocks
/// have both DC and AC content.
fn pixel(x: usize, y: usize, rng: &mut Lcg) -> [u8; 3] {
    let n = rng.below(24) as usize;
    [
        ((x * 3 + y + n) % 256) as u8,
        ((x + y * 2 + ((x / 7) % 3) * 40) % 256) as u8,
        ((255 - x.min(255)) / 2 + (y % 50) + n) as u8,
    ]
}

/// A synthetic FlashPix-like tile set for a `width × height` image.
struct Synthetic {
    width: u32,
    height: u32,
    tables: Vec<u8>,
    tiles: Vec<Vec<u8>>,
}

fn make_tiles(width: u32, height: u32, sampling: impl Fn(usize) -> SamplingFactor) -> Synthetic {
    let tiles_x = width.div_ceil(64) as usize;
    let tiles_y = height.div_ceil(64) as usize;
    let mut rng = Lcg(42);
    let mut tables = None;
    let mut tiles = Vec::new();
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let mut rgb = Vec::with_capacity(64 * 64 * 3);
            for y in 0..64 {
                for x in 0..64 {
                    rgb.extend_from_slice(&pixel(tx * 64 + x, ty * 64 + y, &mut rng));
                }
            }
            let mut jpeg = Vec::new();
            let mut encoder = Encoder::new(&mut jpeg, 90);
            encoder.set_sampling_factor(sampling(ty * tiles_x + tx));
            encoder.encode(&rgb, 64, 64, ColorType::Rgb).unwrap();
            let (t, stream) = split_jpeg(&jpeg);
            tables.get_or_insert(t);
            tiles.push(stream);
        }
    }
    Synthetic {
        width,
        height,
        tables: tables.unwrap(),
        tiles,
    }
}

fn source(s: &Synthetic) -> TiledJpeg<'_> {
    TiledJpeg {
        width: s.width,
        height: s.height,
        tile_width: 64,
        tile_height: 64,
        tiles: s
            .tiles
            .iter()
            .map(|data| Tile {
                compress_type: 2,
                compress_subtype: 0x0101_2200,
                tables: Some(&s.tables),
                data,
            })
            .collect(),
    }
}

fn rgb_of(jpeg: &[u8]) -> (Vec<u8>, u16, u16) {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(jpeg));
    let pixels = decoder.decode().unwrap();
    let info = decoder.info().unwrap();
    (pixels, info.width, info.height)
}

/// Today's tile-by-tile decode, for comparison: splice tables + tile, decode.
fn tile_by_tile_rgb(s: &Synthetic) -> Vec<u8> {
    let (w, h) = (s.width as usize, s.height as usize);
    let tiles_x = w.div_ceil(64);
    let mut full = vec![0u8; w * h * 3];
    for (i, tile) in s.tiles.iter().enumerate() {
        let mut spliced = vec![0xFF, 0xD8];
        spliced.extend_from_slice(&s.tables[2..s.tables.len() - 2]);
        spliced.extend_from_slice(&tile[2..]);
        let (pixels, _, _) = rgb_of(&spliced);
        let (x0, y0) = ((i % tiles_x) * 64, (i / tiles_x) * 64);
        for y in 0..64.min(h - y0) {
            for x in 0..64.min(w - x0) {
                let d = ((y0 + y) * w + x0 + x) * 3;
                let src = (y * 64 + x) * 3;
                full[d..d + 3].copy_from_slice(&pixels[src..src + 3]);
            }
        }
    }
    full
}

#[test]
fn joined_coefficients_equal_the_tiles_exactly() {
    // 150 x 100: partial tiles on the right and bottom, MCUs cropped.
    let s = make_tiles(150, 100, |_| SamplingFactor::R_4_2_0);
    let src = source(&s);
    let tiles = decode_tiles(&src).unwrap();
    let joined = join(&src, None).unwrap();
    let back = decode_jpeg(&joined).unwrap();
    assert_eq!((back.width, back.height), (150, 100));
    assert_eq!(back.components, tiles.components);
    assert_eq!(back.dqt, tiles.dqt);
    // 10 x 7 MCUs of 4 Y + 1 Cb + 1 Cr blocks.
    let blocks: usize = back.components.iter().map(|c| c.blocks.len()).sum();
    assert_eq!(blocks, 10 * 7 * 6);
}

#[test]
fn dqt_is_copied_byte_exact() {
    let s = make_tiles(64, 64, |_| SamplingFactor::R_4_2_0);
    let joined = join(&source(&s), None).unwrap();
    let mut tables = Tables::default();
    read_segments(&s.tables, &mut tables, "t", false).unwrap();
    assert!(!tables.dqt.is_empty());
    assert!(joined.windows(tables.dqt.len()).any(|w| w == tables.dqt));
}

#[test]
fn independent_decoder_sees_the_same_image() {
    let s = make_tiles(150, 100, |_| SamplingFactor::R_4_2_0);
    let joined = join(&source(&s), None).unwrap();
    let (pixels, w, h) = rgb_of(&joined);
    assert_eq!((w, h), (150, 100));
    let reference = tile_by_tile_rgb(&s);
    // Away from tile edges and image edges (where chroma upsampling sees
    // different neighbours) the pixels are identical.
    let near_edge = |v: usize, size: usize| v % 64 < 3 || v % 64 > 60 || v + 3 >= size;
    let mut max_interior = 0u8;
    for y in 0..100 {
        for x in 0..150 {
            for c in 0..3 {
                let i = (y * 150 + x) * 3 + c;
                let d = pixels[i].abs_diff(reference[i]);
                if !near_edge(x, 150) && !near_edge(y, 100) {
                    max_interior = max_interior.max(d);
                }
            }
        }
    }
    assert_eq!(max_interior, 0, "interior pixels differ");
}

#[test]
fn exif_is_written_as_app1() {
    let s = make_tiles(64, 64, |_| SamplingFactor::R_4_2_0);
    let exif = b"II*\0test-payload";
    let joined = join(&source(&s), Some(exif)).unwrap();
    let mut expected = vec![0xFF, 0xE1, 0x00, (2 + 6 + exif.len()) as u8];
    expected.extend_from_slice(b"Exif\0\0");
    expected.extend_from_slice(exif);
    assert!(joined.windows(expected.len()).any(|w| w == expected));
    decode_jpeg(&joined).unwrap();
}

#[test]
fn random_coefficients_round_trip() {
    let mut rng = Lcg(7);
    let components = [
        Component {
            id: 1,
            h: 2,
            v: 2,
            tq: 0,
        },
        Component {
            id: 2,
            h: 1,
            v: 1,
            tq: 1,
        },
        Component {
            id: 3,
            h: 1,
            v: 1,
            tq: 1,
        },
    ];
    let mut dqt = vec![0xFF, 0xDB, 0x00, 2 + 2 * 65];
    for id in 0..2u8 {
        dqt.push(id);
        dqt.extend(std::iter::repeat_n(1u8, 64));
    }
    let (mut image, _, _) = empty_image(40, 24, &components, dqt).unwrap();
    for grid in &mut image.components {
        for block in &mut grid.blocks {
            block[0] = rng.below(2001) as i16 - 1000;
            for coefficient in block.iter_mut().skip(1) {
                // Mostly zeros, with long runs and the full AC range.
                if rng.below(4) == 0 {
                    *coefficient = rng.below(2047) as i16 - 1023;
                }
            }
        }
    }
    image.components[0].blocks[0] = [0; 64]; // all-zero block: EOB only
    image.components[1].blocks[0][63] = -1023; // run of 62 zeros: ZRLs
    let jpeg = encode(&image, None).unwrap();
    let back = decode_jpeg(&jpeg).unwrap();
    assert_eq!(back, image);
}

#[test]
fn bit_writer_stuffs_ff_and_pads_with_ones() {
    let mut w = BitWriter::new();
    w.put(0xFF, 8);
    w.put(0b101, 3);
    assert_eq!(w.finish(), vec![0xFF, 0x00, 0b1011_1111]);

    let mut w = BitWriter::new();
    w.put(0b1111, 4);
    // Padding a byte of all ones also needs a stuffed zero.
    assert_eq!(w.finish(), vec![0xFF, 0x00]);
}

#[test]
fn bit_reader_unstuffs_and_stops_at_markers() {
    let data = [0xFF, 0x00, 0x80, 0xFF, 0xD9];
    let mut r = BitReader::new(&data);
    for _ in 0..8 {
        assert_eq!(r.bit().unwrap(), 1);
    }
    assert_eq!(r.bit().unwrap(), 1);
    for _ in 0..7 {
        assert_eq!(r.bit().unwrap(), 0);
    }
    assert!(r.bit().is_err());
}

/// Kraft sum of the code lengths, as a fraction of 2^16.
fn kraft(spec: &HuffSpec) -> u64 {
    spec.counts
        .iter()
        .enumerate()
        .map(|(i, &n)| u64::from(n) << (15 - i))
        .sum()
}

#[test]
fn optimal_table_is_valid_and_short_for_frequent_symbols() {
    let mut freq = [0u64; 256];
    freq[0] = 1000;
    freq[1] = 500;
    freq[2] = 10;
    freq[3] = 10;
    freq[200] = 1;
    let spec = optimal_table(&freq);
    assert_eq!(spec.values.len(), 5);
    assert_eq!(spec.values[0], 0, "the most frequent symbol comes first");
    assert!(kraft(&spec) < 1 << 16, "the all-ones code must stay free");
    let encoder = HuffEncoder::new(&spec);
    assert!(encoder.size[0] <= encoder.size[1]);
    assert!(encoder.size[1] <= encoder.size[200]);
}

#[test]
fn optimal_table_limits_lengths_to_16_bits() {
    // Fibonacci counts make the unlimited Huffman tree as deep as possible.
    let mut freq = [0u64; 256];
    let (mut a, mut b) = (1u64, 1u64);
    for f in freq.iter_mut().take(40) {
        *f = a;
        (a, b) = (b, a + b);
    }
    let spec = optimal_table(&freq);
    assert_eq!(spec.values.len(), 40);
    assert_eq!(
        spec.counts.iter().map(|&c| usize::from(c)).sum::<usize>(),
        40
    );
    assert!(kraft(&spec) < 1 << 16);

    // Every symbol encodes and decodes back through the table.
    let encoder = HuffEncoder::new(&spec);
    let decoder = HuffDecoder::new(&spec.counts, &spec.values).unwrap();
    let mut w = BitWriter::new();
    for s in 0..40usize {
        assert!((1..=16).contains(&encoder.size[s]));
        w.put(u32::from(encoder.code[s]), u32::from(encoder.size[s]));
    }
    let data = w.finish();
    let mut r = BitReader::new(&data);
    for s in 0..40u8 {
        assert_eq!(decoder.decode(&mut r).unwrap(), s);
    }
}

#[test]
fn optimal_table_with_all_256_symbols() {
    let mut rng = Lcg(3);
    let mut freq = [0u64; 256];
    for f in &mut freq {
        *f = u64::from(rng.below(100_000)) + 1;
    }
    let spec = optimal_table(&freq);
    assert_eq!(spec.values.len(), 256);
    assert!(kraft(&spec) < 1 << 16);
    HuffDecoder::new(&spec.counts, &spec.values).unwrap();
}

// --- refusals: each is an error, never a panic -----------------------------

fn refusal(s: &Synthetic) -> String {
    match join(&source(s), None) {
        Ok(_) => panic!("expected a refusal"),
        Err(e) => e.reason,
    }
}

#[test]
fn refuses_bad_marker_lengths() {
    let mut s = make_tiles(64, 64, |_| SamplingFactor::R_4_2_0);
    // SOF0 is the tile's first segment: length 1, then past the end.
    assert_eq!(&s.tiles[0][2..4], &[0xFF, 0xC0]);
    s.tiles[0][4..6].copy_from_slice(&[0x00, 0x01]);
    assert!(refusal(&s).contains("length"));
    s.tiles[0][4..6].copy_from_slice(&[0xFF, 0xF0]);
    assert!(refusal(&s).contains("past the end"));
    // Shared tables blob cut inside a segment.
    let mut s = make_tiles(64, 64, |_| SamplingFactor::R_4_2_0);
    s.tables.truncate(20);
    refusal(&s);
}

#[test]
fn refuses_truncated_entropy_data() {
    let mut s = make_tiles(128, 64, |_| SamplingFactor::R_4_2_0);
    let len = s.tiles[1].len();
    s.tiles[1].truncate(len / 2);
    assert!(refusal(&s).contains("ended early"));
}

#[test]
fn refuses_mismatched_sampling() {
    let s = make_tiles(128, 64, |i| {
        if i == 1 {
            SamplingFactor::R_4_4_4
        } else {
            SamplingFactor::R_4_2_0
        }
    });
    assert!(refusal(&s).contains("sampling"));
}

#[test]
fn refuses_progressive_and_wrong_compression() {
    let mut s = make_tiles(64, 64, |_| SamplingFactor::R_4_2_0);
    s.tiles[0][3] = 0xC2;
    assert!(refusal(&s).contains("not baseline"));

    let s = make_tiles(64, 64, |_| SamplingFactor::R_4_2_0);
    let mut src = source(&s);
    src.tiles[0].compress_type = 1;
    assert!(
        join(&src, None)
            .unwrap_err()
            .reason
            .contains("compression type 1")
    );

    let mut src = source(&s);
    src.tiles[0].compress_subtype = 0x0100_2200; // no colour conversion
    assert!(join(&src, None).unwrap_err().reason.contains("colour"));
}

#[test]
fn refuses_wrong_tile_count_and_oversized_images() {
    let s = make_tiles(128, 64, |_| SamplingFactor::R_4_2_0);
    let mut src = source(&s);
    src.tiles.pop();
    assert!(join(&src, None).unwrap_err().reason.contains("grid"));

    let mut src = source(&s);
    src.width = 65_535;
    src.height = 65_535;
    assert!(join(&src, None).unwrap_err().reason.contains("cap"));
}

#[test]
fn refuses_codes_longer_than_16_bits() {
    let s = make_tiles(64, 64, |_| SamplingFactor::R_4_2_0);
    let mut tile = s.tiles[0].clone();
    // Replace the entropy data with all ones: no table has a code for it.
    let sos = tile.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let start = sos + 2 + usize::from(u16::from_be_bytes([tile[sos + 2], tile[sos + 3]]));
    tile.truncate(start);
    for _ in 0..64 {
        tile.extend_from_slice(&[0xFF, 0x00]);
    }
    tile.extend_from_slice(&[0xFF, 0xD9]);
    let src = TiledJpeg {
        width: 64,
        height: 64,
        tile_width: 64,
        tile_height: 64,
        tiles: vec![Tile {
            compress_type: 2,
            compress_subtype: 0x0101_2200,
            tables: Some(&s.tables),
            data: &tile,
        }],
    };
    assert!(join(&src, None).unwrap_err().reason.contains("16 bits"));
}

#[test]
fn refuses_oversubscribed_huffman_table() {
    let mut counts = [0u8; 16];
    counts[0] = 3; // three 1-bit codes
    assert!(HuffDecoder::new(&counts, &[1, 2, 3]).is_err());
    assert!(HuffDecoder::new(&counts, &[1, 2]).is_err());
}

#[test]
fn mutated_input_never_panics() {
    let s = make_tiles(128, 64, |_| SamplingFactor::R_4_2_0);
    let mut rng = Lcg(99);
    for _ in 0..3000 {
        let mut tables = s.tables.clone();
        let mut tiles = s.tiles.clone();
        for _ in 0..1 + rng.below(4) {
            let target: &mut Vec<u8> = match rng.below(3) {
                0 => &mut tables,
                _ => {
                    let i = rng.below(tiles.len() as u32) as usize;
                    &mut tiles[i]
                }
            };
            if target.is_empty() {
                continue;
            }
            let at = rng.below(target.len() as u32) as usize;
            match rng.below(4) {
                0 => target.truncate(at),
                _ => target[at] = rng.next() as u8,
            }
        }
        let mutated = Synthetic {
            width: s.width,
            height: s.height,
            tables,
            tiles,
        };
        if let Ok(jpeg) = join(&source(&mutated), None) {
            // Whatever was accepted must decode back with our decoder.
            decode_jpeg(&jpeg).unwrap();
        }
    }
}
