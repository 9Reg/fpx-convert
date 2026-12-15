//! Joins a FlashPix resolution's JPEG tiles into one baseline JPEG
//! **without re-compressing** (spec 0001, "Lossless JPEG (tile join)";
//! the probe that showed it possible is `probes/tile-join/README.md`).
//!
//! A JPEG stores each 8 × 8 block of pixels as 64 quantised DCT
//! coefficients, then squeezes those numbers with Huffman coding. Only the
//! quantisation loses information; the Huffman step is lossless. So this
//! module undoes the Huffman coding of every tile back to its coefficients
//! (`decode_tiles`), lays the blocks out in one image-wide grid, and
//! Huffman-codes that grid again as one JPEG (`encode`). The coefficients —
//! the camera's own numbers — never change.
//!
//! Every byte read here is hostile input: every length and offset is
//! checked, the coefficient grid is sized from a capped image size before
//! it is allocated, and bad Huffman data is an error, never a panic or an
//! endless loop. Anything this module cannot join exactly is refused with
//! a [`JoinError`] saying why; the caller decides whether to fall back.
//!
//! References: ITU-T T.81 (the JPEG standard) Annex B (markers), Annex C
//! (Huffman table generation), Annex F.1.2/F.2.2 (baseline coding and
//! decoding), Annex K.2 (optimal Huffman tables).

use std::fmt;

/// One 8 × 8 block's quantised DCT coefficients, in the zig-zag order the
/// entropy-coded data carries them (index 0 is the DC coefficient).
pub type Block = [i16; 64];

/// Largest image (width × height, in pixels) this module will allocate a
/// coefficient grid for. FlashPix cameras shot 1–2 megapixels; this leaves
/// room for large scans while capping memory on a NAS.
pub const MAX_PIXELS: u64 = 1 << 26;

/// Component id sets that readers take as a colour space other than
/// YCbCr whatever the JFIF header says: `'R','G','B'`, `'r','g','b'`
/// (big-gamut RGB) and `1, 34, 35` (big-gamut YCC), as libjpeg and
/// `jpeg-decoder` read them.
const NOT_YCBCR_IDS: [[u8; 3]; 3] = [[82, 71, 66], [114, 103, 98], [1, 34, 35]];

/// FlashPix tile compression type for JPEG.
const COMPRESS_TYPE_JPEG: u32 = 2;

/// Why tiles cannot be joined losslessly. The text completes the sentence
/// "cannot join losslessly: …"; the kind tells a file the join cannot
/// carry from a damaged one (spec 0001, "Refusal codes").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinError {
    pub kind: JoinErrorKind,
    pub reason: String,
}

/// What kind of refusal a [`JoinError`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinErrorKind {
    /// Valid JPEG tiles the join cannot carry without loss (progressive,
    /// 12-bit, an Adobe colour transform, tiles that differ, …).
    NotJoinable,
    /// The tile data is damaged: a bad marker or length, entropy data cut
    /// short, an invalid Huffman code, a tile at odds with the header.
    Corrupt,
    /// A tile is not JPEG-compressed.
    UnsupportedCompression,
    /// The image is past JPEG's size or this converter's pixel cap.
    TooLarge,
    /// A check the join's own code should never fail (a bug).
    Internal,
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for JoinError {}

type JoinResult<T> = Result<T, JoinError>;

fn fail<T>(kind: JoinErrorKind, reason: impl Into<String>) -> JoinResult<T> {
    Err(JoinError {
        kind,
        reason: reason.into(),
    })
}

fn refuse<T>(reason: impl Into<String>) -> JoinResult<T> {
    fail(JoinErrorKind::NotJoinable, reason)
}

fn corrupt<T>(reason: impl Into<String>) -> JoinResult<T> {
    fail(JoinErrorKind::Corrupt, reason)
}

fn unsupported_compression<T>(reason: impl Into<String>) -> JoinResult<T> {
    fail(JoinErrorKind::UnsupportedCompression, reason)
}

fn too_large<T>(reason: impl Into<String>) -> JoinResult<T> {
    fail(JoinErrorKind::TooLarge, reason)
}

fn internal<T>(reason: impl Into<String>) -> JoinResult<T> {
    fail(JoinErrorKind::Internal, reason)
}

/// One FlashPix tile as stored: its FlashPix compression fields, the
/// shared tables blob it refers to (if any), and its own JPEG stream.
#[derive(Debug, Clone, Copy)]
pub struct Tile<'a> {
    pub compress_type: u32,
    pub compress_subtype: u32,
    /// The shared `SOI DQT.. DHT.. EOI` blob, or `None` for a tile that
    /// carries its own tables.
    pub tables: Option<&'a [u8]>,
    /// The tile's JPEG stream (`SOI … SOF0 SOS <data> EOI`).
    pub data: &'a [u8],
}

/// A resolution's tiles in raster order, with the sizes from its header.
#[derive(Debug, Clone)]
pub struct TiledJpeg<'a> {
    pub width: u32,
    pub height: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub tiles: Vec<Tile<'a>>,
}

/// One JPEG frame component: id, sampling factors, quantisation table id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Component {
    pub id: u8,
    pub h: u8,
    pub v: u8,
    pub tq: u8,
}

/// A component's blocks over the whole image, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentCoefficients {
    pub component: Component,
    pub blocks_wide: usize,
    pub blocks_high: usize,
    pub blocks: Vec<Block>,
}

