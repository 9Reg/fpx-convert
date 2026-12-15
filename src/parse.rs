//! Orchestrates the parse stage end to end: open the CFBF container, find
//! the FlashPix object inside it, pick the best available resolution,
//! decode its tiles, and collect archival metadata — producing one RGB
//! pixel buffer plus an optional EXIF payload, ready for the convert stage.

use std::collections::HashMap;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};

use crate::cfbf;
use crate::error::{FpxError, Result};
use crate::exif;
use crate::filetime;
use crate::fpx_ids;
use crate::jpeg_join::{Tile, TiledJpeg};
use crate::propset::PropertySet;
use crate::subimage_header::{self, SubimageHeader};
use crate::tile_decode;

pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// 8-bit RGB, row-major, `width * height * 3` bytes.
    pub rgb: Vec<u8>,
    /// Raw payload for a PNG `eXIf` chunk, if any archival metadata was
    /// found (a missing or incomplete `Image Info` stream is not an error
    /// — metadata preservation is best-effort, per the spec).
    pub exif: Option<Vec<u8>>,
}

impl std::fmt::Debug for DecodedImage {
    // Manual impl so debug output (e.g. from a failed `unwrap`) doesn't
    // dump millions of raw pixel bytes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("rgb", &format_args!("<{} bytes>", self.rgb.len()))
            .field("exif", &self.exif)
            .finish()
    }
}

/// A parsed FlashPix file: its best resolution's tiles, still compressed,
/// and the EXIF payload built from its metadata. Both output paths start
/// here: [`ParsedFpx::decode`] for pixels, [`ParsedFpx::tiled_jpeg`] for
/// the lossless JPEG join.
pub struct ParsedFpx {
    data_name: String,
    data: Vec<u8>,
    header: SubimageHeader,
    jpeg_tables: HashMap<u8, Vec<u8>>,
    exif: Option<Vec<u8>>,
    camera_model: Option<String>,
    /// `--creator` text written as EXIF `Software` ([`ParsedFpx::set_creator`]).
    software: Option<String>,
    resolution: u32,
    capture: Capture,
}

/// What the `Image Info` property set gave for the photo's date and camera
/// (best effort), as the report says it ([`ParsedFpx::facts`]).
#[derive(Debug, Default)]
struct Capture {
    /// The camera model property was read.
    model_found: bool,
    /// The capture date property was read (whether or not it is a date
    /// EXIF can hold).
    date_found: bool,
    /// The capture date as EXIF writes it, `YYYY:MM:DD HH:MM:SS`.
    date: Option<String>,
}

/// What a parsed file is, for the report (spec 0001, "Report").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub width: u32,
    pub height: u32,
    /// The number NNNN of the chosen `Resolution NNNN` storage: a place in
    /// FlashPix's full pyramid, not a count and not a rank.
    pub resolution: u32,
    /// Tiles the file's header lists for the chosen resolution.
    pub tiles: usize,
    /// Names of the date and camera fields found: `camera_model`, `capture_date`.
    pub metadata_found: Vec<&'static str>,
    /// The EXIF tags the output carries: `Model`, `DateTimeOriginal`, `Software`.
    pub exif_written: Vec<&'static str>,
    /// The capture date as ISO 8601 local time without a zone
    /// (`YYYY-MM-DDTHH:MM:SS`), when it was written to the EXIF.
    pub created: Option<String>,
}

impl std::fmt::Debug for ParsedFpx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedFpx")
            .field("width", &self.header.width)
            .field("height", &self.header.height)
            .field("tiles", &self.header.tiles.len())
            .finish()
    }
}

impl ParsedFpx {
    /// The EXIF (TIFF) payload for the output, if the file had metadata.
    pub fn exif(&self) -> Option<&[u8]> {
        self.exif.as_deref()
    }

    /// Writes `creator` as the EXIF `Software` tag of the output. The text
    /// is printable ASCII, at most 1000 characters (the caller's check);
    /// an empty one writes no tag.
    pub fn set_creator(&mut self, creator: &str) {
        if creator.is_empty() {
            return;
        }
        self.exif = exif::build(
            self.camera_model.as_deref(),
            self.capture.date.as_deref(),
            Some(creator),
        );
        self.software = Some(creator.to_owned());
    }

    /// What the file is, for the report.
    pub fn facts(&self) -> Facts {
        let c = &self.capture;
        let mut metadata_found = Vec::new();
        let mut exif_written = Vec::new();
        if c.model_found {
            metadata_found.push("camera_model");
            exif_written.push("Model");
        }
        if c.date_found {
            metadata_found.push("capture_date");
        }
        if c.date.is_some() {
            exif_written.push("DateTimeOriginal");
        }
        if self.software.is_some() {
            exif_written.push("Software");
        }
        Facts {
            width: self.header.width,
            height: self.header.height,
            resolution: self.resolution,
            tiles: self.header.tiles.len(),
            metadata_found,
            exif_written,
            created: c.date.as_deref().map(iso_from_exif),
        }
    }

