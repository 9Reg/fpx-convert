# fpx-convert — state

Always current, ≤ 60 lines, every line bracketed with its command or marked inferred. Rules in
`../claude/CLAUDE.md` § "State". Created 2026-10-02.

## Where `main` is

- A fresh public history from 2026-12-15 (9Reg): one first commit, the code of 0.2.0 unchanged, version `0.2.1`,
  licence `MIT OR Apache-2.0` [`grep ^version\|^license Cargo.toml`]. The step-by-step history and the releases
  0.1.0 to 0.2.0 are in the archive repo `fpx-convert-dev`; PR, branch and commit names below that start
  `fpx-21` to `fpx-28` are from there. Never push a branch of the archive, or of a clone made before 2026-12-15, here.

## Released

- `dist` at `83d1233`, tag `fpx-convert-0.2.1-421a052e44af`: macos-arm64 (36 entries), x86-64 and arm64 (35 each);
  binary sha256 macOS `e00117be…`, x86-64 `d4ea2d81…`, arm64 `ffb43d2f…` [`git ls-remote origin`,
  `packaging/BUILD_INFO.txt`, 2026-12-15]. Same JPEGs as 0.2.0 on the 5 samples (macOS binary).

## Next

- Nothing is under way. The first fix for a next release is C2 (below). To release: `scripts/build-release.sh` in the
  devcontainer image (`docker build -q .devcontainer`, `docker run` with the repo mounted), then `scripts/publish-dist.sh`.
- RENEW pulled 0.2.1 (its `renew-61/fpx-convert-0.2.1`), ONE too (its `chore/fpx-convert-0.2.1`, from 0.1.0).

## For ONE (already on `--stdin --stdout`, lumento `internal/images/fpx.go`; what 0.2.1 changes for it)

- In `--stdin --stdout --format jpeg` the output is now the **lossless join**: different bytes, about 17%
  smaller on the five samples, the same 1152×864 pixels, decodes in Go; colour differs by up to 32
  levels at old tile edges (blue; mean ~0.06). PNG output is byte-identical to 0.1.1. A bad input is
  exit 3 (was 1), an I/O error exit 5 (was 1), the stderr line has a code prefix
  [spec 0001 § Stdin/stdout mode, § Lossless JPEG; release review R4, R7].

## Filed, open

- F6: peak memory at the 2^26-pixel cap: the coefficient grid is ~6 B/px for 4:4:4 (`src/jpeg_join.rs`
  caps pixels, not bytes; grid in `empty_image`), plus the data stream copied while the original is
  alive (`src/parse.rs`, `.to_vec()`).
- F8 (review fpx-23): a panic during the write prints no `left behind` lines (`Drop` removes the files,
  its list is dropped); no panic site is reachable between the claim and the end of the write.
- N5 (re-check 2 of fpx-23): `fpx-convert --stdin --stdout < a.fpx >&-` (stdout closed) exits 0 and
  writes nothing: Rust's `Stdout` treats `EBADF` as success. ONE pipes stdout; `/dev/full` is exit 5.
- C2 (review fpx-27): a hostile camera model near 64 KiB overflows the JPEG APP1 segment: exit 1 ("bug")
  instead of exit 3; `--creator` reaches it sooner; in 4620df6 too. Cap the model where it is read
  (`src/propset.rs`, `src/parse.rs`) or refuse an EXIF over 65533 bytes as exit 3.
- C3/C5 (review fpx-27): `--help`/`--version` accept other flags (spec 0001 says they stand alone);
  the library takes `ConvertOptions::creator` unchecked (only the CLI calls `creator_is_valid`).
- F11: a file refused late is Huffman-decoded, then decoded again to pixels (`src/lib.rs`).
- B6: zig's compiler-rt puts `_memcpy/_memset/_memmove/_memcmp` into the macOS binary (reviewed, named in
  BUILD_INFO; spec 0002 § The macOS binary).
- Whether the capture date (FILETIME) written to `created` and EXIF is UTC or local time
  (`src/parse.rs`, `read_capture_metadata`; the report gives no zone).

## Waiting on 9Reg

- Nothing.