/// A whole image as quantised coefficients, plus the `DQT` segments (raw
/// bytes, markers included) that the coefficients were quantised with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoefficientImage {
    pub width: u16,
    pub height: u16,
    pub components: Vec<ComponentCoefficients>,
    pub dqt: Vec<u8>,
}

/// Joins the tiles into one JPEG. `exif` is the raw TIFF payload
/// `exif.rs` builds; it is written as an `APP1 Exif` segment.
pub fn join(source: &TiledJpeg<'_>, exif: Option<&[u8]>) -> JoinResult<Vec<u8>> {
    join_counting(source, exif, &mut 0)
}

/// [`join`], adding each tile decoded to `decoded`.
pub fn join_counting(
    source: &TiledJpeg<'_>,
    exif: Option<&[u8]>,
    decoded: &mut usize,
) -> JoinResult<Vec<u8>> {
    let image = decode_tiles_counting(source, decoded)?;
    encode(&image, exif)
}

// ---------------------------------------------------------------------------
// Reading: markers and tables
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct QuantTable {
    precision: u8,
    values: [u16; 64],
}

/// A Huffman table ready for decoding (T.81 Annex C and F.2.2.3).
#[derive(Debug, Clone)]
struct HuffDecoder {
    /// Largest code of each length (index 1..=16), -1 when there is none.
    maxcode: [i32; 17],
    /// Smallest code of each length.
    mincode: [i32; 17],
    /// Index into `values` of the first symbol of each length.
    valptr: [i32; 17],
    values: Vec<u8>,
}

impl HuffDecoder {
    fn new(counts: &[u8; 16], values: &[u8]) -> JoinResult<Self> {
        let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
        if total > 256 || total != values.len() {
            return corrupt("a Huffman table's code counts do not match its values");
        }
        let mut maxcode = [-1i32; 17];
        let mut mincode = [0i32; 17];
        let mut valptr = [0i32; 17];
        let mut code: i32 = 0;
        let mut k: i32 = 0;
        for len in 1..=16usize {
            let n = i32::from(counts[len - 1]);
            if n > 0 {
                valptr[len] = k;
                mincode[len] = code;
                code += n;
                k += n;
                maxcode[len] = code - 1;
                if code > (1 << len) {
                    return corrupt("a Huffman table has more codes than its lengths allow");
                }
            }
            code <<= 1;
        }
        Ok(HuffDecoder {
            maxcode,
            mincode,
            valptr,
            values: values.to_vec(),
        })
    }

    /// Reads one code, at most 16 bits; a longer one is an error.
    fn decode(&self, reader: &mut BitReader<'_>) -> JoinResult<u8> {
        let mut code = reader.bit()? as i32;
        for len in 1..=16usize {
            if code <= self.maxcode[len] {
                let index = self.valptr[len] + code - self.mincode[len];
                return match usize::try_from(index)
                    .ok()
                    .and_then(|i| self.values.get(i).copied())
                {
                    Some(value) => Ok(value),
                    None => corrupt("invalid Huffman code in entropy data"),
                };
            }
            if len < 16 {
                code = (code << 1) | reader.bit()? as i32;
            }
        }
        corrupt("a Huffman code in the entropy data is longer than 16 bits")
    }
}

/// The tables in force while reading a stream; tiles start from the shared
/// blob's and may add their own.
#[derive(Debug, Clone, Default)]
struct Tables {
    quant: [Option<QuantTable>; 4],
    /// Every `DQT` segment seen, byte for byte, marker and length included.
    dqt: Vec<u8>,
    /// Whether any `DQT` seen defined a 16-bit table (baseline forbids it).
    dqt_16bit: bool,
    dc: [Option<HuffDecoder>; 4],
    ac: [Option<HuffDecoder>; 4],
    restart_interval: u16,
}

#[derive(Debug, Clone)]
struct Frame {
    width: u16,
    height: u16,
    components: Vec<Component>,
}

/// Per component (in frame order): DC and AC Huffman table ids.
#[derive(Debug, Clone)]
struct Scan {
    selectors: Vec<(usize, usize)>,
}

