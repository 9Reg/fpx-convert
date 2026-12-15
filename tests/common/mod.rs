//! Synthetic FlashPix files for the integration tests: tiles are encoded
//! with the `jpeg-encoder` crate (already a dependency), split the way
//! FlashPix stores them, and packed into a CFBF container with the `cfb`
//! crate. Pixels are compared with `jpeg-decoder`, which shares no code
//! with the crate's own join decoder.

// Each test binary uses a different part of this module.
#![allow(dead_code)]

use std::io::{Cursor, Write};

use jpeg_encoder::{ColorType, Encoder, SamplingFactor};

/// Small deterministic generator (no `rand` dependency).
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as u32) % n
    }
}

/// Pixel at global (x, y): gradients plus some texture, so blocks have
/// both DC and AC content.
fn pixel(x: usize, y: usize, rng: &mut Lcg) -> [u8; 3] {
    let n = rng.below(24) as usize;
    [
        ((x * 3 + y + n) % 256) as u8,
        ((x + y * 2 + ((x / 7) % 3) * 40) % 256) as u8,
        ((255 - x.min(255)) / 2 + (y % 50) + n) as u8,
    ]
}

/// How to make a synthetic tile set.
#[derive(Clone)]
pub struct Spec {
    pub width: u32,
    pub height: u32,
    pub tile: u32,
    pub gray: bool,
    pub sampling: SamplingFactor,
    pub restart: Option<u16>,
    /// Tiles carry their own tables (FlashPix tables index 0) instead of
    /// sharing one blob.
    pub own_tables: bool,
    /// JPEG quality of tile `n`.
    pub quality: fn(usize) -> u8,
    pub progressive: bool,
}

impl Spec {
    pub fn new(width: u32, height: u32) -> Self {
        Spec {
            width,
            height,
            tile: 64,
            gray: false,
            sampling: SamplingFactor::R_4_2_0,
            restart: None,
            own_tables: false,
            quality: |_| 90,
            progressive: false,
        }
    }
}

/// A synthetic FlashPix tile set, before it is packed into a file.
pub struct Synthetic {
    pub width: u32,
    pub height: u32,
    pub tile: u32,
    /// The shared `SOI DQT DHT EOI` blob, if the tiles share one.
    pub tables: Option<Vec<u8>>,
    pub tiles: Vec<Vec<u8>>,
    /// FlashPix `compressionSubtype` of every tile.
    pub subtype: u32,
    /// FlashPix `compressionType` of every tile (2 = JPEG).
    pub compression: u32,
}

/// The segments of a JPEG up to its first `SOS`: (marker, whole segment).
fn segments(jpeg: &[u8]) -> (Vec<(u8, &[u8])>, usize) {
    let mut out = Vec::new();
    let mut pos = 2;
    loop {
        assert_eq!(jpeg[pos], 0xFF);
        let marker = jpeg[pos + 1];
        if marker == 0xDA {
            return (out, pos);
        }
        let len = usize::from(u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]));
        out.push((marker, &jpeg[pos..pos + 2 + len]));
        pos += 2 + len;
    }
}

/// Splits a whole JPEG into (tables-only blob, tables-free stream), APPn
/// dropped.
pub fn split_jpeg(jpeg: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (segs, sos) = segments(jpeg);
    let mut tables = vec![0xFF, 0xD8];
    let mut stream = vec![0xFF, 0xD8];
    for (marker, seg) in segs {
        match marker {
            0xDB | 0xC4 => tables.extend_from_slice(seg),
            0xE0..=0xEF => {}
            _ => stream.extend_from_slice(seg),
        }
    }
    stream.extend_from_slice(&jpeg[sos..]);
    tables.extend_from_slice(&[0xFF, 0xD9]);
    (tables, stream)
}

/// A whole JPEG with its APPn segments dropped (a self-contained tile).
pub fn strip_app(jpeg: &[u8]) -> Vec<u8> {
    let (segs, sos) = segments(jpeg);
    let mut out = vec![0xFF, 0xD8];
    for (marker, seg) in segs {
        if !(0xE0..=0xEF).contains(&marker) {
            out.extend_from_slice(seg);
        }
    }
    out.extend_from_slice(&jpeg[sos..]);
    out
}

