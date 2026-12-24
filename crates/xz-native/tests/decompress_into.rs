//! `decompress_into`: appends, reuses capacity, restores the length on error,
//! and gives the same output as `decompress` with and without threads.

mod common;

use common::{Rng, corpus, xz};
use xz_native::{DecoderOptions, decompress, decompress_into, decompress_with_options_into};

#[test]
fn appends_and_matches_decompress() {
    for (name, data) in corpus().iter().filter(|(n, _)| !n.starts_with("small-")) {
        for args in [
            &["-zc", "-6"][..],
            &["-zc", "-T4", "--block-size=65536"][..],
        ] {
            let Some(packed) = xz(args, data) else { return };
            let mut out = b"prefix".to_vec();
            decompress_into(&packed, &mut out).unwrap();
            assert_eq!(&out[..6], b"prefix", "{name} {args:?}");
            assert!(out[6..] == *data, "{name} {args:?}");
            assert_eq!(out[6..], decompress(&packed).unwrap()[..]);

            // Reuse the buffer, threaded.
            out.clear();
            let opts = DecoderOptions::default().threads(4);
            decompress_with_options_into(&packed, opts, &mut out).unwrap();
            assert!(out == *data, "{name} {args:?} threaded");
        }
    }
}

#[test]
fn error_restores_length() {
    let data = b"some data for an xz stream ".repeat(5000);
    let Some(packed) = xz(&["-zc", "-T2", "--block-size=4096"], &data) else {
        return;
    };
    for cut in [packed.len() / 2, packed.len() - 1] {
        for threads in [1, 4] {
            let mut out = b"keep".to_vec();
            let opts = DecoderOptions::default().threads(threads);
            assert!(decompress_with_options_into(&packed[..cut], opts, &mut out).is_err());
            assert_eq!(out, b"keep", "cut={cut} threads={threads}");
        }
    }
}

/// One Block alternating stored chunks (random data) and LZMA chunks (text),
/// in runs shorter and longer than a chunk: the one-shot decoder appends
/// stored chunks and zero-fills only for LZMA, so both orders must work at
/// any position, including across its 256 KiB steps.
#[test]
fn mixed_stored_and_lzma_chunks() {
    let mut r = Rng(0x5EED);
    let mut data = Vec::new();
    for run in [3_000, 70_000, 200_000, 1_000, 300_000, 65_536, 5_000] {
        data.extend((0..run).map(|_| r.next() as u8));
        data.extend(
            b"text compresses into LZMA chunks. "
                .iter()
                .cycle()
                .take(run),
        );
    }
    for preset in [0, 6] {
        let packed = xz_native::compress(&data, preset).unwrap();
        let stream =
            xz_native::__private::decompress_streaming(&packed, DecoderOptions::default()).unwrap();
        assert!(stream == data, "preset {preset}: streaming");
        assert!(decompress(&packed).unwrap() == data, "preset {preset}");
        let mut out = b"prefix".to_vec();
        decompress_into(&packed, &mut out).unwrap();
        assert!(out[6..] == data, "preset {preset}: into");
    }
}

/// Corrupt LZMA data (not a truncation) fails inside the Block decoder,
/// after the output buffer was handed to it. The buffer still comes back.
#[test]
fn corrupt_block_restores_buffer() {
    let data = b"some data for an xz stream ".repeat(5000);
    let mut packed = xz_native::compress(&data, 6).unwrap();
    // Stream Header, Block Header, LZMA2 control byte and two size bytes
    // each: the next byte starts the range coder and must be 0.
    let hdr = (packed[12] as usize + 1) * 4;
    let first = 12 + hdr + 6;
    assert_eq!(packed[first], 0);
    packed[first] = 1;
    for threads in [1, 4] {
        let mut out = b"prefix".to_vec();
        out.reserve(1 << 20);
        let opts = DecoderOptions::default().threads(threads);
        assert!(decompress_with_options_into(&packed, opts, &mut out).is_err());
        assert_eq!(out, b"prefix", "threads={threads}");
        assert!(
            out.capacity() >= 1 << 20,
            "threads={threads}: capacity kept"
        );
    }
}