fn u16be(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// Reads marker segments from `data` (which must start with `SOI`),
/// updating `tables`. With `want_frame`, reads up to and including `SOS`
/// and returns the frame, the scan and the entropy-coded data after it;
/// without, reads a tables-only stream up to `EOI` and returns `None`.
fn read_segments<'a>(
    data: &'a [u8],
    tables: &mut Tables,
    what: &str,
    want_frame: bool,
) -> JoinResult<Option<(Frame, Scan, &'a [u8])>> {
    if data.get(..2) != Some(&[0xFF, 0xD8][..]) {
        return corrupt(format!("{what} does not start with a JPEG SOI marker"));
    }
    let mut pos = 2usize;
    let mut frame: Option<Frame> = None;
    loop {
        if data.get(pos) != Some(&0xFF) {
            return corrupt(format!("{what}: expected a JPEG marker at byte {pos}"));
        }
        while data.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let Some(&marker) = data.get(pos) else {
            return corrupt(format!("{what} ends inside a marker"));
        };
        pos += 1;
        match marker {
            0xD9 if want_frame => return corrupt(format!("{what} ends before its scan")),
            0xD9 => return Ok(None),
            0x00 | 0x01 | 0xD0..=0xD8 => {
                return corrupt(format!("{what}: unexpected marker 0xFF{marker:02X}"));
            }
            _ => {}
        }
        let Some(len) = u16be(data, pos) else {
            return corrupt(format!("{what} ends inside a marker length"));
        };
        let len = usize::from(len);
        if len < 2 {
            return corrupt(format!("{what}: marker 0xFF{marker:02X} has length {len}"));
        }
        let end = pos + len;
        let Some(body) = data.get(pos + 2..end) else {
            return corrupt(format!(
                "{what}: marker 0xFF{marker:02X} runs past the end of the data"
            ));
        };
        pos = end;
        match marker {
            0xDB => {
                parse_dqt(body, tables, what)?;
                tables.dqt.extend_from_slice(&data[end - len - 2..end]);
            }
            0xC4 => parse_dht(body, tables, what)?,
            0xDD => {
                if body.len() != 2 {
                    return corrupt(format!("{what}: DRI segment has the wrong length"));
                }
                tables.restart_interval = u16::from_be_bytes([body[0], body[1]]);
            }
            0xC0 if want_frame => {
                if frame.is_some() {
                    return corrupt(format!("{what} has two frame headers"));
                }
                frame = Some(parse_sof(body, what)?);
            }
            0xC0..=0xCF if marker != 0xC4 && marker != 0xC8 && marker != 0xCC => {
                if want_frame {
                    return refuse(format!(
                        "{what} is not baseline JPEG (SOF{})",
                        marker - 0xC0
                    ));
                }
                return corrupt(format!("{what}: unexpected frame header"));
            }
            0xDA if want_frame => {
                let Some(frame) = frame else {
                    return corrupt(format!("{what}: scan before frame header"));
                };
                let scan = parse_sos(body, &frame, what)?;
                return Ok(Some((frame, scan, &data[pos..])));
            }
            0xEE => {
                return refuse(format!(
                    "{what} has an Adobe APP14 segment (colour transform not carried over)"
                ));
            }
            0xE0..=0xEF | 0xFE => {} // other APPn and comments: skipped
            _ => return corrupt(format!("{what}: unexpected marker 0xFF{marker:02X}")),
        }
    }
}

fn parse_dqt(mut body: &[u8], tables: &mut Tables, what: &str) -> JoinResult<()> {
    while let Some((&pq_tq, rest)) = body.split_first() {
        let precision = pq_tq >> 4;
        let id = usize::from(pq_tq & 0x0F);
        if precision > 1 || id > 3 {
            return corrupt(format!("{what}: invalid quantisation table header"));
        }
        let size = if precision == 0 { 64 } else { 128 };
        let Some(raw) = rest.get(..size) else {
            return corrupt(format!("{what}: quantisation table cut short"));
        };
        let mut values = [0u16; 64];
        for (i, v) in values.iter_mut().enumerate() {
            *v = if precision == 0 {
                u16::from(raw[i])
            } else {
                u16::from_be_bytes([raw[2 * i], raw[2 * i + 1]])
            };
        }
        tables.dqt_16bit |= precision != 0;
        tables.quant[id] = Some(QuantTable { precision, values });
        body = &rest[size..];
    }
    Ok(())
}

fn parse_dht(mut body: &[u8], tables: &mut Tables, what: &str) -> JoinResult<()> {
    while let Some((&tc_th, rest)) = body.split_first() {
        let class = tc_th >> 4;
        let id = usize::from(tc_th & 0x0F);
        if class > 1 || id > 3 {
            return corrupt(format!("{what}: invalid Huffman table header"));
        }
        let Some(counts) = rest.get(..16) else {
            return corrupt(format!("{what}: Huffman table cut short"));
        };
        let mut count_array = [0u8; 16];
        count_array.copy_from_slice(counts);
        let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
        let Some(values) = rest.get(16..16 + total) else {
            return corrupt(format!("{what}: Huffman table cut short"));
        };
        let decoder = HuffDecoder::new(&count_array, values)?;
        if class == 0 {
            tables.dc[id] = Some(decoder);
        } else {
            tables.ac[id] = Some(decoder);
        }
        body = &rest[16 + total..];
    }
    Ok(())
}

fn parse_sof(body: &[u8], what: &str) -> JoinResult<Frame> {
    if body.len() < 6 {
        return corrupt(format!("{what}: frame header cut short"));
    }
    if body[0] != 8 {
        return refuse(format!("{what}: {}-bit samples, not 8", body[0]));
    }
    let height = u16::from_be_bytes([body[1], body[2]]);
    let width = u16::from_be_bytes([body[3], body[4]]);
    let count = usize::from(body[5]);
    if width == 0 || height == 0 {
        return corrupt(format!("{what}: frame has zero width or height"));
    }
    if count != 1 && count != 3 {
        return refuse(format!("{what}: {count} components (only 1 or 3 joined)"));
    }
    if body.len() != 6 + 3 * count {
        return corrupt(format!("{what}: frame header has the wrong length"));
    }
    let mut components = Vec::with_capacity(count);
    for i in 0..count {
        let c = &body[6 + 3 * i..9 + 3 * i];
        let component = Component {
            id: c[0],
            h: c[1] >> 4,
            v: c[1] & 0x0F,
            tq: c[2],
        };
        if !(1..=4).contains(&component.h) || !(1..=4).contains(&component.v) {
            return corrupt(format!("{what}: invalid sampling factors"));
        }
        if component.tq > 3 {
            return corrupt(format!("{what}: invalid quantisation table id"));
        }
        if components.iter().any(|o: &Component| o.id == component.id) {
            return corrupt(format!("{what}: two components share an id"));
        }
        components.push(component);
    }
    if count == 1 && (components[0].h != 1 || components[0].v != 1) {
        return refuse(format!(
            "{what}: single component with sampling other than 1x1"
        ));
    }
    let blocks_per_mcu: u32 = components
        .iter()
        .map(|c| u32::from(c.h) * u32::from(c.v))
        .sum();
    if blocks_per_mcu > 10 {
        return corrupt(format!("{what}: more than 10 blocks per MCU"));
    }
    Ok(Frame {
        width,
        height,
        components,
    })
}

