//! The lossless tile join checked on real FlashPix files (not in the repo).
//!
//! Run with `FPX_TEST_MEDIA=<folder of .fpx files> cargo test -- --ignored --nocapture`.
//! Set `FPX_JOIN_OUT=<folder>` to also write each joined JPEG there as
//! `join-<n>.jpg` (and today's re-encode as `reencode-<n>.jpg`) for a third
//! reader to open. Prints numbered files and numbers only: no file names,
//! no metadata text, no pixels.

use std::io::Cursor;
use std::path::PathBuf;

use fpx_convert::jpeg_join;
use fpx_convert::{ConvertOptions, OutputFormat};

fn sample_files() -> Vec<PathBuf> {
    let dir =
        std::env::var_os("FPX_TEST_MEDIA").expect("set FPX_TEST_MEDIA to a folder of .fpx files");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("FPX_TEST_MEDIA is readable")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("fpx")))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no .fpx files in FPX_TEST_MEDIA");
    files
}

fn decode_rgb(jpeg: &[u8]) -> (Vec<u8>, u32, u32) {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(jpeg));
    let pixels = decoder.decode().expect("jpeg-decoder reads the JPEG");
    let info = decoder.info().expect("info after decode");
    assert_eq!(info.pixel_format, jpeg_decoder::PixelFormat::RGB24);
    (pixels, u32::from(info.width), u32::from(info.height))
}

/// Per channel (max, mean) absolute difference, plus the max over pixels
/// at least 3 px away from every tile edge and image edge.
struct Diff {
    max: [u8; 3],
    mean: [f64; 3],
    interior_max: u8,
    pixels_differing: usize,
}

fn diff(a: &[u8], b: &[u8], width: usize, height: usize, tile: usize) -> Diff {
    let mut max = [0u8; 3];
    let mut sum = [0u64; 3];
    let mut interior_max = 0u8;
    let mut pixels_differing = 0;
    let near = |v: usize, size: usize| v % tile < 3 || v % tile >= tile - 3 || v + 3 >= size;
    for y in 0..height {
        for x in 0..width {
            let mut differs = false;
            for c in 0..3 {
                let i = (y * width + x) * 3 + c;
                let d = a[i].abs_diff(b[i]);
                max[c] = max[c].max(d);
                sum[c] += u64::from(d);
                differs |= d != 0;
                if !near(x, width) && !near(y, height) {
                    interior_max = interior_max.max(d);
                }
            }
            pixels_differing += usize::from(differs);
        }
    }
    let n = (width * height) as f64;
    Diff {
        max,
        mean: sum.map(|s| s as f64 / n),
        interior_max,
        pixels_differing,
    }
}

fn show(d: &Diff) -> String {
    format!(
        "R max {} mean {:.4} | G max {} mean {:.4} | B max {} mean {:.4} | interior max {} | pixels differing {}",
        d.max[0],
        d.mean[0],
        d.max[1],
        d.mean[1],
        d.max[2],
        d.mean[2],
        d.interior_max,
        d.pixels_differing
    )
}

#[test]
#[ignore = "needs real .fpx files: set FPX_TEST_MEDIA"]
fn sample_files_join_losslessly() {
    let out_dir = std::env::var_os("FPX_JOIN_OUT").map(PathBuf::from);
    let mut total_blocks = 0usize;
    let mut total_mismatches = 0usize;

    for (n, path) in sample_files().iter().enumerate() {
        let n = n + 1;
        let bytes = std::fs::read(path).expect("sample file is readable");
        let parsed = fpx_convert::parse::parse(&bytes).expect("parses");
        let tiled = parsed.tiled_jpeg().expect("tiles in range");

        // 1. Coefficient identity: the joined JPEG's coefficients, read
        //    back, equal the tiles' block for block.
        let tiles = jpeg_join::decode_tiles(&tiled).expect("tiles decode to coefficients");
        let joined = jpeg_join::join(&tiled, parsed.exif()).expect("joinable");
        let back = jpeg_join::decode_jpeg(&joined).expect("joined JPEG decodes");
        assert_eq!(back.components.len(), tiles.components.len());
        let mut blocks = 0;
        let mut mismatches = 0;
        for (a, b) in back.components.iter().zip(&tiles.components) {
            assert_eq!(a.component, b.component);
            assert_eq!(a.blocks.len(), b.blocks.len());
            blocks += a.blocks.len();
            mismatches += a
                .blocks
                .iter()
                .zip(&b.blocks)
                .filter(|(x, y)| x != y)
                .count();
        }
        assert_eq!(back.dqt, tiles.dqt, "DQT copied byte for byte");
        total_blocks += blocks;
        total_mismatches += mismatches;

        // The CLI path with --lossless-only gives the same bytes.
        let mut via_convert = Vec::new();
        fpx_convert::convert_with(
            &bytes,
            ConvertOptions {
                format: OutputFormat::Jpeg,
                lossless_only: true,
                ..ConvertOptions::default()
            },
            &mut via_convert,
        )
        .expect("convert_with --lossless-only succeeds");
        assert_eq!(via_convert, joined);

        // 2. Independent decoder (jpeg-decoder, the crate's tile decoder):
        //    joined JPEG vs today's tile-by-tile decode.
        let today = parsed.decode().expect("tile-by-tile decode");
        let (pixels, w, h) = decode_rgb(&joined);
        assert_eq!((w, h), (today.width, today.height));
        let (wu, hu, tile) = (w as usize, h as usize, tiled.tile_width as usize);
        let join_diff = diff(&pixels, &today.rgb, wu, hu, tile);

        // Today's re-encode (quality 90, as jpeg_writer.rs) for comparison.
        let mut reencode = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut reencode, 90);
        if let Some(exif) = parsed.exif() {
            encoder.add_exif_metadata(exif).expect("exif fits");
        }
        encoder
            .encode(&today.rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .expect("re-encode");
        let (re_pixels, _, _) = decode_rgb(&reencode);
        let re_diff = diff(&re_pixels, &today.rgb, wu, hu, tile);

        let exif_kept = parsed.exif().is_some_and(|e| {
            let mut app1 = b"Exif\0\0".to_vec();
            app1.extend_from_slice(e);
            joined.windows(app1.len()).any(|win| win == app1)
        });

        println!(
            "file {n}: {w}x{h}, {} tiles | blocks {blocks}, mismatches {mismatches} | joined {} B, re-encode {} B, source {} B | exif kept {exif_kept}",
            tiled.tiles.len(),
            joined.len(),
            reencode.len(),
            bytes.len()
        );
        println!("file {n}: joined vs tile decode:    {}", show(&join_diff));
        println!("file {n}: re-encode vs tile decode: {}", show(&re_diff));

        if let Some(dir) = &out_dir {
            std::fs::write(dir.join(format!("join-{n}.jpg")), &joined).expect("write join");
            std::fs::write(dir.join(format!("reencode-{n}.jpg")), &reencode)
                .expect("write re-encode");
        }

        assert_eq!(mismatches, 0, "file {n}: coefficient mismatch");
        assert_eq!(
            join_diff.interior_max, 0,
            "file {n}: interior pixels differ"
        );
    }
    println!("all files: blocks compared {total_blocks}, mismatches {total_mismatches}");
}
