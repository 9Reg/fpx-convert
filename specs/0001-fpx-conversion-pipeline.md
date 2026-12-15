# 0001 — FPX → Web Image Conversion Pipeline

**Status:** Accepted; implemented, released from 0.2.0 (the code matches this text)
**Scope:** parse → convert → CLI output. No HTTP serving, no FFI (see [Non-goals](#non-goals-and-why)).

## Summary

fpx-convert is a command-line tool. Given one FlashPix (`.fpx`) image, it:

1. Finds the best (highest-resolution) image data actually stored in the file,
2. Decodes it, and
3. Writes it out as a PNG (lossless, the default) or JPEG (opt-in via `--format`: the file's own tiles joined without re-compressing, a lossless join; re-encoded, lossy, only when a file cannot be joined) a modern web browser can display directly.

It converts one file at a time and exits. Nothing about it is Lumento-specific — Lumento (a separate Go project, same author) is expected to call it as a subprocess, but any other program in any language could do the same.

## Background: what's actually inside a `.fpx` file

This section exists because the FlashPix format is obscure and mostly undocumented outside of 1990s-era PDFs — everything below was either confirmed against the official spec or verified directly against our reference sample (gitignored, in `test-media/`): a photo shot on a **Kodak DC210 Zoom** in December 1997, 1152×864, one stored resolution — the camera and the date recovered straight from the file's own metadata. The file's name is not recorded here (nothing private enters this repo).

- **Container:** a `.fpx` file is a Compound File Binary Format (CFBF, aka OLE2/"structured storage") container — the same container format old `.doc`/`.xls` files used. It's a filesystem-in-a-file: "storages" are folders, "streams" are files.
- **Resolution pyramid:** FlashPix can store an image at multiple resolutions, each half the width/height of the next, so a viewer can grab a small version without decoding the full-size one. Each stored resolution lives in its own `Resolution NNNN` storage.
  - **Important gotcha, confirmed against our sample:** the `NNNN` number is *not* a simple count of how many resolutions are present — it reflects a position in FlashPix's theoretical full pyramid. Our sample has exactly **one** resolution stored, yet its storage is named `Resolution 0005`. **Never infer "which is highest-resolution" from the storage number.** Read each storage's actual width/height and compare those.
- **Tiling:** each resolution level is cut into tiles (64×64 pixels by default — but the real tile size is written in the header, so read it, don't hardcode it) stored in a `Subimage NNNN Data` stream, indexed by a `Subimage NNNN Header` stream that records each tile's size/location.
- **Tile compression:** tiles are independently JPEG-compressed, but they don't each carry their own quantization/Huffman tables — those are stored **once**, shared, in the `Image Contents` property-set stream (confirmed in our sample: a property whose value is literally a JPEG byte-stream fragment starting `FF D8 FF DB...`, i.e. an SOI marker followed by quantization/Huffman tables and nothing else). A tile decoder has to combine each tile's compressed bytes with these shared tables.
- **Why this bounds what "lossless" can mean:** the pixels in the file already went through the camera's own JPEG encoder in 1997. There is no unlossy original hiding underneath. "Lossless conversion" in this spec means *fpx-convert introduces no additional generation of lossy recompression* — not that the output recovers detail the camera already discarded. Worth knowing going in so the output isn't judged against the wrong expectation.

Primary references (for whoever implements the byte-level parsing — this spec deliberately doesn't restate the full binary layout):
- [Original 1996 Kodak FlashPix spec](http://graphcomp.com/info/specs/livepicture/fpx.pdf)
- [W3C-hosted official FPX spec](https://www.w3.org/Graphics/FlashPix/FPX-spec.pdf)
- [FlashPix architecture white paper](https://www.w3.org/Graphics/FlashPix/FPwhite.pdf)
- `libfpx` — an open-source reference implementation released by Kodak/the Digital Imaging Group in 1999 (Apache-1.0-like license). Useful to cross-check parsing logic against; not being ported or copied, just consulted.

## Scope

### In scope (v1)

- Reading a single `.fpx` file and selecting its best available resolution
- Decoding that resolution's tiles into a full pixel image
- Encoding that image as a browser-displayable PNG or JPEG, caller's choice (see [Convert stage](#convert-stage))
- A CLI with both a file-path mode and a stdin/stdout streaming mode

### Non-goals (and why)

- **No HTTP serving / long-running service.** Decided in discussion for this spec: nothing about this project's actual scale (a personal photo archive, on a NAS) needs a persistent process, a port, or request concurrency. If a real need for that shows up later, it's a deliberate addition then, not a default now.
- **No FFI / library bindings for direct Go interop.** Also decided in discussion: cgo carries real cross-language memory-ownership risk and complicates cross-compiling for *two* architectures at once. A subprocess CLI gets Lumento everything it needs (`os/exec`, with either file paths or piped stdin/stdout) with none of that risk, and stays usable by anything else that can run a binary.
- **No batch/directory mode.** One file in, one file out, per invocation. A caller that wants to convert a folder loops over it itself.
- **No writing back to FPX.** One-directional only.
- **No support for non-JPEG tile compression** (the format also allows uncompressed, single-color, and LZH-compressed tiles). We have no sample exercising these. v1 should detect and clearly error on them rather than guess — see [Error handling](#error-handling).
- **No size-based lossy fallback.** Originally speced as "lossless unless it blows the size," then dropped after discussion: at the resolutions FlashPix cameras actually shot (~1-2 megapixels), a lossless PNG realistically lands around 1-5MB even in a worst case — trivial for a browser to load or a NAS to store. The cutoff was defensive engineering against a problem the format's own physical limits make very unlikely to occur. Revisit only if a real oversized file actually turns up.

## Parse stage

### Input

One `.fpx` file: either a path argument or bytes piped via stdin.

### Steps

1. Verify the CFBF signature (`D0 CF 11 E0 A1 B1 1A E1`) and open it as a compound file. Reject anything else with a clear error.
2. Enumerate every `Resolution NNNN` storage. For each, read its actual pixel width/height from its `Subimage 0000 Header`. Select the one with the largest width × height as "best available" — per the gotcha above, never assume based on the `NNNN` suffix.
3. Read the shared JPEG quantization/Huffman tables from the `Image Contents` property set.
4. Walk the selected resolution's tile table (in `Subimage 0000 Header`) and, for each tile: decode its JPEG-compressed bytes (from `Subimage 0000 Data`) using the shared tables, placing decoded pixels at the tile's position in the full image. Tiles at the right/bottom edge may be partial where the image dimensions aren't an exact multiple of the tile size — crop to the real image bounds.
5. Produce one full-resolution pixel buffer, ready for the convert stage.

### Metadata

Capture date and camera model, read from the `SummaryInformation`/`Image Info` property sets (e.g., our sample: `DC210 Zoom (V01.02)`, captured 1997-12-25 15:26:15), must be preserved in the output as EXIF. Not needed for a browser to render the image, but this is an archive of real memories, not throwaway images, and that context shouldn't be silently dropped just because the display path doesn't need it. Written as a PNG `eXIf` chunk.

### Error handling

- Bad/non-CFBF input → refused (exit 3, `not_cfbf`; a compound file without `Image Contents`: `not_flashpix`). No partial/garbage output.
- Tile compression other than JPEG → refused (exit 3, `unsupported_compression`), naming the compression type found.
- Any other structural surprise → refused, exit 3: a stream, storage, property or resolution missing is `missing_structure`; one present but cut short, of the wrong type or unreadable is `corrupt_structure`. The detail names what was expected.
- Damaged tile data (a JPEG stream that does not decode) is `corrupt_tile`, exit 3, never exit 1, which is kept for bugs ([Refusal codes](#refusal-codes)).
- Every byte is hostile on the pixel path too (PNG, and the JPEG fallback): an image above 2^26 pixels is refused before the pixel buffer is allocated (the join's cap); a tile shorter than a JPEG `SOI`, or one that decodes to a size other than the header's tile size, is an error naming the tile; the tile table is reserved only as far as the header stream can hold entries, never from the file's tile count alone.

## Convert stage

### Which resolution

Always the single "best available" resolution chosen during parsing. v1 does not produce multiple output sizes (e.g. a `srcset` of thumbnails) — that's a plausible future enhancement, not v1 scope.

### Output format

The caller selects **PNG** (lossless) or **JPEG** (the tiles joined without re-compressing where they allow it, else a lossy re-encode — see [Lossless JPEG](#lossless-jpeg-tile-join)), defaulting to PNG when not specified — see [CLI interface](#cli-interface). No size cutoff, no automatic lossy fallback (see [Non-goals](#non-goals-and-why) for why that was dropped); the caller always gets exactly the format it asked for, or the PNG default if it didn't ask.

**Why PNG, not WebP/AVIF:** PNG has a mature, dependency-free (pure-Rust) encoder, which matters a lot given the two-architecture (x86_64 + ARM) build requirement — a pure-Rust dependency cross-compiles with just a target added; anything wrapping a C library (like most performant WebP/AVIF encoders) needs a full C cross-toolchain configured for *each* target, which is real, avoidable pain. PNG is also supported in every browser, not just "modern" ones. WebP/AVIF are reasonable size-optimization upgrades to revisit later — not needed to ship v1.

**Why JPEG was added:** some callers would rather take the smaller file (e.g. thumbnails, bandwidth-constrained delivery) than a PNG of a photo that was already through a lossy JPEG encoder in-camera decades ago — the "lossless" PNG guarantee (see [above](#background-whats-actually-inside-a-fpx-file)) was never recovering detail beyond what the camera itself kept. JPEG output uses the same pure-Rust cross-compilation constraint as PNG: a dependency-free Rust encoder, no C toolchain per target.

### Lossless JPEG (tile join)

FlashPix already stores the photo as JPEG: each 64 × 64 tile is a small baseline JPEG stream sharing one set of quantisation and Huffman tables. Decoding those tiles to pixels and encoding a new JPEG would add a second generation of lossy compression. So `--format jpeg` first tries to **join the tiles into one JPEG without re-compressing**: the camera's own quantised DCT coefficients are kept exactly; only the lossless entropy (Huffman) coding is redone. The probe that showed this is possible, and on which files, is `probes/tile-join/README.md` (2026-12-14: 5 representative files, all joinable).

How the join works:

1. Every tile's JPEG stream is read with the shared tables (and any tables the tile carries itself). Its entropy-coded data is Huffman-decoded to quantised DCT coefficients, block by block, with the tile's own DC prediction (and restart intervals, if a tile has them).
2. Each block is placed at its position in the whole image's block grid. Blocks past the image's real width/height, rounded up to whole MCUs (minimum coded units, e.g. 16 × 16 pixels for 4:2:0), are dropped.
3. One JPEG is written: `SOI`; a JFIF `APP0` and the EXIF `APP1` segment (as for the re-encode path); the quantisation tables (`DQT`) copied byte for byte from what the tiles used; a baseline `SOF0` with the real width and height and the tiles' components, sampling factors and quantisation-table ids; new **optimal Huffman tables** built from the actual symbol counts (JPEG Annex K.2, code lengths limited to 16 bits), one DC/AC pair for luminance and one for chroma *(Claude's call: libjpeg's usual layout, at most two pairs as baseline allows)*; one interleaved scan with the DC differences recomputed in raster MCU order, `0xFF` bytes stuffed; `EOI`. No restart markers *(Claude's call)*.

A file is **joinable** only when all of these hold; otherwise the join refuses with "cannot join losslessly: <reason>" (`not_joinable`; damaged data is told apart, below):

- every tile is JPEG-compressed (compression type 2);
- for 3-channel tiles, the FlashPix compression subtype says YCbCr colour conversion (`1`) and interleaved channels (`0`) *(Claude's call: other values would need a colour transform the joined JPEG cannot express without an Adobe marker)*;
- every tile is baseline (`SOF0`, 8-bit samples), 1 or 3 components, one interleaved scan of all components with full spectral range (`Ss=0`, `Se=63`, `Ah=Al=0`), and no `APP14` (Adobe) segment *(Claude's call)*; a 1-component tile has sampling 1 × 1;
- every tile has the same components, ids, sampling factors and quantisation-table ids, and the same quantisation-table values, as the first tile;
- for 3-channel tiles, the component ids are not a set readers take as another colour space beside the JFIF header the join writes: `'R','G','B'` (82, 71, 66), `'r','g','b'` (114, 103, 98) or `1, 34, 35` (big-gamut YCC), as libjpeg and `jpeg-decoder` read them *(Claude's call: the FlashPix colour flag above is kept as well; the `Image Contents` colour-space property is not read, by the join or the pixel path)*;
- every quantisation table is 8-bit (`Pq = 0`): baseline `SOF0` forbids 16-bit tables (T.81 B.2.4.1), and the tables are copied as they are;
- the tile's frame size equals the header's tile size, and the tile size is a whole number of MCUs;
- the tile count equals the tile grid (columns × rows) the image size implies;
- every quantisation and Huffman table a tile uses is defined;
- the image is at most 2^26 pixels (about 67 megapixels) *(Claude's call: a cap before allocating the coefficient grid; FlashPix cameras shot 1–2 megapixels)*.

**Damaged or not joinable.** Damaged data is told apart from a file the join cannot carry: a bad marker, length or table, entropy data cut short, an invalid Huffman code, a scan out of frame order, a tile at odds with the header (its size, the tile count) is `corrupt_tile`; a tile not JPEG-compressed `unsupported_compression`; an image past the cap or JPEG's 65535 a side `too_large`; a check of the join's own code (`internal: …`) a bug, exit 1 *(Claude's calls, review fpx-22 F3)*. Each falls back as below without `--lossless-only`; with it, each is refused with its own code ([Refusal codes](#refusal-codes)).

**Every byte is hostile:** every marker length and offset is checked, the coefficient grid is sized from the checked image size before anything is allocated, a Huffman code longer than 16 bits, a symbol outside baseline's ranges, a DC value outside 16 bits, or entropy data that ends early is a refusal, never a panic or an unbounded loop.

**Fallback.** When a file is not joinable, `--format jpeg` keeps the earlier behaviour: decode the tiles to pixels and encode a new JPEG (quality 90), silently *(Claude's call: the output is still the format asked for)*. With `--lossless-only`, a file that cannot be joined is an error instead (exit code 3) and nothing is written. PNG output is always lossless with respect to the decoded tiles, so `--lossless-only` has no effect with `--format png` *(Claude's call)*.

What a reader sees: the joined file holds the same coefficients as the tiles, so its luminance is the same IDCT of the same numbers. A reader upsamples chroma across the old tile edges in one image, where a tile-by-tile decode cannot, so colour may differ next to old tile edges only — the joined image being the smoother. Measured on five samples (`tests/media_join.rs`, `--ignored`): 116640 blocks, 0 coefficient mismatches between the join and the tiles; against the tile-by-tile decode the joined pixels differ by up to 32 levels at old tile edges (the blue channel; red up to 25; the mean about 0.06 over the whole image, about 45 000 pixels a file), from chroma upsampling across the edges, and by 0 inside tiles.

**Grayscale.** A 1-component (grayscale) FPX joins into a grayscale JPEG. The pixel path decodes 3-channel tiles only, so the same file is refused with `--format png` (exit 3, `unsupported_pixel_format`, "only 3-channel (RGB) tiles are supported"), and so would the JPEG fallback be if such a file were not joinable.

**Bytes after the last MCU.** The join reads a tile's entropy-coded data up to its last MCU and ignores whatever follows before `EOI` (padding, trailing data); the pixel path's decoder may read or refuse those bytes on its own terms.

Camera model and capture date (and, with `--creator`, the creator as `Software`) are preserved as EXIF in either format: a PNG `eXIf` chunk for PNG output, a JPEG APP1 `Exif` segment for JPEG output — same underlying TIFF payload, different container.

## CLI interface

### Output format selection

An optional `--format png|jpeg` flag (default `png`) selects the output encoding, in both file-path and stdin/stdout mode. Unrecognized values are a usage error, not a silent fallback to the default. Arguments follow the converter contract (mdi-convert spec 0001 §4.1): a word starting with `-` that is not an option is a usage error (exit 2), and `--` ends the options, so a path may start with `-` after it. A repeated option is a usage error too, as in mdi-convert. `--` is accepted in both convert modes (file-path and `--stdin --stdout`); with `--help`, `--version` or `--describe` it is a usage error, as any other word with them.

### Creator

`--creator <text>` (both modes; at most once, twice is exit 2; its value is the next argument whatever it starts with, and must be UTF-8) sets the EXIF `Software` tag (IFD0 tag 0x0131, type ASCII) of the output, in the PNG `eXIf` chunk and the JPEG `APP1` segment alike, next to `Model` and `DateTimeOriginal`; a file with no metadata of its own gets an EXIF holding just `Software`. It is the converter contract's `--creator` (lumento-renew `specs/CONVERTER-CONTRACT.md` §2: RENEW passes e.g. `lumento RENEW 1.0`), as mdi-convert's (spec 0001 §4.1: the PDF's Creator), and `Software` is its EXIF counterpart *(Claude's call)*. The text is EXIF ASCII *(Claude's call, mirroring mdi-convert's 1000-character limit)*: printable ASCII only (U+0020 to U+007E), at most 1000 characters; anything else is a usage error, exit 2, before anything is read or written. An empty text writes no tag *(Claude's call, as mdi-convert)*. With `--describe` it is a usage error (`--describe` stands alone). Without `--creator` the output is byte for byte what it was before the option existed (ONE's `--stdin --stdout` output depends on it: a test compares hashes). The report's `metadata.written` gains `Software` when it is written ([Report](#report)).

### Lossless-only

`--lossless-only` (both modes): with `--format jpeg`, a file whose tiles cannot be joined losslessly (see [Lossless JPEG](#lossless-jpeg-tile-join)) is refused, exit code 3, with `fpx-convert: not_joinable: cannot join losslessly: <reason>` on stderr and nothing written (damaged tiles: `corrupt_tile`, and so on); without it, such a file falls back to the decode-and-re-encode JPEG. With `--format png` (or no `--format`) it has no effect.

In both modes the input is read and converted wholly in memory before anything is written, so a failed conversion leaves nothing at the output path and writes nothing to stdout. An output is a few megabytes at most.

### File-path mode

```
fpx-convert <input.fpx> <output.png>
fpx-convert --format jpeg <input.fpx> <output.jpg>
fpx-convert --format jpeg --lossless-only <input.fpx> <output.jpg>
fpx-convert --report <report.json> --format jpeg --lossless-only <input.fpx> <output.jpg>
fpx-convert --report <report.json> --creator "lumento RENEW 1.0" --format jpeg --lossless-only -- <input.fpx> <output.jpg>
```

The caller gives the exact output path it wants (extension included). Paths are taken as given, as bytes (a name need not be UTF-8); `--format`'s value must be UTF-8. An input that is not a regular file (a folder, a FIFO, a device; a link to a file is followed) is exit 5, `not a regular file`, checked before it is opened and again on the opened handle. The output file's *contents* are always encoded per `--format` (PNG unless `--format jpeg` is given) — fpx-convert does not infer format from the output path's extension, so a mismatched extension (e.g. `--format jpeg out.png`) is honored as given, not corrected.

### Stdin/stdout streaming mode

```
fpx-convert --stdin --stdout
fpx-convert --stdin --stdout --format jpeg
fpx-convert --stdin --stdout --format jpeg --lossless-only
fpx-convert --stdin --stdout --creator "lumento RENEW 1.0"
```

Reads the `.fpx` bytes from stdin, writes the converted image bytes (PNG unless `--format jpeg` is given) to stdout.

### Never overwrites

The rules of the converter contract (lumento-renew `specs/CONVERTER-CONTRACT.md` §2), copied from mdi-convert spec 0001 §4.1 (2026-12-14); no code is shared between the repos.

- **The early check.** Before the input is read, the output path is looked up without following a link: anything there (a file, a folder, a link, a dangling link) is exit 4, untouched; a look-up that fails otherwise is exit 5. Advisory: the claim decides.
- **The temporary file** is `.fpx-convert-<pid>-<k>.tmp` in the output's own folder (`.` for a bare name), made with an exclusive create (`create_new`, `O_EXCL`); a name that exists is passed over, `k` + 1, at most 100 times, then exit 5. The converted bytes are written to it and flushed: `sync_all` (on macOS the full flush, `F_FULLFSYNC`); where that fails with `ENOTSUP` (macOS `smbfs` refuses the full flush, measured by mdi-convert), on macOS, plain `fsync(2)` instead, through `rustix` (no `unsafe`; the crate forbids it). Any other flush error is exit 5.
- **The claim.** The output's name is then made as an empty file with an exclusive create: one that exists is exit 4 (two runs to one output: one is 0, one 4).
- **The rename.** Each file is checked to be still ours just before its own rename, then the temporary file is renamed over its own claim; a rename that returns an error but has taken effect (the temporary name is gone and the final name holds our file, by identity and length) counts as done. The temporary file's handle stays open past its rename, in the renamed entry, until the run is done. Once the run's **last** rename has succeeded (the only one, without `--report`) the output is done (mdi-convert spec 0001 §4.1): the run's cleanup is turned off, and the folder is then flushed **best effort**, an open or flush error ignored (a folder that can be written but not listed, a share that refuses it): the output stays and the exit is 0. At the output's name there is only ever nothing, the empty claim, or the whole file.
- **Still ours** means a regular file (a link is never followed) with the device and inode read from our own handle when it was made, and its length (0 for a claim, the bytes written for the temporary file); an inode of 0 leaves the length to go on. The handles stay open until the run is done or the file is removed (the claim's until just before the rename over it), so the inode cannot be given to another file meanwhile. A claim found not ours is neither renamed over nor removed (exit 4); a temporary file found not ours is not renamed into place (exit 5). *(Claude's call: the times mdi-convert also compares are not kept; device, inode and length with the handle open decide.)*
- **On any failure** the run removes its own temporary file and its own claim only until the run's last rename has succeeded (with two files, a file already renamed into place is the run's and is removed too, while it is still ours, its handle held), and only while each is still ours; never by a name pattern. A panic unwinds through the same removal. A file at a name the run made that stays is named after the fault's line: `left behind (ours): <path>` (could not be removed) or `left behind (not ours): <path>` (left untouched). A file whose identity could not be read from its handle is recorded all the same and is named `not ours`, never removed (mdi-convert's rule).

**What a kill leaves** (no signal handler), by step:

| Killed | Left |
|---|---|
| reading or converting | nothing |
| writing or flushing the temporary file | `.fpx-convert-<pid>-<k>.tmp` beside the output, whole or partial (on a share possibly 0 bytes) |
| after the last flush, before the claim | that temporary file, whole, and nothing at the output's name |
| between the claim and the rename | that temporary file (whole) and an empty file at the output's name |
| after the rename | the whole output; the rename may not yet be on disk until the folder's flush |

With `--report` the steps are: both temporary files, the output's claim, the report's claim, the output's rename, the report's rename. Killed:

| Killed | Left |
|---|---|
| writing or flushing either temporary file | the output's temporary file, whole or partial, and perhaps the report's |
| after the last flush, before the first claim | both temporary files, whole, and nothing at either name |
| between the two claims | both temporary files (whole), an empty file at the output's name |
| between the report's claim and the output's rename | both temporary files, empty files at both names |
| between the two renames | **the whole output**, an empty file at the report's name, the report's temporary file |
| after the last rename | both whole; the renames may not yet be on disk until the folders' flush |

The fourth row leaves a whole output beside an empty report claim; two renames cannot avoid it (the other order leaves a whole report beside an empty output claim). So a caller's work folder holds everything a killed run can leave: the output's name, the report's name and `.fpx-convert-*.tmp`. The report's temporary file is in the report's own folder, which need not be the output's.

**ONE.** ONE today calls file-path mode on an empty output it pre-creates in its sandbox; a release with never-overwrite refuses that (exit 4), so ONE must switch to `--stdin --stdout` before it pulls that release *(9Reg, 2026-12-14: no overwrite flag)*.

**Two files (`--report`).** With a report ([Report](#report)) the run makes two files and follows mdi-convert spec 0001 §4.1, "Two outputs": both temporary files are written and flushed, then both names claimed (the output's first), then both renamed (the output's first); any failure removes every claim, renamed file and temporary file of the run (ours only, by the rules above), so neither is left alone. `left behind` lines name each file that stays. The early check looks up both paths: one that exists is exit 4, even when the other's look-up met a file-system fault (else that fault is exit 5). The output and the report at one path as given are a usage error; two spellings of one file meet at the second claim (exit 4, the first claim removed). A refused file writes the report alone (below).

`--stdin --stdout`: the converted bytes go to stdout only after the whole conversion succeeded; on any error nothing is written to stdout. **What changed for ONE, which calls `--stdin --stdout --format jpeg`:** the JPEG is now the lossless join, not a re-encode, so its bytes differ from 0.1.1's (about 17% smaller on the five samples, the same 1152×864 pixels as measured, all decoded by Go's `image.Decode`; colour may differ at old tile edges, see [Lossless JPEG](#lossless-jpeg-tile-join)); PNG output is byte for byte unchanged; a bad input is exit 3 (was 1) and an I/O error exit 5 (was 1), with the refusal code in the stderr line. The stdio output equals the file-path output.

### Refusal codes

A refused file is exit 3 with one line on stderr, `fpx-convert: <code>: <detail>`, `<code>` from this fixed list (stable; `Refusal` in `src/error.rs`), the detail in the program's own words (numbers and fixed structure names the code chose, such as `Image Contents` or `Subimage 0000 Header`; never a name or text read from the file, nor a byte of the image; library error text is not printed, only its kind or a fixed class of failure):

| Code | When |
|---|---|
| `not_cfbf` | not a compound file (CFBF) |
| `not_flashpix` | a compound file without `Image Contents` |
| `missing_structure` | a stream, storage, property or resolution FlashPix requires is absent |
| `corrupt_structure` | one present but cut short, of the wrong type, unreadable, or with a bad header (a property-set byte-order marker, no sections) |
| `unsupported_compression` | tiles compressed other than as JPEG |
| `unsupported_pixel_format` | tiles that decode to other than 3-channel RGB (the pixel path) |
| `corrupt_tile` | tile data that does not decode, or a tile at odds with the header |
| `too_large` | past the 2^26-pixel cap, or JPEG's 65535 a side |
| `not_joinable` | `--lossless-only`, and valid tiles the join cannot carry without loss |

### Report

`--report <path>` (file-path mode only; with `--stdin` or `--stdout` it is a usage error, exit 2; at most once; its value is the next argument whatever it starts with) writes a JSON report of the run, UTF-8, on one line with a newline at the end, under the never-overwrite rules above (the report path exists: exit 4 before anything is read). Without it no report is written. The shared core is the converter contract's §4 (lumento-renew `specs/CONVERTER-CONTRACT.md`); the way it is written is mdi-convert spec 0001 §5's, copied (2026-12-14); no code is shared.

```json
{"report_version":1,"contract":1,"tool":"fpx-convert","version":"0.2.1",
 "input":{"bytes":123456,"sha256":"…"},
 "result":"converted",
 "refusal":null,
 "output":{"bytes":98765,"sha256":"…","units":1},
 "dates":{"created":"1997-12-25T15:29:39","created_from":"fpx-capture-date"},
 "image":{"width":1152,"height":864,"resolution":5,"tiles":{"count":288,"decoded":288}},
 "jpeg":{"path":"lossless-join"},
 "metadata":{"found":["camera_model","capture_date"],"written":["Model","DateTimeOriginal"]}}
```

(Shown over several lines; the file is one.) `report_version` changes whenever a caller would need to change. Keys, in this order:

| Key | Meaning |
|---|---|
| `contract`, `tool`, `version` | the contract's version this report follows, the program's name, the crate's version |
| `input` | `bytes` and `sha256` (lower-case hex) of the bytes read |
| `result` | `"converted"` or `"refused"` |
| `refusal` | `null` when converted; else `{"code": …, "detail": …}`, `code` from [Refusal codes](#refusal-codes), `detail` the words of the stderr line after the code (never a name or text read from the file) |
| `output` | the bytes written: `bytes`, `sha256`, `units` (always 1: a photo); `null` on a refusal |
| `dates` | `created`: the photo's own date, `YYYY-MM-DDTHH:MM:SS` as the `Image Info` property set stores it (no zone: FlashPix gives none), and `created_from` `"fpx-capture-date"`; both `null` when the file has no capture date EXIF can hold *(Claude's call: no guess from the file system's times)*; the whole key `null` on a refusal |
| `image` | `width`, `height` of the photo; `resolution`: the number NNNN of the chosen `Resolution NNNN` storage (a place in FlashPix's full pyramid, not a count and not a rank); `tiles.count`: the tiles the chosen resolution's header lists; `tiles.decoded`: the tiles actually decoded, counted where it is done: by the join (its entropy data to coefficients) or by the pixel path (to pixels); when a JPEG join fails and the re-encode follows, the pixel path's count. A converted file has decoded every tile, so it equals `count`; the two differ only if a code path ever skipped one, which is what the field is evidence of *(Claude's call)*; a refusal has no `image`. `null` on a refusal |
| `jpeg` | `{"path": "lossless-join" or "re-encoded"}` for JPEG output ([Lossless JPEG](#lossless-jpeg-tile-join)); `null` for PNG and on a refusal |
| `metadata` | `found`: the date and camera fields read from the file's `Image Info`, by fixed name (`camera_model`, `capture_date`); `written`: the EXIF tags the output carries, in this order (`Model`, `DateTimeOriginal`, and `Software` when `--creator` gave a non-empty text; [Creator](#creator)). A field found and not written is a capture date EXIF cannot hold (a zero FILETIME, before 1970 or year 0). `null` on a refusal |

Strings: `"` and `\` are escaped, every control character U+0000 to U+001F is written `\u00XX`, nothing else (mdi-convert §5). A refusal's report holds nothing else: `output`, `dates`, `image`, `jpeg` and `metadata` are `null`.

**When it is written.** A converted file writes the output and the report as the one run above. A refused file (exit 3) writes the report alone, no output (mdi-convert §4.1: "A refused file writes no PDF; with `--report`, the report says why"). If that write fails the exit is that fault's (4 or 5), not 3. No report is written for exit 1 (a bug), 2, 4 or 5 *(Claude's call: mdi-convert writes none for them either, and the report's `input` is the bytes read: a file that could not be read has none)*. The report holds no name from the file; it is written only to the path the caller gave.

### Describe

`fpx-convert --describe` writes one JSON line on stdout and exits 0. It is fixed text compiled into the program (only `version` is the crate's), reads no file, and stands alone like `--version`: anything else with it, an option, a path or a second `--describe`, is exit 2; a stdout that cannot be written is exit 5 (mdi-convert spec 0001 §4.4; contract §3). RENEW runs converters as plugins that meet one contract and builds its screens from this line. The keys and their order are these (`<version>` stands for the crate's version):

```json
{"contract":1,"tool":"fpx-convert","version":"<version>","input":{"magic_hex":["d0cf11e0a1b11ae1"],"name":"FlashPix photo","extensions":["fpx"]},"output":{"extension":"jpg","name":"JPEG"},"convert_options":["--format","jpeg","--lossless-only"],"checks":[{"id":"P1","name":"Photo size","scope":"file","evidence":"report: image.width, image.height; renew: the JPEG's size (ImageIO)","fail":"the photo's size differs from the original"},{"id":"P2","name":"Date and camera kept","scope":"file","evidence":"report: metadata.found, metadata.written","fail":"the photo's date or camera was not kept"},{"id":"F1","name":"One photo","scope":"file","evidence":"report: output.units","fail":"the photo was not written"},{"id":"F2","name":"JPEG opens","scope":"file","evidence":"renew: the JPEG opens in ImageIO","fail":"the JPEG does not open"}]}
```

- `magic_hex` is the CFBF signature, `D0 CF 11 E0 A1 B1 1A E1`, in lower-case hex. It says only "a compound file" (a Word file has it too); that the file is FlashPix is the converter's own refusal, `not_flashpix` ([Refusal codes](#refusal-codes)), so RENEW finds a file by the magic and the converter refuses the ones that are not photos.
- `convert_options` is an optional key of the contract (being added to it, 2026-12-14): the options RENEW passes before the paths. Here the joined JPEG without a lossy fallback: a file the join cannot carry is refused (`not_joinable`), never re-encoded, which is RENEW's rule "nothing is replaced on a guess".
- `scope` is `file` for every check; `{page}` is not used. The checks' meanings are RENEW's DESIGN §4; the wording is the words a person reads *(Claude's call)*. P1 compares the report's `image.width` and `image.height` with the JPEG's size as ImageIO reads it; P2 the report's `metadata.found` with `metadata.written`; F1 `output.units` with 1; F2 is RENEW's own test that the JPEG opens.

### Exit codes

As the converter contract (lumento-renew `specs/CONVERTER-CONTRACT.md` §2) and mdi-convert spec 0001 §4.3:

| Code | Meaning | stderr |
|---|---|---|
| 0 | Converted | nothing |
| 1 | A bug: an internal error that should never happen (a join check of its own code, an encoder failing on checked input, a panic) | `fpx-convert: bug: <words>` |
| 2 | Usage error (a repeated option, too) | one line, `fpx-convert: usage: <the forms>`; `--help` prints the full text on stdout |
| 3 | Refused: the file cannot be converted, never a guess | `fpx-convert: <code>: <detail>` |
| 4 | The output path already exists (the `--report` path too) | `fpx-convert: <path>: already exists` |
| 5 | Cannot read the input or write the output (file system; stdin and stdout too) | `fpx-convert: cannot read <path>: <error>` or `cannot write <path>: <error>` |

Decided in this order: 2 (arguments) → 4 (the early check, the report path too) → 5 (reading the input) → 3 or 1 (converting, in memory; a refusal writes its report, when asked) → 4 or 5 (writing: the claim found existing or not ours is 4, anything else 5) → 0. One fault is one line: every control character in it (a newline in a path, too) is written `\u{..}`; a file left behind adds its own line after it. Nothing is written on stdout or stderr on success (`--help` and `--version` write to stdout; a stdout that cannot be written is exit 5).

## Reference sample

A gitignored sample in `test-media/`: a Kodak DC210 Zoom photo of December 1997, 1152×864 pixels, exactly one resolution level stored (named `Resolution 0005`), JPEG-tiled. Facts above were confirmed directly against this file, not just secondary sources. The measured numbers of the join (see [Lossless JPEG](#lossless-jpeg-tile-join)) are from five such samples, all of this shape. Real file names are not written in this repo.
