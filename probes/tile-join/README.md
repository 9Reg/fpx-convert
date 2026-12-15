# Probe: join an FPX's JPEG tiles into one JPEG without re-compressing

Asked by 9Reg, 2026-12-14 (RENEW's converter contract, `../lumento-renew/specs/HANDOFF-CONVERTERS.md`
item B1): FPX → JPEG is wanted, but FPX already stores the photo as JPEG tiles, so decoding and
encoding again would lose quality a second time. Can the tiles become one JPEG with **no further
loss**?

`probe.py` (Python stdlib only, every length checked) reads each `.fpx` in a folder and prints shapes
only: no names, no pixels, no metadata text. `python3 -I probe.py <folder>`.

## Measured (2026-12-14, 5 files 9Reg chose as representative of the collection)

| | all 5 files |
|---|---|
| Sizes | 351,232 to 413,696 bytes |
| Resolutions stored | 1 |
| Best resolution | 1152 × 864 |
| Tiles | 252 of 64 × 64, grid 18 × 14 (the last row 32 of 64 px used), 3 channels |
| Tile compression type | 2 (JPEG) on every tile |
| Compression subtype | `01012200` on every tile: tables group 1, colour conversion 1 (YCbCr), chroma subsampling `0x22` (4:2:0), interleaved |
| Each tile's JPEG | `SOF0` (baseline), components Y 2×2 q0, Cb 1×1 q1, Cr 1×1 q1; then `SOS`; no `DQT`/`DHT` of its own; no restart interval; no `APP14` |
| Shared tables | one blob in `Image Contents`: one `DQT` and one `DHT` segment |

## What it says

1. **A lossless join is possible for these files.** Every tile is a baseline JPEG with the same frame,
   the same sampling and the same tables, and 64 is a whole number of 16 × 16 MCUs (4 × 4 a tile).
   So the DCT coefficients of every tile can be placed, unchanged, into one 1152 × 864 frame
   (72 × 54 MCUs), with the coefficients that FPX stored as they are: the pixels a decoder makes
   from them are the camera's own, not a second compression.
2. **It is not a byte copy of the tiles.** JPEG codes each block's DC value as a difference from the
   previous block, and the order of blocks changes (tile by tile → row by row across the image), so
   the entropy coding is undone to coefficients and done again (Huffman only, which is lossless; no
   DCT, no quantisation). Restart markers cannot keep tiles apart: the raster order crosses tiles. The
   last tile row's unused 2 MCU rows are dropped. New Huffman tables are built for the new
   differences (a DC difference across a tile edge may need a code the old table lacks).
3. The colour is standard YCbCr (conversion byte 1, no `APP14`), so a normal JPEG reader shows the
   same colours as fpx-convert's decode today.
4. **What could differ from today's PNG output:** a reader upsamples chroma across the old tile edges
   in one image, where a tile-by-tile decode does not; a difference of a few levels in colour at tile
   edges only, the joined image being the smoother. The luminance is the same IDCT of the same
   coefficients.
5. EXIF (date, camera) goes in an `APP1` segment as fpx-convert writes it today.

## Not measured

- Only 5 files, all one camera's shape (1152 × 864, one resolution). A file with several resolutions,
  other subsampling, per-tile tables, or non-JPEG tiles (single colour, uncompressed) would need its
  own path; the converter refuses what it cannot join losslessly (exit 3) rather than re-encode
  silently, unless 9Reg rules a fallback.
- No join was built here. The proof is the next step: a baseline Huffman decoder to coefficients and
  encoder back (pure Rust, no C), checked by decoding the joined JPEG and comparing with fpx-convert's
  tile-by-tile decode (luminance equal; chroma within a few levels at tile edges only).

## Built (2026-12-14)

Branch `fpx-22/lossless-join`: `src/jpeg_join.rs` (pure Rust, no new dependency) decodes every tile's
entropy data to quantised coefficients, places the blocks in one 72 × 54 MCU grid, and writes one
baseline JPEG with optimal Huffman tables (Annex K.2, ≤ 16 bits), the `DQT` copied byte for byte,
JFIF `APP0` and the EXIF `APP1`. `--format jpeg` uses it; `--lossless-only` refuses (exit 3) a file
it cannot join. Spec 0001 § "Lossless JPEG (tile join)".

Measured with `tests/media_join.rs` on the same 5 files (`cargo test --release -- --ignored`, in the
devcontainer image), files numbered, no names:

| file | blocks compared | mismatches | joined | today's re-encode (q90) | source `.fpx` |
|---|---|---|---|---|---|
| 1 | 23,328 | 0 | 330,633 B | 398,607 B | 385,536 B |
| 2 | 23,328 | 0 | 302,230 B | 371,990 B | 356,864 B |
| 3 | 23,328 | 0 | 359,104 B | 429,818 B | 413,696 B |
| 4 | 23,328 | 0 | 294,242 B | 362,966 B | 351,232 B |
| 5 | 23,328 | 0 | 344,958 B | 411,957 B | 399,360 B |

- **Coefficient identity:** the joined JPEG, decoded back to coefficients, equals the tiles block
  for block: 116,640 blocks, 0 mismatches. The joined file is 16–19 % smaller than today's re-encode
  and smaller than the `.fpx`.
- **Independent decoder** (`jpeg-decoder`, the crate that decodes tiles today), joined JPEG vs today's
  tile-by-tile decode, absolute difference per channel:

  | file | R max / mean | G max / mean | B max / mean | max ≥ 3 px from tile edges | pixels differing |
  |---|---|---|---|---|---|
  | 1 | 15 / 0.059 | 7 / 0.031 | 27 / 0.068 | 0 | 45,821 of 995,328 |
  | 2 | 16 / 0.052 | 7 / 0.029 | 27 / 0.063 | 0 | 44,362 |
  | 3 | 18 / 0.057 | 11 / 0.031 | 32 / 0.071 | 0 | 45,628 |
  | 4 | 21 / 0.052 | 9 / 0.029 | 20 / 0.059 | 0 | 44,744 |
  | 5 | 25 / 0.057 | 11 / 0.030 | 25 / 0.065 | 0 | 44,072 |

  Every differing pixel is within 3 px of a tile edge (chroma upsampled across the edge, as the
  probe predicted); away from them the pixels are identical. Today's re-encode, for comparison,
  differs everywhere: about 900,000 pixels per file, mean 1.3–1.9 per channel, max 20–35.
- **Third reader:** macOS `sips` opens all 5 joined files (exit 0) at 1152 × 864.
- EXIF (date, camera) present in all 5 as `APP1`.