    /// Decodes every tile to pixels (the PNG path and the JPEG fallback).
    pub fn decode(&self) -> Result<DecodedImage> {
        self.decode_counting(&mut 0)
    }

    /// [`ParsedFpx::decode`], adding each tile decoded to `decoded`.
    pub fn decode_counting(&self, decoded: &mut usize) -> Result<DecodedImage> {
        let rgb = tile_decode::decode_resolution(
            &self.data_name,
            &self.data,
            &self.header,
            &self.jpeg_tables,
            decoded,
        )?;
        Ok(DecodedImage {
            width: self.header.width,
            height: self.header.height,
            rgb,
            exif: self.exif.clone(),
        })
    }

    /// The tiles as compressed JPEG streams, for [`crate::jpeg_join`].
    /// Fails only if a tile's bytes lie outside the data stream.
    pub fn tiled_jpeg(&self) -> Result<TiledJpeg<'_>> {
        let mut tiles = Vec::with_capacity(self.header.tiles.len());
        for entry in &self.header.tiles {
            let end = entry.offset.checked_add(entry.size);
            let data = end
                .and_then(|end| self.data.get(entry.offset..end))
                .ok_or_else(|| FpxError::Truncated {
                    stream: self.data_name.clone(),
                    needed: end.unwrap_or(usize::MAX),
                    found: self.data.len(),
                })?;
            let index = entry.jpeg_tables_index();
            let tables = if index == 0 {
                None
            } else {
                self.jpeg_tables.get(&index).map(Vec::as_slice)
            };
            tiles.push(Tile {
                compress_type: entry.compress_type,
                compress_subtype: entry.compress_subtype,
                tables,
                data,
            });
        }
        Ok(TiledJpeg {
            width: self.header.width,
            height: self.header.height,
            tile_width: self.header.tile_width,
            tile_height: self.header.tile_height,
            tiles,
        })
    }
}

/// Parses and decodes a `.fpx` file's best available resolution from raw
/// input bytes (either a file's contents or piped stdin).
pub fn parse_and_decode(input: &[u8]) -> Result<DecodedImage> {
    parse(input)?.decode()
}

/// The names the code reports for the two per-resolution streams: fixed,
/// never the path read from the file (which reaches stderr).
pub(crate) const HEADER_LABEL: &str = "Subimage 0000 Header";
const DATA_LABEL: &str = "Subimage 0000 Data";

/// Parses a FlashPix file up to its compressed tiles; nothing is decoded.
pub fn parse(input: &[u8]) -> Result<ParsedFpx> {
    let input_len = input.len() as u64;
    let mut cf = cfb::CompoundFile::open(Cursor::new(input)).map_err(FpxError::NotCompoundFile)?;

    let object_root = cfbf::find_object_root(&cf)?;

    let jpeg_tables_source = read_image_contents(&mut cf, &object_root, input_len)?;

    let resolution_storages = cfbf::list_resolution_storages(&cf, &object_root)?;
    let (best_storage, header) = select_best_resolution(&mut cf, &resolution_storages, input_len)?;

    let jpeg_tables = collect_jpeg_tables(&header, &jpeg_tables_source)?;

    let data_path = best_storage.join("Subimage 0000 Data");
    let data_name = DATA_LABEL.to_string();
    let data_raw = cfbf::read_stream_full(&mut cf, &data_path, DATA_LABEL, input_len)?;
    let data = cfbf::strip_fpx_prefix(&data_name, &data_raw)?.to_vec();

    let (camera_model, capture) = read_capture_metadata(&mut cf, &object_root, input_len);
    let exif = exif::build(camera_model.as_deref(), capture.date.as_deref(), None);
    let resolution = resolution_number(&best_storage);

    Ok(ParsedFpx {
        data_name,
        data,
        header,
        jpeg_tables,
        exif,
        camera_model,
        software: None,
        resolution,
        capture,
    })
}

/// `NNNN` of a `Resolution NNNN` storage's path (the listing only takes
/// four-digit names).
fn resolution_number(storage: &Path) -> u32 {
    storage
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("Resolution "))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// `1997:12:25 15:29:39` (EXIF) as `1997-12-25T15:29:39`.
fn iso_from_exif(exif: &str) -> String {
    let (date, time) = exif.split_once(' ').unwrap_or((exif, ""));
    format!("{}T{time}", date.replace(':', "-"))
}