fn parse_sos(body: &[u8], frame: &Frame, what: &str) -> JoinResult<Scan> {
    let count = usize::from(*body.first().unwrap_or(&0));
    if count != frame.components.len() || body.len() != 1 + 2 * count + 3 {
        return refuse(format!(
            "{what}: the scan is not one interleaved scan of every component"
        ));
    }
    let mut selectors = Vec::with_capacity(count);
    for (i, component) in frame.components.iter().enumerate() {
        let id = body[1 + 2 * i];
        let td_ta = body[2 + 2 * i];
        if id != component.id {
            return corrupt(format!("{what}: scan components are not in frame order"));
        }
        let (td, ta) = (usize::from(td_ta >> 4), usize::from(td_ta & 0x0F));
        if td > 3 || ta > 3 {
            return corrupt(format!("{what}: invalid Huffman table id in scan"));
        }
        selectors.push((td, ta));
    }
    let tail = &body[1 + 2 * count..];
    if tail != [0, 63, 0] {
        return refuse(format!("{what}: scan is not a baseline full-spectrum scan"));
    }
    Ok(Scan { selectors })
}

// ---------------------------------------------------------------------------
// Reading: entropy-coded data
// ---------------------------------------------------------------------------

/// Reads entropy-coded bits one at a time, removing the `0x00` stuffed
/// after every `0xFF` data byte. A marker or the end of the data where a
/// bit was needed is an error ("ended early").
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    byte: u8,
    bits_left: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            byte: 0,
            bits_left: 0,
        }
    }

    fn bit(&mut self) -> JoinResult<u32> {
        if self.bits_left == 0 {
            let Some(&b) = self.data.get(self.pos) else {
                return corrupt("entropy-coded data ended early");
            };
            if b == 0xFF {
                if self.data.get(self.pos + 1) != Some(&0x00) {
                    return corrupt("entropy-coded data ended early (marker inside a block)");
                }
                self.pos += 2;
            } else {
                self.pos += 1;
            }
            self.byte = b;
            self.bits_left = 8;
        }
        self.bits_left -= 1;
        Ok(u32::from(self.byte >> self.bits_left) & 1)
    }

    /// Reads `size` bits (≤ 16) and sign-extends them (T.81 F.2.2.1).
    fn receive_extend(&mut self, size: u8) -> JoinResult<i32> {
        if size == 0 {
            return Ok(0);
        }
        let mut v: i32 = 0;
        for _ in 0..size {
            v = (v << 1) | self.bit()? as i32;
        }
        if v < 1 << (size - 1) {
            v += 1 - (1 << size);
        }
        Ok(v)
    }

    /// Skips to the next byte and expects restart marker `RSTn`.
    fn restart(&mut self, n: u8) -> JoinResult<()> {
        self.bits_left = 0;
        let mut pos = self.pos;
        if self.data.get(pos) != Some(&0xFF) {
            return corrupt("expected a restart marker in entropy-coded data");
        }
        while self.data.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        if self.data.get(pos) != Some(&(0xD0 + n)) {
            return corrupt("restart marker missing or out of order");
        }
        self.pos = pos + 1;
        Ok(())
    }
}

fn decode_block(
    reader: &mut BitReader<'_>,
    dc: &HuffDecoder,
    ac: &HuffDecoder,
    prediction: &mut i16,
    out: &mut Block,
) -> JoinResult<()> {
    *out = [0; 64];
    let size = dc.decode(reader)?;
    if size > 11 {
        return corrupt("DC difference category above 11 (not baseline)");
    }
    let value = i32::from(*prediction) + reader.receive_extend(size)?;
    let Ok(value) = i16::try_from(value) else {
        return corrupt("DC value out of range");
    };
    *prediction = value;
    out[0] = value;
    let mut k = 1usize;
    while k < 64 {
        let rs = ac.decode(reader)?;
        let (run, size) = (usize::from(rs >> 4), rs & 0x0F);
        if size == 0 {
            if run == 15 {
                k += 16;
                continue;
            }
            break; // end of block
        }
        if size > 10 {
            return corrupt("AC coefficient category above 10 (not baseline)");
        }
        k += run;
        if k > 63 {
            return corrupt("AC coefficients run past the end of a block");
        }
        // size ≤ 10, so the value fits in 11 bits.
        out[k] = reader.receive_extend(size)? as i16;
        k += 1;
    }
    Ok(())
}

/// Largest horizontal and vertical sampling factor.
fn max_sampling(components: &[Component]) -> (usize, usize) {
    let h = components
        .iter()
        .map(|c| usize::from(c.h))
        .max()
        .unwrap_or(1);
    let v = components
        .iter()
        .map(|c| usize::from(c.v))
        .max()
        .unwrap_or(1);
    (h, v)
}

