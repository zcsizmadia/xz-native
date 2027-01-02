# xz-native

**xz/liblzma 5.8.5, rewritten in Rust:** the same file format and the same
strictness on bad input, at liblzma's speed, without the C, the
build scripts or the memory-safety risk. Sibling of the C# library
[Lzma.Net](https://github.com/zcsizmadia/Lzma.Net).

[![CI](https://github.com/zcsizmadia/xz-native/actions/workflows/ci.yml/badge.svg)](https://github.com/zcsizmadia/xz-native/actions/workflows/ci.yml)
[![Fuzz](https://github.com/zcsizmadia/xz-native/actions/workflows/fuzz.yml/badge.svg)](https://github.com/zcsizmadia/xz-native/actions/workflows/fuzz.yml)
[![Miri](https://github.com/zcsizmadia/xz-native/actions/workflows/miri.yml/badge.svg)](https://github.com/zcsizmadia/xz-native/actions/workflows/miri.yml)
[![crates.io](https://img.shields.io/crates/v/xz-native)](https://crates.io/crates/xz-native)
[![docs.rs](https://img.shields.io/docsrs/xz-native)](https://docs.rs/xz-native)
[![MSRV](https://img.shields.io/crates/msrv/xz-native)](https://crates.io/crates/xz-native)
[![License](https://img.shields.io/crates/l/xz-native)](LICENSE)
[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/zcsizmadia/xz-native/badge)](https://scorecard.dev/viewer/?uri=github.com/zcsizmadia/xz-native)

> **Status:** stable since 1.0: only a major release breaks code (see
> [Stability](#stability)). Decoding of `.xz`, `.lzma` and `.lz` and
> encoding of `.xz` and `.lzma` are heavily tested; the encoder output is
> byte-identical to liblzma 5.8.5 for the same options. See the
> [roadmap](docs/PROPOSAL.md#milestones) and the
> [issues](https://github.com/zcsizmadia/xz-native/issues).

## Why xz-native

- **A supply chain you can audit.** The 2024 xz backdoor was hidden in C
  build scripts and binary test files. xz-native has no C code, no build
  scripts, no autotools and no binary test blobs in the library: one
  dependency-free crate, 0BSD, with OpenSSF Scorecard, cargo-deny and
  SHA-pinned CI.
- **Memory safety on untrusted input.** Decompressors parse hostile data.
  `unsafe` is limited to the SIMD and assembly modules and a few
  benchmarked hot-path reads, each with a safe fallback that the
  `portable` feature selects (no `unsafe` code runs then). Every push is
  fuzzed, and the results are compared with C liblzma on millions of
  mutated files.
- **Fast.** On x86-64, the fastest single-threaded XZ decompression of whole
  files among the Rust crates we measured (January 2027, AMD EPYC 7543), and
  faster than C liblzma 5.8.5 with its assembly decoder. Compared with liblzma
  it is also faster at multithreaded decompression, compression at the low
  presets, checksums and incompressible data. Not everywhere, though: see
  "Where others are faster" below. Two C references: liblzma configured like
  its own build (fast unaligned access, CLMUL CRC, assembly decoder), and
  older `liblzma-sys` builds (`xz2`, `liblzma`), which have neither of the
  first two. `liblzma-sys` 0.4.11 turns both on for x86-64, so there the first
  column applies. Machines, methods and full tables in
  [BENCHMARK.md](BENCHMARK.md):

  | xz-native speed / C liblzma (1.25x = 25% faster) | vs liblzma's own configuration (5.8.5; 5.8.4 for Windows) | vs older `liblzma-sys` (0.4.9, 5.8.4) |
  |---|---|---|
  | Decompression, single thread, Linux (one-shot) | 1.02-1.15x | 1.19-1.30x |
  | Decompression, single thread, Linux (streaming) | 1.00-1.12x | 1.17-1.28x |
  | Decompression, single thread, Windows (MSVC, no assembly; measured before 1.5.0) | 1.24-1.36x | 1.34-1.57x |
  | Decompression, multithreaded, Linux (one-shot, 4-32 threads) | 1.14-1.93x | 1.27-1.93x |
  | Decompression of incompressible data, Linux | 2.4x | 14x |
  | Compression, single thread, Linux, presets 0-1 | 1.33-1.55x | 1.40-1.71x |
  | Compression, single thread, Linux, presets 6-9e | 1.07-1.76x | 1.20-2.65x |
  | Compression, multithreaded, Linux | 1.38-1.52x at preset 1, 1.06-1.10x at 6 | 1.45-1.62x at preset 1, 1.26-1.30x at 6 |
  | CRC32 / CRC64, Linux (Zen 3) | 2.0x | 13-22x |

  These are synthetic text, binary and random data. On the real files of the
  Silesia corpus, xz-native decompresses 1.08x as fast as liblzma 5.8.5 at `-6`
  (1.26-1.28x for large files at `-9`) and compresses 1.33x as fast at `-1`,
  but only 1.01x at `-6` (0.84-1.19x depending on the file) and 1.03x at `-9`.

  Single-threaded decompression compared with other Rust crates, whole Silesia
  files at `-6`:

  | [rscodec](https://crates.io/crates/rscodec) 0.4.1 | [blazing-xz](https://crates.io/crates/blazing-xz) 0.2.0 | [lzma-turbo](https://crates.io/crates/lzma-turbo) 0.12.6 | [titanium-press](https://crates.io/crates/titanium-press) 0.2.0 | [lzma-rust2](https://crates.io/crates/lzma-rust2) 0.27 | lzma-rs, xz4rust, oxiarc-lzma |
  |---|---|---|---|---|---|
  | 1.05-1.06x | 1.06-1.07x | 1.09x | 1.26x | 1.87-1.91x | 2.8-3.0x |

  **Where others are faster:**

  - arm64 (measured on GitHub-hosted runners only): rscodec is level with
    xz-native on whole files and takes 6% less time for 64 KiB pieces. Against
    liblzma 5.8.5 there, xz-native is faster at decompression (1.48x on the
    Silesia files) and at most compression, but not for binary data at `-6`
    and `-9` on Linux (0.91-0.94x).
  - Small files on x86-64: rscodec is level with xz-native at 4 and 64 KiB.
  - Compression at `-6` and `-9`: lzma-turbo takes 18% and 9% less time, with
    1.8% larger files at `-6`. It doesn't write the same bytes as liblzma.
  - Compression with many threads: with 32 threads, titanium-press compresses
    at `-6` 2.3x as fast.
- **Drop-in compatible.** Matches liblzma 5.8.5's behavior, including which
  corrupt files it rejects and with which error. It's checked against xz's own
  test files, the `xz` CLI and differential tests with C liblzma. The encoder
  writes byte-identical output to liblzma for the same options.
- **Builds anywhere.** `cargo add` and done: no C compiler, simple
  cross-compilation, wasm, `no_std` + `alloc`, and no performance penalty
  with MSVC.
- **A Rust API.** One-shot functions, `std::io` readers, a push-style decoder
  without `std`, a seekable reader, multithreaded decoding, and `.lzma` and
  `.lz` support.

## Usage

```toml
[dependencies]
xz-native = "1"
```

The full API reference is on [docs.rs](https://docs.rs/xz-native); changes are in
[CHANGELOG.md](CHANGELOG.md).

```rust
let data = xz_native::decompress(&compressed)?;
let compressed = xz_native::compress(&data, 6)?; // like `xz -6`
```

Compression options follow liblzma: presets 0-9 (`| PRESET_EXTREME` for
`-e`), or any LZMA2 options, check, filter chain and Block size. Given all
input at once, the output is byte-identical to liblzma 5.8.5 (and to
`xz -T1`):

```rust
use xz_native::{BcjKind, Check, EncoderOptions, Filter};

let mut opts = EncoderOptions::preset(9 | xz_native::PRESET_EXTREME)?;
opts.check = Check::Sha256;
opts.filters = vec![Filter::bcj(BcjKind::X86)];
opts.block_size = 16 << 20; // like `xz --block-size=16MiB`
let compressed = xz_native::compress_with_options(&data, &opts)?;
```

Streaming with `std::io`:

```rust
use std::io::{BufReader, Read};

let file = std::fs::File::open("archive.tar.xz")?;
let mut reader = xz_native::XzReader::new(BufReader::new(file));
let mut out = Vec::new();
reader.read_to_end(&mut out)?;

let mut writer = xz_native::XzWriter::new(std::fs::File::create("out.xz")?, 6)?;
std::io::copy(&mut std::io::stdin(), &mut writer)?;
writer.finish()?;
```

Multi-Block files (`xz -T`) decode in parallel with `threads` (0 = one per
CPU), one-shot and streaming, with the same output and errors:

```rust
let opts = xz_native::DecoderOptions::new().threads(0);
let data = xz_native::decompress_with_options(&compressed, opts)?;
let reader = xz_native::XzReader::with_options(BufReader::new(file), opts);
```

Compression runs in parallel with `EncoderOptions::threads` other than 1,
one-shot and through `XzWriter`/`XzEncoder`, like `xz -T`: the input is cut
into Blocks (`block_size`, by default three times the dictionary size and
at least 1 MiB) that are compressed independently. The output is
byte-identical to liblzma's multithreaded encoder (and `xz -T2` and up)
whatever the thread count and write sizes:

```rust
let opts = xz_native::EncoderOptions::preset(6)?.threads(0);
let compressed = xz_native::compress_with_options(&data, &opts)?;
let writer = xz_native::XzWriter::with_options(std::fs::File::create("out.xz")?, opts)?;
```

If the output must stay one Block (like `xz -T1`) or the input is too small
for several, one-shot compression at presets 4-9 can search for matches on a
second thread: usually 1.1-1.9x faster, with the same output:

```rust
let opts = xz_native::EncoderOptions::preset(6)?.match_finder_thread(true);
let compressed = xz_native::compress_with_options(&data, &opts)?;
```

Random access to multi-Block files (`xz -T` or `xz --block-size`), decoding
only the Block that holds the position:

```rust
use std::io::{Read, Seek, SeekFrom};

let file = std::fs::File::open("archive.tar.xz")?;
let mut reader = xz_native::XzSeekableReader::new(file)?;
reader.seek(SeekFrom::Start(1 << 20))?;
let mut buf = [0u8; 4096];
reader.read_exact(&mut buf)?;
```

The push-style [`XzDecoder`](crates/xz-native/src/xz/stream.rs) and
[`XzEncoder`](crates/xz-native/src/xz/encoder.rs) work without `std`, like
`lzma_code` in liblzma.

Async readers and writers come with the `tokio` feature
(`xz_native::tokio`) or the `futures-io` feature (`xz_native::futures`, for
async-std, smol and `futures`). Without them the crate has no dependencies.
With threads, their workers do the coding and a poll that would wait for
them returns `Pending`, so the executor thread stays free; the push coders
offer the same as `poll_encode` and `poll_decode`.

```rust
use tokio::io::{AsyncReadExt, AsyncWriteExt};

let mut writer = xz_native::tokio::XzWriter::new(tokio::fs::File::create("out.xz").await?, 6)?;
writer.write_all(b"hello").await?;
writer.shutdown().await?; // ends the stream

let file = tokio::io::BufReader::new(tokio::fs::File::open("out.xz").await?);
let mut text = String::new();
xz_native::tokio::XzReader::new(file).read_to_string(&mut text).await?;
```

### Byte identity

Every encoder writes the same bytes as liblzma 5.8.5 given the same options
and the same sequence of calls:

- **Single-threaded** (`threads == 1`): identical when all input is given
  in one call, as the one-shot functions (`compress*`) do, and so to
  `xz -T1` on a file. When input arrives in pieces (`XzEncoder::encode`,
  `XzWriter`/`LzmaWriter` writes), the bytes depend on where the pieces
  end, as they do in liblzma; the data decodes the same either way.
- **Multithreaded** (`threads != 1` or `multithreaded`): identical to
  liblzma's multithreaded encoder (and `xz -T2` and up) for any thread
  count and any split of the input.
- Flushes (`Action::SyncFlush`, `FullFlush`, `FullBarrier`) and
  `update_filters` give liblzma's bytes for the same calls in the same
  places.

### Untrusted input

The decoders reject malformed data exactly as liblzma does, but a valid
file can still ask for a lot of memory or expand enormously. For input
you don't control:

- Set `DecoderOptions::memlimit` (the default is unlimited, as in
  liblzma): a dictionary above it is `Error::MemLimit` before it is
  allocated. `RawDecoder` has no limit; check `dict_size`
  yourself when it comes from the data (as in .7z or .zip headers).
- Bound the output: `decompress` and `decompress_with_options` grow their
  `Vec` as far as the data says. Decode into a fixed buffer
  (`decompress_to_slice`), or read through `XzReader` with
  `std::io::Read::take`.

### Migrating from `xz2` or `liblzma`

`xz_native::compat` mirrors those crates' `read`, `bufread` and `write`
modules (`XzDecoder`, `XzEncoder`, `new_multi_decoder`, `total_in`/`total_out`,
`finish`/`try_finish`), so switching is usually a change of import:

```rust
// use xz2::read::XzDecoder;
// use xz2::write::XzEncoder;
use xz_native::compat::read::XzDecoder;
use xz_native::compat::write::XzEncoder;
```

liblzma's low-level `stream::Stream` and `MtStreamBuilder` have no direct
equivalent; use `DecoderOptions` and `EncoderOptions` instead.

Two liblzma utilities aren't ported, since the library doesn't use them
itself: for `lzma_cputhreads()` use `std::thread::available_parallelism`,
and for `lzma_physmem()` a crate such as `sysinfo` (reading the total RAM
takes OS calls, which this crate avoids).

### Command line tool

`crates/xz-native-cli` builds `xz-native`, an `xz`-compatible command
(named so that it doesn't shadow the system `xz`). For the options it
supports it writes the same bytes as `xz` 5.8.5 and follows its defaults
and file handling (multithreaded by default, memory limits, suffixes,
`--keep`/`--force`/`--stdout`, `XZ_OPT`, exit statuses):

```sh
cargo install --path crates/xz-native-cli
xz-native -9e -T0 big.tar          # big.tar -> big.tar.xz
xz-native -dc big.tar.xz | tar x
```

It handles `-z`/`-d`/`-t`, presets and `-e`, `-T`, `-F auto|xz|lzma|lzip|raw`,
`-C`, `--block-size`, the `--memlimit` options, `-S`, `-k`, `-f`, `-c`,
`--single-stream`, `--ignore-check`, `-q`, `-v` (xz's progress indicator), `-Q`,
`--list` (with `-v`, `-vv` and `--robot`, the same output as `xz`), custom
filter chains (`--lzma1`, `--lzma2`, `--x86` and the other BCJ filters,
`--delta`, `--filters=`), `--block-list` with `--filters1..9`, and the `unxz`,
`xzcat`, `lzma`, `unlzma` and `lzcat` names, and `--files`/`--files0`.

## Supported

| Feature | Decode | Encode |
|---|---|---|
| `.xz` (multi-block, concatenated streams, padding) | yes | yes (byte-identical to liblzma) |
| Seekable `.xz` reading through the Index (`XzSeekableReader`, with multithreaded read-ahead) | yes | - |
| `.lzma` (LZMA_Alone) | yes | yes (byte-identical) |
| Raw LZMA1 / LZMA2 streams with filters (`RawDecoder`, `RawEncoder`, `xz --format=raw`) | yes | yes (byte-identical) |
| `.lz` (lzip, versions 0 and 1, concatenated members, trailing data) | yes | - |
| Presets 0-9 and extreme, all LZMA2 options (lc/lp/pb, dict size, fast/normal mode, nice_len, hc3/hc4/bt2/bt3/bt4, depth) | - | yes |
| Block splitting (`block_size`, sync and full flushes, full barriers) | - | yes |
| Filters: x86, ARM, ARM-Thumb, ARM64, PowerPC, IA-64, SPARC, RISC-V, Delta | yes | yes |
| Checks: None, CRC32, CRC64, SHA-256 | yes | yes |
| Multithreading (one-shot, streaming and seekable, `threads` options) | yes | yes (byte-identical to liblzma's multithreaded encoder) |
| Async (tokio, futures-io) readers and writers | yes | yes |

## How it's tested

A decompressor parses untrusted input, and this one claims liblzma's
behavior, so testing is layered:

| Layer | What it checks |
|---|---|
| **xz's own test suite** | Every `.xz`, `.lzma` and `.lz` file from xz 5.8.5's `tests/files`: good files must match `xz -dc`, bad ones must fail, and unsupported ones must fail with `Error::Options`. |
| **`xz` CLI interop** | Dozens of `xz` option sets (presets, `-e`, every check, lc/lp/pb, every BCJ filter, Delta, multi-Block and `-T4`, concatenated streams) over a corpus of text, binary, random, periodic and edge-size inputs. Each is decoded one-shot, streamed through 1-byte buffers, and through `XzReader` with 1-20 threads. |
| **Differential tests vs C liblzma** | Tens of thousands of mutated streams (bit flips, header damage, truncation, insertion), single- and multi-Block, `.xz`/`.lzma`/`.lz`. Ours and liblzma must agree on success or failure and produce identical output, across every decode path: one-shot, streaming, threaded. |
| **Strictness regressions** | Hand-built corruptions: chunk sizes off by one, non-canonical VLIs, Index record counts, reserved flags, Block size fields. Each must give the same error kind as liblzma. |
| **Encoder byte identity** | Our compressed output is compared byte for byte with C liblzma 5.8.5 (the version `liblzma-sys` bundles): single-threaded (presets 0-9 and extreme, every match finder, mode, `nice_len`, depth, lc/lp/pb, dictionaries from 4 KiB to 64 MiB, every check and filter chain, Block sizes, flushes, `.lzma`, and 150 random option sets) and multithreaded (1-20 threads, Block sizes from 1 byte, flushes and barriers), plus positions past 4 GiB. It is also compared with the `xz` CLI (`-T1`, `-T4`, `-T0`) on the interop corpus. All output must decode with both decoders. |
| **Fuzzing (CI)** | cargo-fuzz with libFuzzer: streaming vs one-shot consistency for `.xz` and `.lzma`, a differential target against C liblzma, and an encoder round-trip and byte-identity target. Runs 3 minutes per target on every push and PR, and 30 minutes nightly, with a persistent corpus seeded from xz's test files. |
| **Mutation testing** | [cargo-mutants](https://mutants.rs) over the validation code (`xz/`, `lzip.rs`, `seek.rs`, `filter/`, `alone.rs`, LZMA2). Every surviving mutant becomes a test or is documented as equivalent ([#22](https://github.com/zcsizmadia/xz-native/issues/22)). |
| **SIMD and assembly paths** | Each CRC/SHA kernel is compared with the portable code for every length 0-2100 at several alignments, and CI fails if a runner's SIMD paths aren't detected (`XZ_NATIVE_REQUIRE_SIMD`), so the comparison can't silently become generic against generic. The whole suite also runs with `--features portable`, which disables all SIMD and assembly and checks the decoder's hot-path reads, so no `unsafe` code runs. Hot-path `unsafe` has debug assertions that the CI-profile tests and the fuzzers run with. |
| **Miri** | On x86-64 and big-endian s390x. Every push and PR runs the tests of the `unsafe` code (checksums, decoder, match finder) and the xz test files, about 3 minutes; all unit tests, including the encoder, run after each merge that changes the library and weekly. |

**CI** (GitHub Actions, every PR, all required before merging to `main`):

- fmt, clippy with `-D warnings`, docs with `-D warnings`
- tests (SIMD and `portable`) on Linux x64/arm64, Windows x64/arm64 and macOS arm64, and on 32-bit Windows (i686)
- builds for `no_std` (thumbv7em), wasm32, i686 and aarch64
- MSRV (Rust 1.89)
- the four fuzz targets
- cargo-deny (RustSec advisories, licenses, sources)

The OpenSSF Scorecard and CodeQL watch the workflows themselves: actions are pinned by SHA and tokens are read-only.

## Versioning

The crate follows SemVer for its own API, and the build metadata names the
xz release whose behavior and encoder output it matches: `1.5.1+xz.5.8.5` is
release 1.5.1, compatible with xz 5.8.5. Depend on it as
`xz-native = "1"`; Cargo ignores the metadata. A major release (2.0) may
break code, a minor release (1.1) adds API or follows a new xz release,
and a patch release (1.0.1) fixes bugs. Git tags are `vX.Y.Z`.

### Stability

From 1.0, only a major release breaks code. What the promise covers:

- **The API**: everything public in `xz_native`, except the doc-hidden
  `__private` module. Enums, options and info structs are
  `#[non_exhaustive]`, so variants, options and fields can be added in
  minor releases: build options with `Default`, `preset` or the setters,
  filters with their constructors (`Filter::delta(4)?`), and match with `..`.
- **Output**: for the same options, the encoder writes the same bytes as
  the liblzma release in the build metadata (see
  [byte identity](#byte-identity) for when that holds). Following a new
  xz release that changes the output or liblzma's behavior is a minor
  release with new metadata (`1.1.0+xz.5.10.0`), never a patch.
- **Errors**: which [`Error`](https://docs.rs/xz-native/latest/xz_native/enum.Error.html)
  variant a failure returns follows liblzma's return code; a change that
  makes it match liblzma is a bug fix. The `Display` text may change.
- **Features**: `std` (default), `tokio` (tokio 1.x) and `futures-io`
  (futures-io 0.3) are stable; a new major version of either would come
  as a new feature beside the old one. `portable` turns off the
  CPU-specific code to test the fallbacks: it changes speed, never
  results, and isn't covered.
- **Rust version**: the minimum (1.89) is raised only in minor releases,
  and only to a release at least six months old.
- Not promised: whether types are `UnwindSafe` (the threaded coders hold
  thread handles), and performance.

Issues and pull requests in the upstream
[xz repository](https://github.com/tukaani-project/xz) are tracked
regularly. Fixes to liblzma's behavior, new test files and new filters are
followed in xz-native, and upstream performance work is re-measured in
[BENCHMARK.md](BENCHMARK.md). The current list is in
[#68](https://github.com/zcsizmadia/xz-native/issues/68).

## Development

```sh
git clone --recurse-submodules https://github.com/zcsizmadia/xz-native
cargo test --workspace --profile ci        # all tests (uses `xz` if installed)
cargo test -p xz-native --features portable # without SIMD paths
cargo bench -p xz-bench                     # vs lzma-rust2 and C liblzma
cargo bench -p xz-bench --features rscodec  # decoding also vs rscodec (Rust 1.101)
cargo +nightly fuzz run diff_liblzma        # in fuzz/
```

`third_party/xz` is the xz 5.8.5 source, used as the reference for porting and
for its test files. It is never compiled into this crate. C liblzma is used
only by the benchmark and fuzz crates, as a speed and behavior reference.

## License

[0BSD](LICENSE), the same as liblzma and Lzma.Net.