/// Holds the parsed `Image Contents` property set alongside the raw bytes
/// it borrows from, since `PropertySet` borrows its source buffer.
struct ImageContents {
    content: Vec<u8>,
}

impl ImageContents {
    fn property_set(&self) -> Result<PropertySet<'_>> {
        PropertySet::parse("Image Contents", &self.content)
    }
}

fn read_image_contents<F: Read + Seek>(
    cf: &mut cfb::CompoundFile<F>,
    object_root: &Path,
    input_len: u64,
) -> Result<ImageContents> {
    let path = cfbf::find_stream(cf, object_root, "Image Contents")?;
    // Unlike Subimage Header/Data streams, property-set streams have no
    // extra FPX prefix: their 28-byte PROPERTYSETHEADER *is* the stream's
    // first 28 bytes, so we hand the raw bytes straight to PropertySet.
    let content = cfbf::read_stream_full(cf, &path, "Image Contents", input_len)?;
    Ok(ImageContents { content })
}

/// Reads every `Resolution NNNN` storage's Subimage Header and returns the
/// one with the largest pixel area, per the spec's requirement to never
/// infer resolution rank from the storage name.
fn select_best_resolution<F: Read + Seek>(
    cf: &mut cfb::CompoundFile<F>,
    storages: &[PathBuf],
    input_len: u64,
) -> Result<(PathBuf, SubimageHeader)> {
    let mut best: Option<(PathBuf, SubimageHeader)> = None;
    // Distinct header streams cannot hold more bytes than the file, but many
    // storages may point at one shared sector chain: bound the total read.
    let mut budget = input_len;
    for storage in storages {
        let header_path = storage.join("Subimage 0000 Header");
        // Each read is capped by the file; the first one to pass the budget
        // is the last (so at most twice the input is ever copied).
        let raw = cfbf::read_stream_full(cf, &header_path, HEADER_LABEL, input_len)?;
        if raw.len() as u64 > budget {
            return Err(FpxError::CorruptHeader {
                stream: HEADER_LABEL.to_string(),
                reason: "streams of the resolutions together hold more bytes than the file".into(),
            });
        }
        budget -= raw.len() as u64;
        let content = cfbf::strip_fpx_prefix(HEADER_LABEL, &raw)?;
        let header = subimage_header::parse(HEADER_LABEL, content)?;

        let area = u64::from(header.width) * u64::from(header.height);
        let is_better = match &best {
            None => true,
            Some((_, current)) => area > u64::from(current.width) * u64::from(current.height),
        };
        if is_better {
            best = Some((storage.clone(), header));
        }
    }
    best.ok_or(FpxError::NoResolutions)
}

/// Fetches every shared JPEG-tables group the chosen resolution's tiles
/// actually reference (group 0 means "self-contained tile", not a lookup).
fn collect_jpeg_tables(
    header: &SubimageHeader,
    image_contents: &ImageContents,
) -> Result<HashMap<u8, Vec<u8>>> {
    let propset = image_contents.property_set()?;

    let mut indices: Vec<u8> = header
        .tiles
        .iter()
        .map(|t| t.jpeg_tables_index())
        .filter(|&i| i != 0)
        .collect();
    indices.sort_unstable();
    indices.dedup();

    let mut tables = HashMap::with_capacity(indices.len());
    for index in indices {
        let blob = propset.get_blob(fpx_ids::pid_jpeg_tables(index), "JPEGTables")?;
        tables.insert(index, blob.to_vec());
    }
    Ok(tables)
}

/// Best-effort capture-date/camera-model lookup: absence or malformed data
/// in `Image Info` doesn't fail the conversion, since none of it is needed
/// to render the image — only to preserve archival context if present.
fn read_capture_metadata<F: Read + Seek>(
    cf: &mut cfb::CompoundFile<F>,
    object_root: &Path,
    input_len: u64,
) -> (Option<String>, Capture) {
    let Ok(path) = cfbf::find_stream(cf, object_root, "Image Info") else {
        return (None, Capture::default());
    };
    let Ok(content) = cfbf::read_stream_full(cf, &path, "Image Info", input_len) else {
        return (None, Capture::default());
    };
    let Ok(propset) = PropertySet::parse("Image Info", &content) else {
        return (None, Capture::default());
    };

    let model = propset
        .get_lpwstr(fpx_ids::PID_CAMERA_MODEL, "CameraModel")
        .ok();
    let filetime = propset
        .get_filetime(fpx_ids::PID_CAPTURE_DATE, "CaptureDate")
        .ok();
    let date = filetime.and_then(filetime::format_exif_datetime);
    let capture = Capture {
        model_found: model.is_some(),
        date_found: filetime.is_some(),
        date,
    };
    (model, capture)
}