/// Decodes one interleaved scan of `mcus_x × mcus_y` MCUs, handing every
/// block to `place(mcu_x, mcu_y, component, block_x_in_mcu, block_y_in_mcu, block)`.
fn decode_scan(
    entropy: &[u8],
    components: &[Component],
    scan: &Scan,
    tables: &Tables,
    mcus_x: usize,
    mcus_y: usize,
    mut place: impl FnMut(usize, usize, usize, usize, usize, &Block),
) -> JoinResult<()> {
    let mut decoders = Vec::with_capacity(components.len());
    for &(td, ta) in &scan.selectors {
        let (Some(dc), Some(ac)) = (tables.dc[td].as_ref(), tables.ac[ta].as_ref()) else {
            return corrupt("the scan uses a Huffman table that is not defined");
        };
        decoders.push((dc, ac));
    }
    let mut reader = BitReader::new(entropy);
    let mut predictions = vec![0i16; components.len()];
    let mut block: Block = [0; 64];
    let interval = usize::from(tables.restart_interval);
    let mut next_restart = 0u8;
    for n in 0..mcus_x * mcus_y {
        if interval > 0 && n > 0 && n % interval == 0 {
            reader.restart(next_restart)?;
            next_restart = (next_restart + 1) & 7;
            predictions.fill(0);
        }
        let (mx, my) = (n % mcus_x, n / mcus_x);
        for (c, component) in components.iter().enumerate() {
            let (dc, ac) = decoders[c];
            for by in 0..usize::from(component.v) {
                for bx in 0..usize::from(component.h) {
                    decode_block(&mut reader, dc, ac, &mut predictions[c], &mut block)?;
                    place(mx, my, c, bx, by, &block);
                }
            }
        }
    }
    Ok(())
}

/// Allocates an all-zero coefficient grid for a `width × height` image,
/// after checking it against [`MAX_PIXELS`].
fn empty_image(
    width: u32,
    height: u32,
    components: &[Component],
    dqt: Vec<u8>,
) -> JoinResult<(CoefficientImage, usize, usize)> {
    let (Ok(w16), Ok(h16)) = (u16::try_from(width), u16::try_from(height)) else {
        return too_large(format!(
            "image is {width}x{height}, larger than JPEG's 65535x65535"
        ));
    };
    if width == 0 || height == 0 {
        return corrupt("image has zero width or height");
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return too_large(format!(
            "image is {width}x{height}, above the {MAX_PIXELS}-pixel cap"
        ));
    }
    let (hmax, vmax) = max_sampling(components);
    let mcus_x = (width as usize).div_ceil(8 * hmax);
    let mcus_y = (height as usize).div_ceil(8 * vmax);
    let components = components
        .iter()
        .map(|&component| {
            let blocks_wide = mcus_x * usize::from(component.h);
            let blocks_high = mcus_y * usize::from(component.v);
            ComponentCoefficients {
                component,
                blocks_wide,
                blocks_high,
                blocks: vec![[0; 64]; blocks_wide * blocks_high],
            }
        })
        .collect();
    Ok((
        CoefficientImage {
            width: w16,
            height: h16,
            components,
            dqt,
        },
        mcus_x,
        mcus_y,
    ))
}

/// Huffman-decodes every tile to coefficients and places the blocks in one
/// image-wide grid, dropping blocks past the image's MCU-rounded size.
/// Refuses anything not joinable without loss.
pub fn decode_tiles(source: &TiledJpeg<'_>) -> JoinResult<CoefficientImage> {
    decode_tiles_counting(source, &mut 0)
}

