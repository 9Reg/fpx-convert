# Lossless join build — progress (branch fpx-22/lossless-join)

Working file for the agent building the join; delete or fold into STATE when the branch merges.

## Done
- Spec 0001: "Lossless JPEG (tile join)" subsection, `--lossless-only` CLI section, exit code 3.
- Devcontainer image `fpx-dev` built; named volumes `fpx22-target` (target dir) and `fpx22-cargo`
  (cargo registry) used for builds.

- `src/jpeg_join.rs` (+ `src/jpeg_join/tests.rs`, 18 unit tests): parse, decode to coefficients,
  optimal Huffman (K.2), encode. `parse.rs` split into `parse()` → `ParsedFpx` (`decode()`,
  `tiled_jpeg()`, `exif()`). `lib.rs` `ConvertOptions`/`convert_with`; `main.rs` `--lossless-only`,
  exit 3, buffered output. `cargo clippy -D warnings` clean, `cargo test` 33+11+4 pass.
- `propset.rs`: pre-existing `chunks_exact(2)` lint (rustc 1.98 clippy) changed to `as_chunks`.

- Media test `tests/media_join.rs` run on the 5 files: 0 coefficient mismatches; numbers in
  `README.md` § Built. `sips` opens all 5 joined files at 1152 × 864.
- STATE line under Next.

## Next
- Commit (coordinator). Not done: a synthetic-FPX test of the CLI fallback path (`--format jpeg`
  on a non-joinable file re-encodes; with `--lossless-only` exits 3) — covered today only by
  `convert_with` logic and the `exit_code_for` unit test; `tests/error_paths.rs` shows how to
  build a CFBF fixture.

## Decisions (also marked *(Claude's call)* in the spec)
- Output Huffman tables: comp 0 → table 0, other comps → table 1.
- No restart markers in output; restart intervals in tiles are decoded.
- JFIF APP0 then EXIF APP1, as jpeg-encoder writes them.
- Pixel cap 2^26 before allocating the coefficient grid.
- Fallback to re-encode is silent; `--lossless-only` makes it exit 3.
- Output buffered in memory, written only on success (both modes).