/// Encodes one `w × h` image (pixels from `pixel` at offset x0, y0).
pub fn encode_jpeg(spec: &Spec, w: u16, h: u16, x0: usize, y0: usize, quality: u8) -> Vec<u8> {
    let mut rng = Lcg(42 + (x0 * 7 + y0) as u64);
    let channels = if spec.gray { 1 } else { 3 };
    let mut data = Vec::with_capacity(usize::from(w) * usize::from(h) * channels);
    for y in 0..usize::from(h) {
        for x in 0..usize::from(w) {
            let p = pixel(x0 + x, y0 + y, &mut rng);
            if spec.gray {
                data.push(p[0]);
            } else {
                data.extend_from_slice(&p);
            }
        }
    }
    let mut jpeg = Vec::new();
    let mut encoder = Encoder::new(&mut jpeg, quality);
    encoder.set_sampling_factor(spec.sampling);
    if let Some(interval) = spec.restart {
        encoder.set_restart_interval(interval);
    }
    encoder.set_progressive(spec.progressive);
    let colour = if spec.gray {
        ColorType::Luma
    } else {
        ColorType::Rgb
    };
    encoder.encode(&data, w, h, colour).unwrap();
    jpeg
}

pub fn make(spec: &Spec) -> Synthetic {
    let tile = spec.tile as usize;
    let tiles_x = (spec.width as usize).div_ceil(tile);
    let tiles_y = (spec.height as usize).div_ceil(tile);
    let mut tables = None;
    let mut tiles = Vec::new();
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let n = ty * tiles_x + tx;
            let side = spec.tile as u16;
            let jpeg = encode_jpeg(spec, side, side, tx * tile, ty * tile, (spec.quality)(n));
            if spec.own_tables {
                tiles.push(strip_app(&jpeg));
            } else {
                let (t, stream) = split_jpeg(&jpeg);
                tables.get_or_insert(t);
                tiles.push(stream);
            }
        }
    }
    let index: u32 = if spec.own_tables { 0 } else { 1 };
    Synthetic {
        width: spec.width,
        height: spec.height,
        tile: spec.tile,
        tables,
        tiles,
        // Tables index, colour conversion 1 (YCbCr), subsampling, interleave 0.
        subtype: (index << 24) | (1 << 16) | (0x22 << 8),
        compression: 2,
    }
}

/// Position of the first `marker` segment in `stream`, before `SOS`.
pub fn find_segment(stream: &[u8], marker: u8) -> Option<usize> {
    let mut pos = 2;
    while pos + 4 <= stream.len() && stream[pos] == 0xFF {
        if stream[pos + 1] == marker {
            return Some(pos);
        }
        if stream[pos + 1] == 0xDA {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([stream[pos + 2], stream[pos + 3]]));
        pos += 2 + len;
    }
    None
}

/// Sets the component ids in a tile's `SOF0` and `SOS`.
pub fn set_component_ids(stream: &mut [u8], ids: &[u8]) {
    let sof = find_segment(stream, 0xC0).expect("SOF0");
    for (i, &id) in ids.iter().enumerate() {
        stream[sof + 10 + 3 * i] = id;
    }
    let sos = find_segment(stream, 0xDA).expect("SOS");
    for (i, &id) in ids.iter().enumerate() {
        stream[sos + 5 + 2 * i] = id;
    }
}

/// Inserts a segment right after `SOI`.
pub fn insert_segment(stream: &mut Vec<u8>, marker: u8, body: &[u8]) {
    let mut seg = vec![0xFF, marker];
    seg.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    seg.extend_from_slice(body);
    stream.splice(2..2, seg);
}