/// [`decode_tiles`], adding each tile whose entropy data was decoded to
/// `decoded` (the report's `tiles.decoded`).
fn decode_tiles_counting(
    source: &TiledJpeg<'_>,
    decoded: &mut usize,
) -> JoinResult<CoefficientImage> {
    let (width, height) = (source.width, source.height);
    if width == 0 || height == 0 || source.tile_width == 0 || source.tile_height == 0 {
        return corrupt("zero image or tile size");
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return too_large(format!(
            "image is {width}x{height}, above the {MAX_PIXELS}-pixel cap"
        ));
    }
    let tiles_x = width.div_ceil(source.tile_width) as usize;
    let tiles_y = height.div_ceil(source.tile_height) as usize;
    if source.tiles.len() != tiles_x * tiles_y {
        return corrupt(format!(
            "{} tiles for a grid of {tiles_x} x {tiles_y}",
            source.tiles.len()
        ));
    }

    // Set from the first tile; every later tile must match it.
    let mut reference: Option<(Vec<Component>, Vec<QuantTable>)> = None;
    let mut image: Option<(CoefficientImage, usize, usize)> = None;

    for (index, tile) in source.tiles.iter().enumerate() {
        let what = format!("tile {index}");
        if tile.compress_type != COMPRESS_TYPE_JPEG {
            return unsupported_compression(format!(
                "{what} has compression type {}, not JPEG",
                tile.compress_type
            ));
        }
        let mut tables = Tables::default();
        if let Some(blob) = tile.tables {
            read_segments(blob, &mut tables, "the shared JPEG tables", false)?;
        }
        let Some((frame, scan, entropy)) = read_segments(tile.data, &mut tables, &what, true)?
        else {
            return corrupt(format!("{what} has no scan"));
        };
        if u32::from(frame.width) != source.tile_width
            || u32::from(frame.height) != source.tile_height
        {
            return corrupt(format!(
                "{what} is {}x{}, the header says {}x{}",
                frame.width, frame.height, source.tile_width, source.tile_height
            ));
        }
        if frame.components.len() == 3 {
            let colour = (tile.compress_subtype >> 16) & 0xFF;
            let interleave = tile.compress_subtype & 0xFF;
            if colour != 1 || interleave != 0 {
                return refuse(format!(
                    "{what}: FlashPix colour conversion {colour} / interleave {interleave} (need YCbCr, interleaved)"
                ));
            }
            // The output's JFIF header says YCbCr. Readers take these id
            // sets as another colour space even beside a JFIF header
            // (RGB, big-gamut RGB, big-gamut YCC), so the join would change
            // the colours: not joinable.
            let ids = [
                frame.components[0].id,
                frame.components[1].id,
                frame.components[2].id,
            ];
            if NOT_YCBCR_IDS.contains(&ids) {
                return refuse(format!(
                    "{what}: component ids {ids:?} mark a colour space other than YCbCr"
                ));
            }
        }
        // Baseline JPEG (SOF0) allows only 8-bit quantisation tables
        // (T.81 B.2.4.1), and tile 0's DQT segments are copied as they are.
        if tables.dqt_16bit {
            return refuse(format!("{what} has a 16-bit quantisation table"));
        }
        let mut quant = Vec::with_capacity(frame.components.len());
        for component in &frame.components {
            let Some(q) = tables.quant[usize::from(component.tq)].clone() else {
                return corrupt(format!(
                    "{what} uses quantisation table {} which is not defined",
                    component.tq
                ));
            };
            quant.push(q);
        }

        match &reference {
            None => {
                let (hmax, vmax) = max_sampling(&frame.components);
                if !(source.tile_width as usize).is_multiple_of(8 * hmax)
                    || !(source.tile_height as usize).is_multiple_of(8 * vmax)
                {
                    return refuse(format!(
                        "tile size {}x{} is not a whole number of {}x{} MCUs",
                        source.tile_width,
                        source.tile_height,
                        8 * hmax,
                        8 * vmax
                    ));
                }
                image = Some(empty_image(
                    width,
                    height,
                    &frame.components,
                    tables.dqt.clone(),
                )?);
                reference = Some((frame.components.clone(), quant));
            }
            Some((components, first_quant)) => {
                if *components != frame.components {
                    return refuse(format!(
                        "{what} has different components or sampling from tile 0"
                    ));
                }
                if *first_quant != quant {
                    return refuse(format!(
                        "{what} has different quantisation tables from tile 0"
                    ));
                }
            }
        }

        let Some((image, mcus_x, mcus_y)) = image.as_mut() else {
            return internal("internal: no coefficient grid");
        };
        let (hmax, vmax) = max_sampling(&frame.components);
        let tile_mcus_x = source.tile_width as usize / (8 * hmax);
        let tile_mcus_y = source.tile_height as usize / (8 * vmax);
        let origin_x = (index % tiles_x) * tile_mcus_x;
        let origin_y = (index / tiles_x) * tile_mcus_y;
        let (mcus_x, mcus_y) = (*mcus_x, *mcus_y);
        decode_scan(
            entropy,
            &frame.components,
            &scan,
            &tables,
            tile_mcus_x,
            tile_mcus_y,
            |mx, my, c, bx, by, block| {
                let (gx, gy) = (origin_x + mx, origin_y + my);
                if gx >= mcus_x || gy >= mcus_y {
                    return; // past the image: dropped
                }
                let grid = &mut image.components[c];
                let col = gx * usize::from(grid.component.h) + bx;
                let row = gy * usize::from(grid.component.v) + by;
                if let Some(slot) = grid.blocks.get_mut(row * grid.blocks_wide + col) {
                    *slot = *block;
                }
            },
        )?;
        *decoded += 1;
    }

    match image {
        Some((image, _, _)) => Ok(image),
        None => internal("no tiles"),
    }
}

/// Decodes a whole baseline JPEG (such as [`join`]'s output) back to
/// coefficients, with the same decoder the tiles go through.
pub fn decode_jpeg(jpeg: &[u8]) -> JoinResult<CoefficientImage> {
    let mut tables = Tables::default();
    let Some((frame, scan, entropy)) = read_segments(jpeg, &mut tables, "the JPEG", true)? else {
        return corrupt("the JPEG has no scan");
    };
    let (mut image, mcus_x, mcus_y) = empty_image(
        u32::from(frame.width),
        u32::from(frame.height),
        &frame.components,
        tables.dqt.clone(),
    )?;
    for component in &frame.components {
        if tables.quant[usize::from(component.tq)].is_none() {
            return corrupt("the JPEG uses a quantisation table that is not defined");
        }
    }
    decode_scan(
        entropy,
        &frame.components,
        &scan,
        &tables,
        mcus_x,
        mcus_y,
        |mx, my, c, bx, by, block| {
            let grid = &mut image.components[c];
            let col = mx * usize::from(grid.component.h) + bx;
            let row = my * usize::from(grid.component.v) + by;
            if let Some(slot) = grid.blocks.get_mut(row * grid.blocks_wide + col) {
                *slot = *block;
            }
        },
    )?;
    Ok(image)
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Writes bits most-significant first, stuffing a `0x00` after every
/// `0xFF` byte so it cannot be read as a marker (T.81 F.1.2.3).
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter {
            out: Vec::new(),
            acc: 0,
            bits: 0,
        }
    }

    /// Appends the low `len` bits (≤ 32) of `value`.
    fn put(&mut self, value: u32, len: u32) {
        if len == 0 {
            return;
        }
        let mask = (1u64 << len) - 1;
        self.acc = (self.acc << len) | (u64::from(value) & mask);
        self.bits += len;
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = (self.acc >> self.bits) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0x00);
            }
        }
        self.acc &= (1u64 << self.bits) - 1;
    }

    /// Pads the last byte with 1 bits (T.81 F.1.2.3) and returns the data.
    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.put((1 << pad) - 1, pad);
        }
        self.out
    }
}

/// A Huffman table as written in a `DHT` segment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HuffSpec {
    counts: [u8; 16],
    values: Vec<u8>,
}

