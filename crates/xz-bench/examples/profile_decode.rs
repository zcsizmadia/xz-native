//! Decodes one benchmark dataset in a loop, for `perf record` and A/B runs.
//!
//! Usage: profile_decode <text|binary|random> <preset> <iterations> [native|into|slice|reader|reader-buf|seekable|liblzma|liblzma-bufread|rscodec] [threads]
//!
//! `native` is one-shot decoding, `into` and `slice` decode into one reused
//! buffer with `decompress_into` and `decompress_to_slice`, `reader` is `XzReader`, `seekable` is
//! `XzSeekableReader` read to the end, and `liblzma` is
//! the C library (its multithreaded decoder with `threads`). `reader-buf`
//! and `liblzma-bufread` swap the input buffering: `XzReader` behind an
//! 8 KiB `BufReader`, liblzma reading the slice directly. `rscodec` needs
//! `--features rscodec` and has no threads. With `threads`
//! given, the input is a multi-Block file (1 MiB Blocks, the dataset
//! repeated 8 times: 64 MiB, 32 MiB for random) and the decoder uses that
//! many threads (0 = one per CPU). `XZ_PROBE_BLOCK_MIB` changes the Block
//! size; 0 makes the whole input a single Block. `XZ_PROBE_UNSIZED=1` writes
//! the Blocks without sizes in their headers, as single-threaded
//! `xz --block-size` does (compressed by xz-native, one thread).
//! `XZ_PROBE_DUMP=file` writes the compressed input and exits;
//! `XZ_PROBE_LOAD=file` decodes that file instead (no compression first).
//! `XZ_PROBE_SINK=1` makes `seekable` read through a reused 1 MiB buffer.

use std::io::Read;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let name = args.get(1).map_or("text", String::as_str);
    let preset: u32 = args.get(2).map_or(6, |s| s.parse().unwrap());
    let iters: usize = args.get(3).map_or(20, |s| s.parse().unwrap());
    let which = args.get(4).map_or("native", String::as_str);
    let threads: Option<u32> = args.get(5).map(|s| s.parse().unwrap());
    let mut data = xz_bench::datasets()
        .into_iter()
        .find(|(n, _)| n == name)
        .expect("dataset")
        .1;

    let mut packed = Vec::new();
    if let Ok(path) = std::env::var("XZ_PROBE_LOAD") {
        packed = std::fs::read(&path).unwrap();
        data = xz_native::decompress(&packed).unwrap();
    } else if threads.is_some() {
        data = data.repeat(8);
        let block_mib: u64 = std::env::var("XZ_PROBE_BLOCK_MIB").map_or(1, |s| s.parse().unwrap());
        let block_size = if block_mib == 0 {
            1 << 30
        } else {
            block_mib << 20
        };
        if std::env::var_os("XZ_PROBE_UNSIZED").is_some() {
            // CRC64 by default, like `xz`.
            let opts = xz_native::EncoderOptions::preset(preset)
                .unwrap()
                .block_size(block_size);
            packed = xz_native::compress_with_options(&data, &opts).unwrap();
        } else {
            let enc = liblzma::stream::MtStreamBuilder::new()
                .threads(4)
                // CRC64 like `xz`; the builder defaults to no check.
                .check(liblzma::stream::Check::Crc64)
                .block_size(block_size)
                .preset(preset)
                .encoder()
                .unwrap();
            liblzma::read::XzEncoder::new_stream(&data[..], enc)
                .read_to_end(&mut packed)
                .unwrap();
        }
    } else {
        liblzma::read::XzEncoder::new(&data[..], preset)
            .read_to_end(&mut packed)
            .unwrap();
    }
    // Save the compressed input once and load it in later runs, so that a
    // profile of the decode loop doesn't include the compression above.
    if let Ok(path) = std::env::var("XZ_PROBE_DUMP") {
        std::fs::write(&path, &packed).unwrap();
        println!("wrote {} bytes to {path}", packed.len());
        return;
    }
    let threads = threads.unwrap_or(1);
    let sink = std::env::var_os("XZ_PROBE_SINK").is_some();

    let mut reused = vec![0u8; data.len()];
    let start = std::time::Instant::now();
    for _ in 0..iters {
        let mut out = Vec::with_capacity(if sink || matches!(which, "into" | "slice") {
            0
        } else {
            data.len()
        });
        let mut decoded = 0;
        match which {
            "into" => {
                let opts = xz_native::DecoderOptions::default().threads(threads as usize);
                reused.clear();
                xz_native::decompress_with_options_into(&packed, opts, &mut reused).unwrap();
                decoded = reused.len();
            }
            "slice" => {
                let opts = xz_native::DecoderOptions::default().threads(threads as usize);
                decoded = xz_native::decompress_with_options_to_slice(&packed, opts, &mut reused)
                    .unwrap();
            }
            "liblzma" if threads != 1 => {
                let threads = match threads {
                    0 => std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
                    n => n,
                };
                let dec = liblzma::stream::MtStreamBuilder::new()
                    .threads(threads)
                    .memlimit_threading(u64::MAX)
                    .memlimit_stop(u64::MAX)
                    .decoder()
                    .unwrap();
                liblzma::read::XzDecoder::new_stream(&packed[..], dec)
                    .read_to_end(&mut out)
                    .unwrap();
            }
            "liblzma" => {
                liblzma::read::XzDecoder::new(&packed[..])
                    .read_to_end(&mut out)
                    .unwrap();
            }
            // liblzma reading the compressed slice directly, without the
            // 8 KiB BufReader of `liblzma::read` (#50).
            "liblzma-bufread" => {
                liblzma::bufread::XzDecoder::new(&packed[..])
                    .read_to_end(&mut out)
                    .unwrap();
            }
            #[cfg(feature = "rscodec")]
            "rscodec" => out = xz_bench::rscodec_decompress(&packed, data.len()),
            #[cfg(not(feature = "rscodec"))]
            "rscodec" => panic!("build with --features rscodec"),
            // XzReader with the compressed input staged through an 8 KiB
            // BufReader, as `liblzma::read` does (#50).
            "reader-buf" => {
                let opts = xz_native::DecoderOptions::default().threads(threads as usize);
                let input = std::io::BufReader::with_capacity(8192, &packed[..]);
                xz_native::XzReader::with_options(input, opts)
                    .read_to_end(&mut out)
                    .unwrap();
            }
            "seekable" => {
                let opts = xz_native::DecoderOptions::default().threads(threads as usize);
                let mut r = xz_native::XzSeekableReader::with_options(
                    std::io::Cursor::new(&packed[..]),
                    opts,
                )
                .unwrap();
                if sink {
                    // Through a reused 1 MiB buffer, as when writing to a
                    // file, instead of into one large fresh buffer.
                    let mut buf = vec![0u8; 1 << 20];
                    let mut n = 0;
                    loop {
                        match r.read(&mut buf).unwrap() {
                            0 => break,
                            k => n += k,
                        }
                    }
                    decoded = n;
                } else {
                    r.read_to_end(&mut out).unwrap();
                }
            }
            "reader" => {
                let opts = xz_native::DecoderOptions::default().threads(threads as usize);
                xz_native::XzReader::with_options(&packed[..], opts)
                    .read_to_end(&mut out)
                    .unwrap();
            }
            _ => {
                let opts = xz_native::DecoderOptions::default().threads(threads as usize);
                out = xz_native::decompress_with_options(&packed, opts).unwrap();
            }
        }
        assert_eq!(decoded.max(out.len()), data.len());
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{which} {name} xz-{preset} threads={threads}: {:.1} MiB/s",
        (data.len() * iters) as f64 / secs / 1048576.0
    );
}