/// Rewrites every 8-bit `DQT` table in a tables blob as a 16-bit one
/// (same values).
pub fn widen_dqt(blob: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    let mut pos = 2;
    while blob[pos + 1] != 0xD9 {
        let len = usize::from(u16::from_be_bytes([blob[pos + 2], blob[pos + 3]]));
        let seg = &blob[pos..pos + 2 + len];
        if seg[1] == 0xDB {
            let mut body = Vec::new();
            let mut b = &seg[4..];
            while !b.is_empty() {
                assert_eq!(b[0] >> 4, 0);
                body.push(0x10 | b[0]);
                for &v in &b[1..65] {
                    body.extend_from_slice(&u16::from(v).to_be_bytes());
                }
                b = &b[65..];
            }
            out.extend_from_slice(&[0xFF, 0xDB]);
            out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(&body);
        } else {
            out.extend_from_slice(seg);
        }
        pos += 2 + len;
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

// ---------------------------------------------------------------------------
// Packing into a FlashPix (CFBF) file
// ---------------------------------------------------------------------------

/// An OLE property set with VT_BLOB properties, in the layout
/// `src/propset.rs` reads.
fn property_set(blobs: &[(u32, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&0xFFFEu16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&[0u8; 16]);
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&[0u8; 16]);
    buf.extend_from_slice(&48u32.to_le_bytes());
    let table_len = blobs.len() as u32 * 8;
    let mut offset = 8 + table_len;
    let mut table = Vec::new();
    let mut values = Vec::new();
    for (id, blob) in blobs {
        table.extend_from_slice(&id.to_le_bytes());
        table.extend_from_slice(&offset.to_le_bytes());
        let mut v = Vec::new();
        v.extend_from_slice(&65u32.to_le_bytes()); // VT_BLOB
        v.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        v.extend_from_slice(blob);
        while v.len() % 4 != 0 {
            v.push(0);
        }
        offset += v.len() as u32;
        values.extend_from_slice(&v);
    }
    buf.extend_from_slice(&offset.to_le_bytes());
    buf.extend_from_slice(&(blobs.len() as u32).to_le_bytes());
    buf.extend_from_slice(&table);
    buf.extend_from_slice(&values);
    buf
}

/// Header fields that a test may set to values the tiles do not match.
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub tile: u32,
    pub tile_count: Option<u32>,
}

/// Packs `s` into a FlashPix file with one resolution.
pub fn fpx(s: &Synthetic) -> Vec<u8> {
    fpx_with(
        s,
        &Header {
            width: s.width,
            height: s.height,
            tile: s.tile,
            tile_count: None,
        },
    )
}

pub fn fpx_with(s: &Synthetic, h: &Header) -> Vec<u8> {
    fpx_in(s, h, "/Data Object Store 000001")
}

/// As [`fpx_with`], the object's storage named `root` (a path from `/`).
pub fn fpx_in(s: &Synthetic, h: &Header, root: &str) -> Vec<u8> {
    let mut data = vec![0u8; 28];
    let mut entries = Vec::new();
    for tile in &s.tiles {
        entries.push((data.len() - 28, tile.len()));
        data.extend_from_slice(tile);
    }
    let mut header = vec![0u8; 28];
    let count = h.tile_count.unwrap_or(s.tiles.len() as u32);
    for v in [36, h.width, h.height, count, h.tile, h.tile, 3, 36, 16] {
        header.extend_from_slice(&v.to_le_bytes());
    }
    for (offset, size) in entries {
        for v in [offset as u32, size as u32, s.compression, s.subtype] {
            header.extend_from_slice(&v.to_le_bytes());
        }
    }
    let blobs: Vec<(u32, &[u8])> = s
        .tables
        .iter()
        .map(|t| (0x0301_0001, t.as_slice()))
        .collect();

    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    cf.create_storage(root).unwrap();
    cf.create_stream(format!("{root}/\u{5}Image Contents"))
        .unwrap()
        .write_all(&property_set(&blobs))
        .unwrap();
    cf.create_storage(format!("{root}/Resolution 0000"))
        .unwrap();
    cf.create_stream(format!("{root}/Resolution 0000/Subimage 0000 Header"))
        .unwrap()
        .write_all(&header)
        .unwrap();
    cf.create_stream(format!("{root}/Resolution 0000/Subimage 0000 Data"))
        .unwrap()
        .write_all(&data)
        .unwrap();
    cf.into_inner().into_inner()
}

// ---------------------------------------------------------------------------
// Decoding with jpeg-decoder (independent of the crate's join decoder)
// ---------------------------------------------------------------------------

/// Pixels (RGB24 or L8), width, height, channels.
pub fn decode(jpeg: &[u8]) -> (Vec<u8>, usize, usize, usize) {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(jpeg));
    let pixels = decoder.decode().expect("jpeg-decoder reads the JPEG");
    let info = decoder.info().unwrap();
    let channels = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => 3,
        jpeg_decoder::PixelFormat::L8 => 1,
        other => panic!("unexpected pixel format {other:?}"),
    };
    (
        pixels,
        usize::from(info.width),
        usize::from(info.height),
        channels,
    )
}