/// Builds the optimal Huffman table for the symbol counts `freq`, code
/// lengths limited to 16 bits and no all-ones code (T.81 Annex K.2,
/// figures K.1 to K.4).
fn optimal_table(freq: &[u64; 256]) -> HuffSpec {
    const NONE: usize = usize::MAX;
    // Symbol 256 is reserved with count 1, so no real symbol gets the
    // all-ones code.
    let mut f = [0u64; 257];
    f[..256].copy_from_slice(freq);
    f[256] = 1;
    let mut codesize = [0usize; 257];
    let mut others = [NONE; 257];

    loop {
        // Least frequent symbol, ties to the larger value (as libjpeg).
        let mut c1 = NONE;
        let mut best = u64::MAX;
        for (i, &fi) in f.iter().enumerate() {
            if fi > 0 && fi <= best {
                best = fi;
                c1 = i;
            }
        }
        let mut c2 = NONE;
        best = u64::MAX;
        for (i, &fi) in f.iter().enumerate() {
            if fi > 0 && fi <= best && i != c1 {
                best = fi;
                c2 = i;
            }
        }
        if c2 == NONE {
            break;
        }
        f[c1] += f[c2];
        f[c2] = 0;
        codesize[c1] += 1;
        let mut c = c1;
        while others[c] != NONE {
            c = others[c];
            codesize[c] += 1;
        }
        others[c] = c2;
        codesize[c2] += 1;
        c = c2;
        while others[c] != NONE {
            c = others[c];
            codesize[c] += 1;
        }
    }

    // Count codes of each length (a length can reach 256 at most).
    let mut bits = [0usize; 258];
    for &size in &codesize {
        if size > 0 {
            bits[size] += 1;
        }
    }
    // Figure K.3: move codes longer than 16 bits up the tree.
    for i in (17..bits.len()).rev() {
        while bits[i] > 0 {
            let mut j = i - 2;
            while j > 0 && bits[j] == 0 {
                j -= 1;
            }
            bits[i] -= 2;
            bits[i - 1] += 1;
            bits[j + 1] += 2;
            bits[j] -= 1;
        }
    }
    // Drop the reserved symbol's code, which is one of the longest.
    let mut i = 16;
    while i > 0 && bits[i] == 0 {
        i -= 1;
    }
    if i > 0 {
        bits[i] -= 1;
    }
    // Figure K.4: values sorted by code length, then by value.
    let mut values = Vec::new();
    for size in 1..codesize.len() {
        for (symbol, &s) in codesize.iter().enumerate().take(256) {
            if s == size {
                values.push(symbol as u8);
            }
        }
    }
    let mut counts = [0u8; 16];
    for (len, count) in counts.iter_mut().enumerate() {
        // At most 255 codes share one length here (see test), so this fits.
        *count = u8::try_from(bits[len + 1]).unwrap_or(u8::MAX);
    }
    HuffSpec { counts, values }
}

/// Code and length for each symbol (T.81 Annex C); length 0 = no code.
struct HuffEncoder {
    code: [u16; 256],
    size: [u8; 256],
}

impl HuffEncoder {
    fn new(spec: &HuffSpec) -> Self {
        let mut code = [0u16; 256];
        let mut size = [0u8; 256];
        let mut next: u32 = 0;
        let mut k = 0usize;
        for len in 1..=16u8 {
            for _ in 0..spec.counts[usize::from(len) - 1] {
                if let Some(&symbol) = spec.values.get(k) {
                    code[usize::from(symbol)] = next as u16;
                    size[usize::from(symbol)] = len;
                }
                next += 1;
                k += 1;
            }
            next <<= 1;
        }
        HuffEncoder { code, size }
    }
}

/// Where the encoder's symbols go: counted (pass 1) or written (pass 2).
trait SymbolSink {
    /// `class` 0 = DC, 1 = AC; `table` 0 = luminance, 1 = chroma.
    fn symbol(&mut self, class: usize, table: usize, symbol: u8) -> JoinResult<()>;
    fn extra_bits(&mut self, value: u32, len: u32);
}

struct Counter {
    freq: [[[u64; 256]; 2]; 2],
}

impl SymbolSink for Counter {
    fn symbol(&mut self, class: usize, table: usize, symbol: u8) -> JoinResult<()> {
        self.freq[class][table][usize::from(symbol)] += 1;
        Ok(())
    }
    fn extra_bits(&mut self, _value: u32, _len: u32) {}
}

struct Writer {
    bits: BitWriter,
    /// `[class][table]`.
    encoders: Vec<Vec<HuffEncoder>>,
}

impl SymbolSink for Writer {
    fn symbol(&mut self, class: usize, table: usize, symbol: u8) -> JoinResult<()> {
        let encoder = &self.encoders[class][table];
        let size = encoder.size[usize::from(symbol)];
        if size == 0 {
            return internal("internal: symbol missing from the built Huffman table");
        }
        self.bits.put(
            u32::from(encoder.code[usize::from(symbol)]),
            u32::from(size),
        );
        Ok(())
    }
    fn extra_bits(&mut self, value: u32, len: u32) {
        self.bits.put(value, len);
    }
}

/// The category (bit length) of `v` and the bits that encode it
/// (T.81 F.1.2.1: negative values as `v - 1` in `size` bits).
fn magnitude(v: i32) -> (u32, u32) {
    let size = 32 - v.unsigned_abs().leading_zeros();
    let bits = if v < 0 { (v - 1) as u32 } else { v as u32 };
    let mask = if size == 0 { 0 } else { (1u32 << size) - 1 };
    (size, bits & mask)
}

