# Changelog

All notable changes to xz-native. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate
follows [Semantic Versioning](https://semver.org/) for its own API, with the
xz release it matches as build metadata (`1.0.0+xz.5.8.4`). From 1.0, only
a major version breaks code; what the promise covers is in the README's
Stability section. Before 1.0, a minor version could change the API.

## [Unreleased]

### Changed

- One-shot decompression with threads starts with the Blocks that take longest,
  so that the threads finish at about the same time. On Linux x86-64 (EPYC
  7543), the Silesia files as one input in 4 MiB Blocks take 15% less time with
  8 threads, 33% with 16 and 30% with 32 (#258).
- Decompression on arm64 is faster, with assembly for the decoder's bit trees
  like on x86-64. On Linux (Neoverse N2), the Silesia files at `-6` take 13%
  less time and 64 KiB pieces 16% (#257).

## [1.5.1+xz.5.8.5]

Still compatible with xz/liblzma 5.8.5. Decompression is faster, and a
slowdown with many threads on Linux since 1.4.0 is fixed. No API changes; the
compressed output is unchanged.

### Changed

- Decompression is faster. On Linux x86-64 (EPYC 7543), the Silesia files at
  `-6` take 5-6% less time than with 1.5.0, with one-shot decoding and when
  streaming, the large ones at `-9` 5-6% less too, and files of 4 and 64 KiB
  about 3% less (#245).
- On Linux, one-shot decompression with many threads is faster again for
  files with Blocks of up to 4 MiB: 9% with 16 threads and 30% with 32 (EPYC
  7543, 1 MiB Blocks). Since 1.4.0 it had been slower than before. Each
  thread uses up to 4 MiB more memory for it (#253).

## [1.5.0+xz.5.8.5]

Still compatible with xz/liblzma 5.8.5. Decompression is faster: many small
files with the push decoder, which can now be reused for the next file, and
on x86-64 also data that compresses badly. The compressed output is
unchanged. On Linux x86-64 (EPYC 7543), the Silesia files take 3-5% less
time than with 1.4.0, 4 KiB files 8% less with one-shot decoding and 69%
less with a new `XzDecoder` for each.

### Added

- `XzDecoder::reset`: starts over with a new file and keeps the dictionary's
  memory, for decoding many files with one decoder (#244).

### Changed

- `XzDecoder` and the readers keep the dictionary's memory from one Block or
  Stream to the next instead of allocating it again, until they are dropped
  (#244).
- Streaming decoders zero their dictionary step by step as the output fills
  it. Before, a small file that declares a large dictionary, as `xz -6` files
  do, often paid for zeroing all of it: on Linux x86-64 (EPYC 7543), a new
  `XzDecoder` for each 4 KiB file is about 3x faster (#244).
- Decoding on x86-64 is faster on data that compresses badly: literals after
  a match no longer wait for a table load at every bit. On Linux (EPYC 7543),
  the Silesia files take 3% less time on average, and up to 8% less
  (`x-ray`); text is unchanged within the noise (#247).
- Decoding is faster on small files and on data that is mostly literals: the
  decoder fills its probabilities once instead of three times, keeps the
  previous byte in a register, and finishes each LZMA2 chunk in its fast loop.
  On Linux x86-64 (EPYC 7543), one-shot decoding of 4 KiB files takes 3-4%
  less time on average (#250).

## [1.4.0+xz.5.8.5]

Still compatible with xz/liblzma 5.8.5. One-shot compression can use a
second thread for one Block, compression on AArch64 is faster, and so are
`decompress_to_slice` and one-shot decompression with threads. The
compressed output is unchanged.

### Added

- `EncoderOptions::match_finder_thread`: one-shot compression can search for
  matches on a second thread, which helps with one large Block, where
  `threads` can't. The output is the same. At presets 6 and 9, a 37 MiB mix
  of source code and a shared library compresses about 1.4x faster on
  Windows x86-64 (i7-12800H) and 1.3-1.6x on Linux x86-64 and arm64
  (GitHub-hosted CI runners). At preset 6 on those runners, synthetic text
  gains 1.4-1.5x, binary 1.1-1.3x and random data 1.6-1.9x. Off by default;
  ignored at presets 0-3 and by the streaming encoders (#239).

### Changed

- Compression on AArch64 is faster: the match finders now prefetch there
  too, as on x86-64. On Linux arm64 (GitHub-hosted runners), text and binary
  are 11-32% faster at presets 6-9e and random data 2.2-2.7x; presets 0-3
  gain 0-12% on text and binary and 24-56% on random data. The output is
  unchanged (#233).
- `decompress_to_slice` decodes straight into the slice instead of through
  the streaming decoder: about 6x faster on incompressible data, and with 8
  threads 6-8x on multi-Block files, including those without sizes in their
  Block Headers. It no longer allocates a dictionary. The results and errors
  are unchanged. On error, the contents of the slice are unspecified, and a
  slice that is too small can take up to twice as long to be reported (#234).
- `decompress_into` and `decompress` with threads decode each Block in place,
  without a buffer per thread and a copy: 1.2-1.3x faster on
  incompressible data with 8 threads (#234).

## [1.3.1+xz.5.8.5]

Still compatible with xz/liblzma 5.8.5. Faster compression at presets 0
and 1 and of incompressible data; no API or output changes.

### Changed

- Compression of text and binary data is 2-4% faster at presets 0 and 1
  (no `memcmp` calls for a few bytes), and incompressible data is 10-15%
  faster at preset 6 and 4-6% at 9 and 9e, where the BT4 match finder now
  also prefetches the first tree node of the next position (x86-64). The
  output is unchanged (#229).

## [1.3.0+xz.5.8.5]

Still compatible with xz/liblzma 5.8.5. A reusable MicroLZMA encoder for
many blocks, `XzSeekableReader` decoding ahead on worker threads, and a
fix to the threaded encoder's memory usage, found once the tests linked
C liblzma 5.8.5 (`liblzma-sys` 0.4.10) instead of 5.8.4.

### Added

- `MicroLzmaEncoder`: MicroLZMA for many blocks, keeping the window and
  the match finder's tables between them, like liblzma's encoder reused
  on one stream (erofs-utils). Each block is a new stream, byte-identical
  to `microlzma_encode` and liblzma. 1 MiB of text in 4 KiB blocks at
  preset 6 compresses 4.4x faster than with `microlzma_encode` with an
  8 MiB dictionary (5.6 against 1.3 MiB/s; liblzma 4.4) and 1.7x faster
  with 64 KiB (11.5 against 6.9 MiB/s; liblzma 8.4) on Windows x86-64
  (#220).
- `XzSeekableReader` uses `DecoderOptions::threads`: reading in order
  decodes the next Blocks on worker threads, up to `2 * threads` ahead
  within `memlimit_threading`, also when their Block Headers don't store
  their sizes (single-threaded `xz --block-size`), which the streaming
  readers can't decode in parallel. Output and errors are the same as
  without threads. 64 MiB of text in 1 MiB Blocks, read through a 1 MiB
  buffer, reads at 2.2 GB/s on 32 threads of the EPYC 7543 (19.6x one
  thread; one-shot decoding gets 2.3-2.7 GB/s), 6.1x faster on 8 threads
  of an i7-12800H (#96).
- `profile_decode` (xz-bench): `seekable` mode, `XZ_PROBE_UNSIZED` and
  `XZ_PROBE_SINK`.

### Changed

- `XzSeekableReader::with_options` rejects more than 16384 threads with
  `Error::Options`, like the other decoders (it used to ignore `threads`).

### Fixed

- `EncoderOptions::encoder_memusage` with threads was 8 bytes below
  liblzma 5.8.5's `lzma_stream_encoder_mt_memusage()`: 5.8.5 added a field to
  the multithreaded encoder's state. The tests now link liblzma 5.8.5
  (`liblzma-sys` 0.4.10), which caught it; they linked 5.8.4 before.

## [1.2.0+xz.5.8.5]

Compatible with xz/liblzma 5.8.5 (released 2026-12-03, #205). Ports its
two security fixes that apply here, its faster x86 BCJ filter and its hash
bucket prefetching, and the CLI's cgroup v2 memory limit. The encoder
output is byte-identical to liblzma 5.8.5's; it differs from 5.8.4's only
where 5.8.4 wrote invalid LZMA2 data. The `third_party/xz` reference and
the xz test files are 5.8.5. `XZ_VERSION` is `"5.8.5"` and
`XZ_VERSION_NUMBER` `50080052`.

The other 5.8.5 fixes don't apply: there is no way to reinitialize a
coder (its threaded encoder and memory-accounting fixes), the threaded
decoder already reported the right memory usage after `Error::MemLimit`
(now tested, #209), and `.lzma` files with a known size and an end marker
already decoded in any split (tukaani-project/xz#260).

### Fixed
- LZMA2 encoder: a chunk that didn't compress could be stored as one
  uncompressed chunk larger than 64 KiB when the encoder had read ahead,
  which writes invalid LZMA2 data; with a dictionary under 64 KiB the
  window also might not hold all of it. Ported from liblzma 5.8.5
  (GHSA-vhhh-g38j-pr8q): such a run becomes two uncompressed chunks, and
  the window keeps 64 KiB plus the read-ahead of history. No input is known
  to trigger it; other output is unchanged (#205).
- x86 BCJ filter: in one buffer over 4 GiB (`BcjKind::X86.encode` and
  `decode`), a candidate 2^32 + n bytes after a skipped one was handled as
  if it were n bytes after it, which converted it differently than the
  same data in pieces, or never returned. Ported the revised filter of
  liblzma 5.8.5 (GHSA-6237-3fq8-r2hg); output for smaller buffers is
  unchanged (#205).

### Changed
- The x86 BCJ filter is about 20% faster (it checks five bytes per step
  when looking for E8/E9, as liblzma 5.8.5 does).
- Encoding at presets 4-9 (binary tree match finders) prefetches the hash
  buckets four positions ahead, including the 3-byte one, as liblzma 5.8.5
  does: up to ~40% faster on poorly compressible data at -9, ~1% on text.
  BT3 now prefetches too. Output is unchanged (#205).
- CLI on Linux: the physical RAM, and with it the default memory budget of
  the threads (a quarter of it), is capped at the cgroup v2 `memory.max`
  of the process's control group and its parents, as in xz 5.8.5, so the
  default fits a container's limit (#205).

## [1.1.0+xz.5.8.4]

Still compatible with xz/liblzma 5.8.4. New non-blocking `poll_*` methods
for the multithreaded coders, so the async adapters no longer block the
executor; faster multithreaded decoding of input fed in chunks. Existing
code is unaffected: the methods added to the sealed `PushEncoder` and
`PushDecoder` traits can't break implementations outside the crate.

### Added
- `XzEncoder::poll_encode`, `XzDecoder::poll_decode` and
  `AutoDecoder::poll_decode`, also on the `PushEncoder` and `PushDecoder`
  traits: where the multithreaded coder would wait for a worker, they
  return `Poll::Pending` and the worker wakes the task when it finishes a
  Block (#90). The tokio and futures-io readers and writers use them, so
  with threads they no longer block the executor thread while the workers
  compress or decompress. Single-threaded coders always return `Ready`.

### Changed
- Single-threaded decoding on x86-64: the range decoder's assembly reads
  the input at base plus index, so the decode loop no longer converts the
  input position to a pointer and back around every bit tree. Text decodes
  0.7-1.2% faster on the EPYC 7543; binary is unchanged (#183).

### Fixed
- Multithreaded decoding through `XzDecoder` and `AutoDecoder` (and so
  `AutoReader` and `xz-native -d` with the default `--format=auto`) fed in
  chunks: a call that consumed input no longer waits for the next Block
  before returning, so parsing keeps the workers busy instead of running
  the Blocks about one at a time. `xz-native -dc -T0` on 200 MiB in 9
  Blocks: 0.73 s to 0.45 s, even with xz 5.8.4 (#190).

## [1.0.2+xz.5.8.4]

Still compatible with xz/liblzma 5.8.4. A faster decoder on Linux; the API
is unchanged.

### Changed
- Faster multithreaded one-shot decompression on Linux: the output, and
  the dictionary of a new streaming decoder, ask for transparent huge pages
  before they are first written (`madvise(MADV_HUGEPAGE)`, as the match
  finder does since 1.0.0). The kernel then faults fresh memory in 2 MiB at
  a time instead of 4 KiB, which at many threads cost as much as the
  decoding: on an EPYC 7543, 64 MiB decodes 13% faster with 8 threads,
  17-18% with 16 and 23-28% with 24-32, and 16 threads are now ahead of
  liblzma's multithreaded decoder (#179). Single-threaded decoding gains
  only where page faults dominate, such as one-shot decoding of large,
  poorly compressible data (64 MiB: 1.5 to 5.8 GiB/s); its decoding loop
  is unchanged.

## [1.0.1+xz.5.8.4]

Still compatible with xz/liblzma 5.8.4. Documentation only; the code is
unchanged.

### Fixed
- The README's status line still said "early development, not yet 1.0";
  it now says the crate is stable since 1.0 and links the Stability
  section (#175).

## [1.0.0+xz.5.8.4]

Still compatible with xz/liblzma 5.8.4. The first stable release: from
here on, only a major release breaks code (README, Stability). The last
breaking changes settle the API for that promise: non_exhaustive variants
with checked constructors, one enum for unsupported checks, and no
silently ignored threads without `std`. Compression at presets 6-9e is
10-13% faster on Linux.

### Changed
- Faster compression on Linux: the match finder asks for transparent huge
  pages for its tables (`madvise(MADV_HUGEPAGE)`, x86-64 and AArch64; not
  with `portable`). Where the kernel's THP mode is `madvise` (Ubuntu's and
  Debian's default) presets 6-9e compress 10-13% faster on an EPYC 7543,
  as the binary tree search misses the TLB 90% less often; small inputs
  are no slower. The output is unchanged (#94).
- The variants `Filter::Lzma2`, `Filter::Delta`, `Filter::Bcj`,
  `RawMethod::Lzma1Ext` and `Check::Unsupported` are `#[non_exhaustive]`,
  so invalid values can't be built outside the crate and fields can be
  added later. Build them with `Filter::lzma2`, `Filter::delta` (distance
  1-256), `Filter::bcj`, `Filter::bcj_with_start_offset` (aligned start
  offset; both checked ones return `Error::InvalidOptions`) and
  `RawMethod::lzma1_ext`; `Check::Unsupported` comes only from
  `Check::from_id`. Patterns need `..` (`Filter::Delta { distance, .. }`,
  `Check::Unsupported { id, .. }`) (#156).
- Without the `std` feature, `EncoderOptions::threads` other than 1 or
  `multithreaded` is `Error::InvalidOptions` instead of being ignored:
  the single-threaded output would change once another crate in the
  build turned `std` on (#156).
- `decompress_streaming`, a test helper hidden from the docs, moved to
  `xz_native::__private`, which isn't covered by SemVer (#156).
- `DecoderOptions::unsupported_check` (`UnsupportedCheck::Ignore`,
  `Report` or `Fail`) replaces the two flags `fail_on_unsupported_check`
  and `tell_unsupported_check`, which allowed four combinations for three
  behaviors. `Ignore` is the default, as before (#156).

### Fixed
- `RawEncoder` (and `compress_raw`) overflowed the stack in unoptimized
  builds on Windows: the LZ encoder was moved through the stack before
  being boxed (#156).
- Threaded decoding: `set_memlimit` below the cost of a Block already
  parsed ahead panicked (`assertion failed: paused`) once the Blocks in
  flight were out; that Block is now decoded on the calling thread. Block
  Headers whose sizes add up past `u64::MAX` (with an unlimited
  `memlimit_threading`) overflowed the in-flight accounting (#156).

## [0.4.0+xz.5.8.4]

Still compatible with xz/liblzma 5.8.4. New APIs that close the remaining
gaps with liblzma (filter strings, Filter Flags, changing filters
mid-stream, MicroLZMA, one-shot BCJ, progress, `LZMA_TELL_UNSUPPORTED_CHECK`
and `LZMA_FAIL_FAST`, the version constants) and the `xz-native` command
line tool. Existing behavior is unchanged: the new decoder options are off
by default.

### Added
- `DecoderOptions::fail_fast`, like liblzma's `LZMA_FAIL_FAST`: with
  threads, an error is reported as soon as it is found, without first
  returning the output before it (#103).
- MicroLZMA like liblzma's `lzma_microlzma_encoder()` and
  `lzma_microlzma_decoder()` (as EROFS uses it): `microlzma_encode` packs
  as much input as fits into a fixed-size output, and `microlzma_decode`
  decodes with an exact or a smaller uncompressed size. Byte-identical
  to liblzma (#103).
- One-shot BCJ conversion like liblzma's `lzma_bcj_x86_encode()` (and the
  ARM64 and RISC-V ones): `BcjKind::encode` and `BcjKind::decode`, for
  every instruction set (#103).
- `XZ_VERSION` and `XZ_VERSION_NUMBER`: the xz/liblzma release the crate
  matches, as `LZMA_VERSION_STRING` and `LZMA_VERSION` (#103).
- Filter strings like liblzma's `lzma_str_to_filters()` and
  `lzma_str_from_filters()`: `RawOptions::from_filter_str` (and
  `from_xz_filter_str` without LZMA1) parse the `xz --filters=` syntax with
  liblzma's error messages and positions (`FilterStringError`), and
  `RawOptions::to_filter_string` writes a chain with the options for the
  encoder, the decoder or none, in liblzma's layouts
  (`FilterStringFormat`) (#101).
- `FilterStringFormat::list_filters` lists the filters and their options
  like liblzma's `lzma_str_list_filters()` (#101).
- `DecoderOptions::tell_unsupported_check`, like liblzma's
  `LZMA_TELL_UNSUPPORTED_CHECK`: a Stream with a check type that can't be
  verified gives `Error::UnsupportedCheck` once, and decoding goes on with
  the next call or read (`XzDecoder`, `AutoDecoder` and the readers, with
  and without threads) (#105).
- Filter Flags like liblzma's `lzma_filter_flags_encode()` and
  `lzma_filter_flags_decode()`: `Filter::flags` and `Filter::from_flags`,
  with liblzma's bytes and errors (#101).
- Changing filters mid-stream like liblzma's `lzma_filters_update()`:
  `XzEncoder::update_filters` sets the filter chain and LZMA2 options for
  the next Block (after a full flush or barrier, or before any input),
  and lc/lp/pb within a Block after a sync flush (single-threaded). The
  output is byte-identical to liblzma for the same calls, single-threaded
  and multithreaded (#97).
- `xz-native`, an `xz`-compatible command line tool (`crates/xz-native-cli`,
  not on crates.io yet): compress, decompress and test .xz, .lzma and .lz
  with xz 5.8.4's options, defaults, memory limit handling, file handling
  and exit statuses, writing the same bytes as `xz` (#14).
- `EncoderOptions::multithreaded`: the multithreaded encoder with exactly
  one thread, like `xz -T+1` and liblzma's `lzma_stream_encoder_mt()` with
  one thread (`threads == 1` alone still selects the single-threaded
  encoder). `xz-native` uses it instead of running two threads (#123).
- `xz-native --list` (`-l`, `-v`, `-vv`, `--robot`): the same output as
  `xz --list`, from `XzSeekableReader`'s Stream and Block tables (#123).
- Progress like liblzma's `lzma_get_progress()`: `progress()` on
  `XzEncoder`, `XzDecoder`, `AutoDecoder`, `XzWriter`, `XzReader` and
  `AutoReader`, with `total_in`/`total_out` on the push coders. With
  threads it counts what the workers have actually encoded or decoded
  (decoding by whole Blocks), for progress bars and throughput metrics
  (#126).
- `xz-native` custom filter chains: `--lzma1=`, `--lzma2=`, `--x86` and the
  other BCJ filters, `--delta` and `--filters=` strings, with xz's rules
  for presets and chains and its error messages (#123).
- `xz-native --block-list` with `--filters1..9`: Block sizes and a filter
  chain per Block, changed with `XzEncoder::update_filters`, the same
  output as `xz` single-threaded and multithreaded (#123).
- `xz-native -v`: xz's progress indicator, a line redrawn every second
  on a terminal and a summary per file otherwise, from `progress()` (#123).
- `xz-native --format=raw`: raw LZMA1/LZMA2 streams with the command line
  filter chain (or the preset, with xz's warning), as `xz -F raw` writes
  and reads them (#123).
- `xz-native --files`/`--files0`: file names from a file or standard input,
  newline or NUL separated, with xz's rules and errors (#123).
- `xz-native --flush-timeout=MS`: when compressing standard input, a sync
  flush after MS milliseconds without input, so that the data so far can be
  decompressed (LZMA2 and Delta only, single-threaded, as in xz; also on
  Windows, where xz ignores it), also with `--block-list` (#123).
- `xz-native -vv`: xz's debug lines, the filter chain with all its options,
  the thread count and the memory needed for compressing and decompressing
  (#123).
- `xz-native -d` writes sparse files: blocks of zeros become holes, as in xz
  (not on Windows); `--no-sparse` turns it off. Standard output gets holes
  too when it is a regular file written at its end, with O_APPEND (`>>`)
  cleared while writing and put back after, as xz does (#123).
- `xz-native` signals like xz: Ctrl-C (SIGINT) or SIGTERM stops at the next
  chunk, removes the partial output and ends with the signal; SIGUSR1 (and
  SIGINFO on the BSDs and macOS) prints the progress. The CLI uses
  `signal-hook` for this; the library still has no dependencies (#123).
- `xz-native --info-memory` (and with `--robot`), and `-h`/`-H` split into
  the basic and the long help like xz's (#123).
- `xz-native --filters-help`: the filter string syntax and the filters
  with their options, as xz shows them (#123).
- `xz-native -d`/`-t` warns about an unsupported check type once per
  Stream and goes on, as xz does (not with `--ignore-check`) (#105).
- `xz-native` keeps its default thread memory budget 64 MiB below the
  data and address space limits (`ulimit -d`/`-v`), as xz does (#123).

## [0.3.0+xz.5.8.4]

Still compatible with xz/liblzma 5.8.4. New APIs that close gaps with
liblzma (format detection, preset dictionaries, LZMA1EXT, filter
properties, fixed buffers, encoder memory usage, a threading memory limit)
and faster compression at presets 6-9e. One change is visible to callers:
`LzmaDecoder` reports a short non-.lzma input as `Error::Format` (see
Changed).

### Added
- Format detection like liblzma's `lzma_auto_decoder`: `AutoDecoder`
  (push), `AutoReader` (`std::io` and async) and
  `decompress_auto[_with_options]` decode .xz, .lzma or .lz with
  `DecoderOptions` (memory limit, threads for .xz, concatenation), and
  report the `Format`. The `compat` readers' `new_multi_decoder` uses it
  (#100).
- Filter properties as .7z and .zip store them: `Filter::id`,
  `Filter::properties` and `Filter::from_properties`, and the 5-byte LZMA1
  properties `LzmaOptions::lzma1_properties` and
  `LzmaOptions::from_lzma1_properties`, equal to liblzma's
  `lzma_properties_encode` and `lzma_properties_decode` (#101).
- Preset dictionaries for raw LZMA1/LZMA2 streams:
  `RawEncoder::with_preset_dict` and `RawDecoder::with_preset_dict`
  (liblzma's `preset_dict`). Small inputs similar to the dictionary
  compress much better; the output is byte-identical with liblzma's (#95).
- One-shot functions into a caller's buffer: `compress_to_slice`,
  `compress_with_options_to_slice`, `decompress_to_slice` and
  `decompress_with_options_to_slice`, with `Error::BufferTooSmall` when it
  doesn't fit, and `compress_bound`, equal to liblzma's
  `lzma_stream_buffer_bound` (#106).
- Encoder memory usage: `EncoderOptions::encoder_memusage` and
  `RawOptions::encoder_memusage`, equal to liblzma's
  `lzma_raw_encoder_memusage`, `lzma_easy_encoder_memusage` and, with
  threads, `lzma_stream_encoder_mt_memusage` (64-bit figures), for
  choosing a preset or thread count under a memory limit (#99).
- `RawMethod::Lzma1Ext`: LZMA1 with a known size and an optional end
  marker, like liblzma's `LZMA_FILTER_LZMA1EXT` (.7z and .zip payloads),
  byte-identical with it (#102).
- `DecoderOptions::memlimit_threading`, like liblzma's `memlimit_threading`:
  the memory decoding with threads may use (default 2 GiB, 512 MiB on
  32-bit); above it, fewer threads, down to one, never an error.
  `memlimit` stays the limit that fails (#104).

### Changed
- `LzmaDecoder` checks the .lzma properties byte as soon as it arrives,
  like liblzma: a short input that isn't .lzma is `Error::Format` instead
  of `Error::Truncated` (#100).
- The C liblzma reference in xz-bench is built with its lzip decoder in
  `lzma_auto_decoder` (`HAVE_LZIP_DECODER`, on in liblzma's own builds;
  `liblzma-sys` leaves it out) (#100).
- Compression at presets 6-9e is 4-7% faster on the EPYC 7543 (and 10-18%
  on a laptop i7): the match finders prefetch the next position's hash
  bucket, as proposed upstream in tukaani-project/xz#247. The output is
  unchanged (#94).

## [0.2.0+xz.5.8.4]

Still compatible with xz/liblzma 5.8.4. Some changes below change behavior
that callers can see (which errors are returned and when, constructor
return types, removed exports), hence a minor version.

### Added
- `XzDecoder` decodes with threads: `DecoderOptions::threads` now applies
  to the push API and the async `XzReader`, like
  `lzma_stream_decoder_mt`, and goes on after `Error::MemLimit` once the
  limit is raised, as without threads. The threaded `std::io::XzReader`
  now returns the Blocks already decoded when its input returns
  `WouldBlock` (#58).
- `XzSeekableReader::streams()`, `blocks()` and `block_details(i)`: the
  Stream and Block tables of `xz --list -vv` (offsets, sizes, checks,
  padding, and from the Block Header its size, stored sizes, filter chain,
  memory usage and check value) (#59).
- Async readers and writers: `xz_native::tokio` (feature `tokio`) and
  `xz_native::futures` (feature `futures-io`), with `XzReader`,
  `LzmaReader`, `LzipReader`, `XzWriter`, `LzmaWriter`, and generic
  `Reader`/`Writer` for any push decoder or encoder (#14).
- `memusage()`, `memlimit()` and `set_memlimit()` on `XzDecoder`,
  `LzmaDecoder` and `LzipDecoder` (`lzma_memusage`, `lzma_memlimit_get`,
  `lzma_memlimit_set`): after `Error::MemLimit`, `memusage()` says how much
  memory is needed, and raising the limit and calling `decode` again
  continues. The readers have `memusage()` for error messages (#57).
- `Error::Usage` for unsupported uses of the API, liblzma's
  `LZMA_PROG_ERROR` (#57).
- `decoder_mut()` on the async readers, to raise the memory limit after
  `Error::MemLimit` and continue (#72).
- `PushDecoder` and `PushEncoder`: sealed traits implemented by every
  push decoder (`XzDecoder`, `LzmaDecoder`, `LzipDecoder`, `RawDecoder`)
  and encoder (`XzEncoder`, `LzmaEncoder`, `RawEncoder`), for code generic
  over the format (#56).

### Changed
- `Error::MemLimit` from a push decoder now comes from a call that consumed
  nothing: the progress made before the limit was hit is returned first, as
  `Ok` (#57).
- Encoder actions that liblzma rejects with `LZMA_PROG_ERROR` return
  `Error::Usage` instead of `Error::InvalidOptions`: flushes on the `.lzma`
  encoder, `SyncFlush` on the multithreaded encoder, and full flushes on
  the raw encoder (#57).
- Decoder: no per-byte history bookkeeping and no bounds checks per literal
  (#61): 2% fewer instructions and 4% fewer branches.
- Push decoders (`XzDecoder`, `LzmaDecoder`, `LzipDecoder`, `RawDecoder`)
  return the output produced before an error first, as `Ok`, and the error
  from the next call, like liblzma. With truncated input and `finish`, the
  data before the cut is returned before `Error::Truncated` (#71).
- Errors are final: after an error, the push decoders and encoders return
  it from every later call, except `Error::MemLimit` and
  `Error::Truncated` (#71).
- Encoders check the sequence of actions like liblzma: once a flush or
  `Finish` has started, every call must pass the same action and the rest
  of the same input until `Status::StreamEnd`, otherwise `Error::Usage`.
  The `.lzma` encoder rejects flushes before writing anything (#71).
- `XzWriter::new`/`with_options` and `LzmaWriter::new`/`with_options`
  return `xz_native::Result`, like the async writers and push encoders
  (`?` still converts to `io::Error`) (#72).
- `XzWriter` and `LzmaWriter` don't finish the stream when dropped during
  a panic, so an interrupted stream stays detectably incomplete, as with
  `compat::write::XzEncoder` (#72).
- `compat::write::XzEncoder::flush` is a full flush, as in `xz2`, so it
  also works with the multithreaded encoder (#72).
- `compat::{read, bufread}::XzDecoder::new_multi_decoder` also decodes
  .lzma and .lz, detected from the first byte, like `xz2`'s auto decoder
  (#72).
- `memusage()`, `RawOptions::decoder_memusage()` and the memory limit
  checks use liblzma's figures (64-bit): the dictionary size plus the
  decoder state, so a limit accepts and rejects the same files as
  liblzma (#75). On x86 and x86-64 they include the 32 bytes liblzma's own
  builds reserve for their SSE2 dictionary copy, matching the `xz` CLI's
  `--memlimit-decompress` (#85).
- The `portable` feature also replaces the decoder's unchecked input and
  probability reads with checked ones, so no `unsafe` code runs (#75).
- `LzmaProps` is no longer public (no public API used it) (#75).
- Threaded decoding rejects more than 16384 threads with `Error::Options`,
  like `lzma_stream_decoder_mt` (#74).
- One-shot decoding with `concatenated(false)` ignores the input after the
  first Stream, like `xz --single-stream` and the readers; it was an error
  (#73).
- Decoding on x86-64 is 2-3% faster: the align bits of long distances
  use a port of liblzma's `rc_bittree_rev4` assembly (#81).
- Compression at the slow presets prices long matches faster: preset 9e
  on binary data is 6% faster, as fast as liblzma (#88).

### Fixed
- One-shot decoding (`decompress`, `decompress_into`, the threaded
  variants and the threaded `XzReader`) rejects matches that reach further
  back than the LZMA2 dictionary size in the Block Header, like liblzma
  and the streaming decoder (#70).
- `decompress_into` keeps the caller's buffer, and its contents, when a
  Block is corrupt; it was replaced with an empty `Vec` (#70).
- Threaded one-shot decoding no longer allocates the output size claimed
  by the Index before any Block is verified: implausible sizes, and
  allocations that fail, go to the single-threaded decoder. A small
  crafted file could abort the process (#70).
- Calling `XzDecoder::decode` (or reading from `XzReader`) again after an
  error could panic, or accept a Block whose check didn't match. `Run`
  after `Finish` made the raw LZMA2 encoder write data after its end
  marker, and the `.xz` encoder drop its input (#71).
- `compat::write::XzEncoder` and `XzDecoder` keep their output when the
  underlying writer fails: the error consumes nothing, as `Write`
  requires, and a retry continues. Before, output was lost and a retry fed
  the input again (#72).
- `compat::bufread::XzEncoder` no longer spins when its source has more
  data after reporting the end (#72).
- Errors match liblzma in two more cases: a reserved Filter ID (2^62 and
  up) is `Error::Data`, not `Error::Options`; and an Index whose records
  don't match the Blocks, or whose CRC32 has a wrong byte, is
  `Error::Data` even when the input ends before the end of the Index
  (records are checked before the CRC32, the CRC32 byte by byte) (#73).
- `XzSeekableReader`: a corrupt Block Header size byte is `Error::Data`
  instead of `Error::Truncated`; seeking to the end of a partly read Block
  opens the next one instead of decoding the rest, and skipping uses a
  64 KiB buffer instead of the caller's (#73).
- Threads: when the OS refuses a new thread, the threaded decoders and
  encoders continue with the threads they have (or decode on the calling
  thread, or fall back to single-threaded one-shot decoding) instead of
  panicking; the streaming encoder without any worker returns
  `Error::MemLimit`. After a worker panic is caught, later calls return
  `Error::Usage` instead of waiting forever (#74).
- Dictionary sizes that don't fit in memory (on 32-bit targets, from
  2 GiB) give `Error::MemLimit` instead of a panic or a wrapped size; large
  dictionaries are allocated fallibly (#70).

## [0.1.0+xz.5.8.4]

First release. Compatible with xz/liblzma 5.8.4.

### Decoding
- `.xz` (single and concatenated streams, all checks, BCJ/Delta filters),
  legacy `.lzma` and `.lz` (lzip): one-shot (`decompress`,
  `decompress_into`, ...), `std::io` readers (`XzReader`, `LzmaReader`,
  `LzipReader`), push-style decoders without `std` (`XzDecoder`,
  `LzmaDecoder`, `LzipDecoder`), and a seekable reader for multi-Block
  files (`XzSeekableReader`).
- Multithreaded decoding of multi-Block files (`DecoderOptions::threads`),
  with the same output and errors as single-threaded decoding.
- liblzma 5.8.4's strictness: the same inputs accepted and rejected, with
  matching errors, checked against xz's test files, the `xz` CLI and C
  liblzma (differential tests and fuzzing).

### Encoding
- `.xz` and `.lzma`, presets 0-9 and extreme, all match finders, BCJ and
  Delta filters, CRC32/CRC64/SHA-256: output byte-identical to liblzma
  5.8.4 for the same options.
- Multithreaded `.xz` encoding (`EncoderOptions::threads`), byte-identical
  to liblzma's multithreaded encoder for any thread count.
- One-shot (`compress`, ...), `std::io` writers (`XzWriter`, `LzmaWriter`)
  and push-style encoders (`XzEncoder`, `LzmaEncoder`).

### Also
- Raw LZMA1/LZMA2 streams without a container (`RawEncoder`,
  `RawDecoder`, `compress_raw`, `decompress_raw`).
- `compat`: drop-in `read`/`bufread`/`write` modules mirroring the `xz2`
  and `liblzma` crates.
- CRC32, CRC64 and SHA-256 with SIMD selected at run time (PCLMULQDQ,
  VPCLMULQDQ, SHA-NI, ARMv8 CRC and SHA2), and an x86-64 range decoder;
  the `portable` feature disables them.
- `no_std` + `alloc` without the default `std` feature. MSRV 1.89.

[Unreleased]: https://github.com/zcsizmadia/xz-native/compare/v1.5.1...HEAD
[1.5.1+xz.5.8.5]: https://github.com/zcsizmadia/xz-native/compare/v1.5.0...v1.5.1
[1.5.0+xz.5.8.5]: https://github.com/zcsizmadia/xz-native/compare/v1.4.0...v1.5.0
[1.4.0+xz.5.8.5]: https://github.com/zcsizmadia/xz-native/compare/v1.3.1...v1.4.0
[1.3.1+xz.5.8.5]: https://github.com/zcsizmadia/xz-native/compare/v1.3.0...v1.3.1
[1.3.0+xz.5.8.5]: https://github.com/zcsizmadia/xz-native/compare/v1.2.0...v1.3.0
[1.2.0+xz.5.8.5]: https://github.com/zcsizmadia/xz-native/compare/v1.1.0...v1.2.0
[1.1.0+xz.5.8.4]: https://github.com/zcsizmadia/xz-native/compare/v1.0.2...v1.1.0
[1.0.2+xz.5.8.4]: https://github.com/zcsizmadia/xz-native/compare/v1.0.1...v1.0.2
[1.0.1+xz.5.8.4]: https://github.com/zcsizmadia/xz-native/compare/v1.0.0...v1.0.1
[1.0.0+xz.5.8.4]: https://github.com/zcsizmadia/xz-native/compare/v0.4.0...v1.0.0
[0.4.0+xz.5.8.4]: https://github.com/zcsizmadia/xz-native/compare/v0.3.0...v0.4.0
[0.3.0+xz.5.8.4]: https://github.com/zcsizmadia/xz-native/compare/v0.2.0...v0.3.0
[0.2.0+xz.5.8.4]: https://github.com/zcsizmadia/xz-native/compare/v0.1.0...v0.2.0
[0.1.0+xz.5.8.4]: https://github.com/zcsizmadia/xz-native/releases/tag/v0.1.0