/// Each tile decoded on its own (shared tables spliced in), cropped and
/// placed: what the image looks like before any join.
pub fn tile_by_tile(s: &Synthetic) -> (Vec<u8>, usize) {
    let (w, h, t) = (s.width as usize, s.height as usize, s.tile as usize);
    let tiles_x = w.div_ceil(t);
    let mut full = Vec::new();
    let mut channels = 0;
    for (i, tile) in s.tiles.iter().enumerate() {
        let jpeg = match &s.tables {
            Some(tables) => {
                let mut spliced = vec![0xFF, 0xD8];
                spliced.extend_from_slice(&tables[2..tables.len() - 2]);
                spliced.extend_from_slice(&tile[2..]);
                spliced
            }
            None => tile.clone(),
        };
        let (pixels, tw, _, c) = decode(&jpeg);
        if full.is_empty() {
            channels = c;
            full = vec![0u8; w * h * c];
        }
        let (x0, y0) = ((i % tiles_x) * t, (i / tiles_x) * t);
        for y in 0..t.min(h - y0) {
            for x in 0..t.min(w - x0) {
                let d = ((y0 + y) * w + x0 + x) * c;
                let src = (y * tw + x) * c;
                full[d..d + c].copy_from_slice(&pixels[src..src + c]);
            }
        }
    }
    (full, channels)
}

/// Largest difference between `a` and `b`, over every pixel (`margin` 0)
/// or only over pixels at least `margin` px away from every tile edge and
/// image edge (where chroma upsampling sees different neighbours in a
/// tile than in the whole image).
pub fn max_diff(
    a: &[u8],
    b: &[u8],
    w: usize,
    h: usize,
    c: usize,
    tile: usize,
    margin: usize,
) -> u8 {
    assert_eq!(a.len(), w * h * c);
    assert_eq!(b.len(), w * h * c);
    let near = |v: usize, size: usize| {
        margin > 0 && (v % tile < margin || v % tile >= tile - margin || v + margin >= size)
    };
    let mut max = 0;
    for y in 0..h {
        for x in 0..w {
            if near(x, w) || near(y, h) {
                continue;
            }
            for k in 0..c {
                let i = (y * w + x) * c + k;
                max = max.max(a[i].abs_diff(b[i]));
            }
        }
    }
    max
}

/// `fpx` with an `Image Info` property set added to the object: the camera
/// model (VT_LPWSTR, property 0x24000001) and the capture date (VT_FILETIME,
/// property 0x25000000) as given.
pub fn with_image_info(fpx: &[u8], model: Option<&str>, filetime: Option<u64>) -> Vec<u8> {
    let mut props: Vec<(u32, Vec<u8>)> = Vec::new();
    if let Some(model) = model {
        let mut units: Vec<u16> = model.encode_utf16().collect();
        units.push(0);
        let mut v = 31u32.to_le_bytes().to_vec();
        v.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for u in units {
            v.extend_from_slice(&u.to_le_bytes());
        }
        while !v.len().is_multiple_of(4) {
            v.push(0);
        }
        props.push((0x2400_0001, v));
    }
    if let Some(ticks) = filetime {
        let mut v = 64u32.to_le_bytes().to_vec();
        v.extend_from_slice(&(ticks as u32).to_le_bytes());
        v.extend_from_slice(&((ticks >> 32) as u32).to_le_bytes());
        props.push((0x2500_0000, v));
    }
    let mut buf = Vec::new();
    buf.extend_from_slice(&0xFFFEu16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&[0u8; 16]);
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&[0u8; 16]);
    buf.extend_from_slice(&48u32.to_le_bytes());
    let mut offset = 8 + props.len() as u32 * 8;
    let mut table = Vec::new();
    let mut values = Vec::new();
    for (id, value) in &props {
        table.extend_from_slice(&id.to_le_bytes());
        table.extend_from_slice(&offset.to_le_bytes());
        offset += value.len() as u32;
        values.extend_from_slice(value);
    }
    buf.extend_from_slice(&offset.to_le_bytes());
    buf.extend_from_slice(&(props.len() as u32).to_le_bytes());
    buf.extend_from_slice(&table);
    buf.extend_from_slice(&values);

    let mut cf = cfb::CompoundFile::open(Cursor::new(fpx.to_vec())).unwrap();
    cf.create_stream("/Data Object Store 000001/\u{5}Image Info")
        .unwrap()
        .write_all(&buf)
        .unwrap();
    cf.into_inner().into_inner()
}

/// The capture date `1997:12:25 15:29:39` as a FILETIME.
pub const FILETIME_1997: u64 = 0x01BD_1149_E9DB_7380;