fn encode_block(
    sink: &mut impl SymbolSink,
    block: &Block,
    prediction: &mut i16,
    table: usize,
) -> JoinResult<()> {
    let diff = i32::from(block[0]) - i32::from(*prediction);
    *prediction = block[0];
    let (size, bits) = magnitude(diff);
    if size > 11 {
        return refuse("a DC difference is too large for baseline JPEG");
    }
    sink.symbol(0, table, size as u8)?;
    sink.extra_bits(bits, size);
    let mut run = 0u8;
    for &c in &block[1..] {
        if c == 0 {
            run += 1;
            continue;
        }
        while run >= 16 {
            sink.symbol(1, table, 0xF0)?;
            run -= 16;
        }
        let (size, bits) = magnitude(i32::from(c));
        if size > 10 {
            return refuse("an AC coefficient is too large for baseline JPEG");
        }
        sink.symbol(1, table, (run << 4) | size as u8)?;
        sink.extra_bits(bits, size);
        run = 0;
    }
    if run > 0 {
        sink.symbol(1, table, 0x00)?; // end of block
    }
    Ok(())
}

/// Huffman table used for component `c`: 0 for the first (luminance),
/// 1 for the others (chroma).
fn table_for(c: usize) -> usize {
    usize::from(c > 0)
}

/// Walks every block in raster MCU order, as one interleaved scan.
fn walk(image: &CoefficientImage, sink: &mut impl SymbolSink) -> JoinResult<()> {
    let comps = &image.components;
    let (hmax, vmax) = max_sampling(&comps.iter().map(|c| c.component).collect::<Vec<_>>());
    let mcus_x = usize::from(image.width).div_ceil(8 * hmax);
    let mcus_y = usize::from(image.height).div_ceil(8 * vmax);
    let mut predictions = vec![0i16; comps.len()];
    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            for (c, grid) in comps.iter().enumerate() {
                let (h, v) = (usize::from(grid.component.h), usize::from(grid.component.v));
                for by in 0..v {
                    for bx in 0..h {
                        let (col, row) = (mx * h + bx, my * v + by);
                        let block = (col < grid.blocks_wide)
                            .then(|| grid.blocks.get(row * grid.blocks_wide + col))
                            .flatten();
                        let Some(block) = block else {
                            return internal("internal: coefficient grid smaller than the image");
                        };
                        encode_block(sink, block, &mut predictions[c], table_for(c))?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn push_segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) -> JoinResult<()> {
    let Ok(len) = u16::try_from(body.len() + 2) else {
        return refuse("a segment is longer than JPEG allows");
    };
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    Ok(())
}

/// Writes `image` as one baseline JPEG with optimal Huffman tables.
pub fn encode(image: &CoefficientImage, exif: Option<&[u8]>) -> JoinResult<Vec<u8>> {
    let comps = &image.components;
    if comps.is_empty() || comps.len() > 4 {
        return internal("internal: unsupported component count");
    }
    let table_count = if comps.len() > 1 { 2 } else { 1 };

    // Pass 1: count symbols; build the optimal tables.
    let mut counter = Counter {
        freq: [[[0; 256]; 2]; 2],
    };
    walk(image, &mut counter)?;
    let specs: Vec<Vec<HuffSpec>> = (0..2)
        .map(|class| {
            (0..table_count)
                .map(|t| optimal_table(&counter.freq[class][t]))
                .collect()
        })
        .collect();

    // Pass 2: write the entropy-coded data.
    let mut writer = Writer {
        bits: BitWriter::new(),
        encoders: specs
            .iter()
            .map(|class| class.iter().map(HuffEncoder::new).collect())
            .collect(),
    };
    walk(image, &mut writer)?;
    let entropy = writer.bits.finish();

    let mut out = Vec::with_capacity(entropy.len() + 2048);
    out.extend_from_slice(&[0xFF, 0xD8]);
    // JFIF APP0: version 1.01, no units, 1:1 aspect, no thumbnail.
    push_segment(
        &mut out,
        0xE0,
        b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00",
    )?;
    if let Some(exif) = exif {
        let mut body = b"Exif\0\0".to_vec();
        body.extend_from_slice(exif);
        push_segment(&mut out, 0xE1, &body)?;
    }
    out.extend_from_slice(&image.dqt);

    let mut sof = vec![8];
    sof.extend_from_slice(&image.height.to_be_bytes());
    sof.extend_from_slice(&image.width.to_be_bytes());
    sof.push(comps.len() as u8);
    for grid in comps {
        let c = grid.component;
        sof.extend_from_slice(&[c.id, (c.h << 4) | c.v, c.tq]);
    }
    push_segment(&mut out, 0xC0, &sof)?;

    let mut dht = Vec::new();
    for (class, tables) in specs.iter().enumerate() {
        for (t, spec) in tables.iter().enumerate() {
            dht.push(((class as u8) << 4) | t as u8);
            dht.extend_from_slice(&spec.counts);
            dht.extend_from_slice(&spec.values);
        }
    }
    push_segment(&mut out, 0xC4, &dht)?;

    let mut sos = vec![comps.len() as u8];
    for (c, grid) in comps.iter().enumerate() {
        let t = table_for(c) as u8;
        sos.extend_from_slice(&[grid.component.id, (t << 4) | t]);
    }
    sos.extend_from_slice(&[0, 63, 0]);
    push_segment(&mut out, 0xDA, &sos)?;

    out.extend_from_slice(&entropy);
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}

#[cfg(test)]
mod tests;
