//! Compression throughput: xz-native vs lzma-rust2 (the fastest pure-Rust
//! crate) vs liblzma 5.8.4 (C, reference), single-threaded, at presets 0,
//! 1, 6, 9 and 9e. Inputs are the first 4 MiB of each dataset to keep the
//! slow presets reasonable. xz-native and liblzma produce identical bytes.
//!
//! `microlzma`: 1 MiB split into 4 KiB MicroLZMA blocks (EROFS), with a new
//! encoder per block, one reused encoder, and liblzma with one stream
//! initialized again per block (keeping its memory, as erofs-utils does).

#![allow(unsafe_code)]

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;
use std::io::Write;

/// liblzma with all input in one call (what `compress()` does).
fn liblzma_compress(data: &[u8], preset: u32) -> Vec<u8> {
    let mut s =
        liblzma::stream::Stream::new_easy_encoder(preset, liblzma::stream::Check::Crc64).unwrap();
    let mut out = Vec::with_capacity(data.len() / 2 + (1 << 16));
    loop {
        if out.capacity() - out.len() < 1 << 16 {
            out.reserve(out.capacity());
        }
        let used = s.total_in() as usize;
        let st = s
            .process_vec(&data[used..], &mut out, liblzma::stream::Action::Finish)
            .unwrap();
        if let liblzma::stream::Status::StreamEnd = st {
            return out;
        }
    }
}

fn rust2_compress(data: &[u8], preset: u32) -> Vec<u8> {
    let mut w = lzma_rust2::XzWriter::new(
        Vec::with_capacity(data.len() / 2),
        lzma_rust2::XzOptions::with_preset(preset),
    )
    .unwrap();
    w.write_all(data).unwrap();
    w.finish().unwrap()
}

fn encode(c: &mut Criterion) {
    for (name, mut data) in xz_bench::datasets() {
        data.truncate(4 << 20);
        for (label, level, extreme) in [
            ("0", 0u32, false),
            ("1", 1, false),
            ("6", 6, false),
            ("9", 9, false),
            ("9e", 9, true),
        ] {
            let native_preset = level
                | if extreme {
                    xz_native::PRESET_EXTREME
                } else {
                    0
                };
            let c_preset = level
                | if extreme {
                    liblzma::stream::PRESET_EXTREME
                } else {
                    0
                };
            let ours = xz_native::compress(&data, native_preset).unwrap();
            assert!(ours == liblzma_compress(&data, c_preset), "{name} -{label}");
            let mut g = c.benchmark_group(format!("encode/{name}/xz-{label}"));
            g.throughput(Throughput::Bytes(data.len() as u64));
            g.sample_size(xz_bench::sample_size());
            g.bench_function(BenchmarkId::from_parameter("xz-native"), |b| {
                b.iter(|| xz_native::compress(black_box(&data), native_preset).unwrap())
            });
            g.bench_function(BenchmarkId::from_parameter("lzma-rust2"), |b| {
                // lzma-rust2 has no extreme presets; its 9 is the closest.
                b.iter(|| rust2_compress(black_box(&data), level))
            });
            g.bench_function(BenchmarkId::from_parameter("liblzma-c"), |b| {
                b.iter(|| liblzma_compress(black_box(&data), c_preset))
            });
            g.finish();
        }
    }
}

/// MicroLZMA block size: an EROFS physical cluster.
const MICRO_BLOCK: usize = 4096;

/// Splits `data` into MicroLZMA blocks with `encode`, which returns the
/// input used and the block size; returns the total compressed size.
fn micro_split(data: &[u8], mut encode: impl FnMut(&[u8], &mut [u8]) -> (usize, usize)) -> usize {
    let mut block = [0u8; MICRO_BLOCK];
    let (mut rest, mut total) = (data, 0);
    while !rest.is_empty() {
        let (used, written) = encode(rest, &mut block);
        black_box(&block[..written]);
        rest = &rest[used..];
        total += written;
    }
    total
}

/// liblzma's MicroLZMA encoder on one stream, initialized again for each
/// block; liblzma keeps the allocations when the options stay the same.
struct CMicro {
    strm: liblzma_sys::lzma_stream,
    opts: liblzma_sys::lzma_options_lzma,
}

impl CMicro {
    fn new(preset: u32, dict_size: u32) -> Self {
        // SAFETY: zeroed is LZMA_STREAM_INIT and a valid lzma_options_lzma
        // for lzma_lzma_preset to fill.
        unsafe {
            let mut opts: liblzma_sys::lzma_options_lzma = std::mem::zeroed();
            assert_eq!(liblzma_sys::lzma_lzma_preset(&mut opts, preset), 0);
            opts.dict_size = dict_size;
            Self {
                strm: std::mem::zeroed(),
                opts,
            }
        }
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> (usize, usize) {
        // SAFETY: the buffers outlive the call; the stream is ended in drop.
        unsafe {
            let s = &mut self.strm;
            assert_eq!(
                liblzma_sys::lzma_microlzma_encoder(s, &self.opts),
                liblzma_sys::LZMA_OK
            );
            s.next_in = input.as_ptr();
            s.avail_in = input.len();
            s.next_out = out.as_mut_ptr();
            s.avail_out = out.len();
            let r = liblzma_sys::lzma_code(s, liblzma_sys::LZMA_FINISH);
            assert_eq!(r, liblzma_sys::LZMA_STREAM_END);
            (s.total_in as usize, s.total_out as usize)
        }
    }
}

impl Drop for CMicro {
    fn drop(&mut self) {
        // SAFETY: the stream was initialized by lzma_microlzma_encoder or
        // is still zeroed, which lzma_end accepts.
        unsafe { liblzma_sys::lzma_end(&mut self.strm) }
    }
}

fn microlzma(c: &mut Criterion) {
    let (name, mut data) = xz_bench::datasets().swap_remove(0);
    data.truncate(1 << 20);
    for (label, dict_size) in [("8m", 8u32 << 20), ("64k", 64 << 10)] {
        let mut opts = xz_native::LzmaOptions::preset(6).unwrap();
        opts.dict_size = dict_size;
        let mut reused = xz_native::MicroLzmaEncoder::new(&opts).unwrap();
        let mut cm = CMicro::new(6, dict_size);
        let a = micro_split(&data, |i, o| {
            xz_native::microlzma_encode(i, o, &opts).unwrap()
        });
        let b = micro_split(&data, |i, o| reused.encode(i, o).unwrap());
        let cc = micro_split(&data, |i, o| cm.encode(i, o));
        assert!(a == b && b == cc, "{name}: {a} {b} {cc}");
        let mut g = c.benchmark_group(format!("microlzma/{name}/dict-{label}"));
        g.throughput(Throughput::Bytes(data.len() as u64));
        g.sample_size(xz_bench::sample_size());
        g.bench_function(BenchmarkId::from_parameter("xz-native-per-call"), |b| {
            b.iter(|| {
                micro_split(&data, |i, o| {
                    xz_native::microlzma_encode(i, o, &opts).unwrap()
                })
            })
        });
        g.bench_function(BenchmarkId::from_parameter("xz-native-reused"), |b| {
            b.iter(|| micro_split(&data, |i, o| reused.encode(i, o).unwrap()))
        });
        g.bench_function(BenchmarkId::from_parameter("liblzma-c"), |b| {
            b.iter(|| micro_split(&data, |i, o| cm.encode(i, o)))
        });
        g.finish();
    }
}

criterion_group!(benches, encode, microlzma);
criterion_main!(benches);