fn push_vli(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Replaces the Index and Stream Footer of a single-Stream file, giving
/// each record the Uncompressed Size `claim(i, real)`.
fn rewrite_index(packed: &[u8], claim: impl Fn(usize, u64) -> u64) -> Vec<u8> {
    let r = xz_native::XzSeekableReader::new(std::io::Cursor::new(packed)).unwrap();
    let blocks = r.blocks().to_vec();
    let last = blocks.last().unwrap();
    let index = (last.compressed_offset + last.total_size()) as usize;
    let mut out = packed[..index].to_vec();
    out.push(0);
    push_vli(&mut out, blocks.len() as u64);
    for (i, b) in blocks.iter().enumerate() {
        push_vli(&mut out, b.unpadded_size);
        push_vli(&mut out, claim(i, b.uncompressed_size));
    }
    out.resize(index + (out.len() - index).next_multiple_of(4), 0);
    let crc = xz_native::crc32(&out[index..], 0);
    out.extend_from_slice(&crc.to_le_bytes());
    let backward = ((out.len() - index) / 4 - 1) as u32;
    let mut footer = backward.to_le_bytes().to_vec();
    footer.extend_from_slice(&packed[packed.len() - 4..packed.len() - 2]);
    out.extend_from_slice(&xz_native::crc32(&footer, 0).to_le_bytes());
    out.extend_from_slice(&footer);
    out.extend_from_slice(b"YZ");
    out
}

/// An Index that claims far more output than its Blocks can hold must not
/// make the threaded decoder allocate that much up front: it gives the
/// same error as the single-threaded decoder.
#[test]
fn lying_index_is_not_allocated() {
    let data = b"index sizes are checked against the Blocks ".repeat(4000);
    let opts = xz_native::EncoderOptions::preset(1)
        .unwrap()
        .block_size(16 << 10);
    let packed = xz_native::compress_with_options(&data, &opts).unwrap();
    // Sanity check: an unchanged rewrite decodes.
    assert_eq!(decompress(&rewrite_index(&packed, |_, u| u)).unwrap(), data);
    for claim in [1u64 << 61, 1 << 40, 1 << 33] {
        let bad = rewrite_index(&packed, |i, u| if i == 1 { claim } else { u });
        for threads in [1, 4] {
            let mut out = b"keep".to_vec();
            let opts = DecoderOptions::default().threads(threads);
            assert_eq!(
                decompress_with_options_into(&bad, opts, &mut out),
                Err(xz_native::Error::Data),
                "claim={claim} threads={threads}"
            );
            assert_eq!(out, b"keep");
        }
    }
}

/// The fixed-buffer functions with options and threads: the same bytes as
/// the `Vec` functions, and exact sizes.
#[test]
fn slices_with_options() {
    use xz_native::{
        DecoderOptions, EncoderOptions, Error, compress_with_options,
        compress_with_options_to_slice, decompress_with_options_to_slice,
    };
    let data = b"slices with threads and Blocks ".repeat(20_000);
    let opts = EncoderOptions::preset(1)
        .unwrap()
        .threads(2)
        .block_size(100_000);
    let packed = compress_with_options(&data, &opts).unwrap();
    let mut out = vec![0u8; packed.len()];
    assert_eq!(
        compress_with_options_to_slice(&data, &opts, &mut out),
        Ok(packed.len())
    );
    assert!(out == packed);

    for threads in [1, 3] {
        let dopts = DecoderOptions::default().threads(threads);
        let mut out = vec![0u8; data.len()];
        assert_eq!(
            decompress_with_options_to_slice(&packed, dopts, &mut out),
            Ok(data.len())
        );
        assert!(out == data);
        let mut short = vec![0u8; data.len() - 1];
        assert_eq!(
            decompress_with_options_to_slice(&packed, dopts, &mut short),
            Err(Error::BufferTooSmall),
            "threads {threads}"
        );
    }
    // Concatenated Streams, and data after the end.
    let mut cat = packed.clone();
    cat.extend_from_slice(&packed);
    let mut out = vec![0u8; 2 * data.len()];
    assert_eq!(
        xz_native::decompress_to_slice(&cat, &mut out),
        Ok(2 * data.len())
    );
    let single = DecoderOptions::default().concatenated(false);
    assert_eq!(
        decompress_with_options_to_slice(&cat, single, &mut out),
        Ok(data.len())
    );
    cat.extend_from_slice(b"junk longer than a Stream Header");
    assert_eq!(
        xz_native::decompress_to_slice(&cat, &mut out),
        Err(Error::Data)
    );
}

/// `decompress_to_slice` against the streaming decoder: the same bytes or
/// the same error, and nothing written after the data.
fn check_slice(packed: &[u8], opts: DecoderOptions, name: &str) {
    use xz_native::{Error, decompress_with_options_to_slice};
    const CANARY: u8 = 0xA5;
    let expected = xz_native::__private::decompress_streaming(packed, opts.threads(1));
    let size = expected.as_ref().map_or(1 << 20, Vec::len);
    for threads in [1, 3] {
        for extra in [0, 1, 31, 32, 33, 1000] {
            let mut out = vec![CANARY; size + extra];
            let r = decompress_with_options_to_slice(packed, opts.threads(threads), &mut out);
            assert_eq!(
                r,
                expected.as_ref().map(Vec::len).map_err(|&e| e),
                "{name} threads={threads} extra={extra}"
            );
            if let Ok(data) = &expected {
                assert!(out[..size] == data[..], "{name} threads={threads}");
                assert!(
                    out[size..].iter().all(|&b| b == CANARY),
                    "{name} threads={threads} extra={extra}: wrote past the data"
                );
            }
            if expected.is_err() {
                break;
            }
        }
        if expected.is_ok() && size > 0 {
            for short in [size - 1, size / 2, 0] {
                let mut out = vec![0; short];
                assert_eq!(
                    decompress_with_options_to_slice(packed, opts.threads(threads), &mut out),
                    Err(Error::BufferTooSmall),
                    "{name} threads={threads} short={short}"
                );
            }
        }
    }
}

/// Small sizes put the whole output in the last bytes of the slice, where
/// the decoder has no room to over-copy; a match can end anywhere in them.
#[test]
fn slice_matches_streaming() {
    for (name, data) in corpus() {
        let opts = xz_native::EncoderOptions::preset(1).unwrap();
        for block_size in [0, 65_536] {
            let opts = opts.clone().block_size(block_size);
            let packed = xz_native::compress_with_options(&data, &opts).unwrap();
            check_slice(&packed, DecoderOptions::default(), &name);
        }
    }
    for len in 0..100usize {
        for period in [1, 5, 40] {
            let data: Vec<u8> = (0..len).map(|i| (i % period) as u8 ^ 0x5A).collect();
            let packed = xz_native::compress(&data, 6).unwrap();
            check_slice(
                &packed,
                DecoderOptions::default(),
                &format!("len={len} period={period}"),
            );
        }
    }
}

/// Filters rewrite the slice in place once LZMA2 is done with it.
#[test]
fn slice_with_filters() {
    let (_, data) = corpus()
        .into_iter()
        .find(|(n, _)| n == "binary-500k")
        .unwrap();
    for args in [
        &["-zc", "--delta=dist=4", "--lzma2=preset=1"][..],
        &["-zc", "--x86", "--lzma2=preset=1"],
        &["-zc", "--block-size=70001", "--x86", "--lzma2=preset=1"],
        &[
            "-zc",
            "-T2",
            "--block-size=70001",
            "--x86",
            "--delta",
            "--lzma2=preset=1",
        ],
    ] {
        let Some(packed) = xz(args, &data) else {
            return;
        };
        check_slice(&packed, DecoderOptions::default(), &format!("{args:?}"));
    }
}

/// Corrupt and cut input: the error is the streaming decoder's.
#[test]
fn slice_errors_match_streaming() {
    let mut r = Rng(0xBAD5EED);
    let mut data = b"errors must not depend on the path ".repeat(3000);
    data.extend((0..40_000).map(|_| r.next() as u8));
    let opts = xz_native::EncoderOptions::preset(1)
        .unwrap()
        .block_size(50_000);
    let packed = xz_native::compress_with_options(&data, &opts).unwrap();
    for i in 0..400 {
        let mut bad = packed.clone();
        let at = r.below(bad.len() as u64) as usize;
        if i % 4 == 0 {
            bad.truncate(at);
        } else {
            bad[at] ^= 1 << r.below(8);
        }
        check_slice(
            &bad,
            DecoderOptions::default(),
            &format!("case {i} at {at}"),
        );
    }
    check_slice(
        &packed,
        DecoderOptions::default().memlimit(1000),
        "memlimit",
    );
}
