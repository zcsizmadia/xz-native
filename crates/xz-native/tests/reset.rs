//! `XzDecoder::reset`: a decoder that is used again behaves like a new one,
//! whatever it decoded before, and never shows data of an earlier file.

mod common;

use common::Rng;
use xz_native::{
    BcjKind, Check, DecoderOptions, EncoderOptions, Error, Filter, Status, XzDecoder,
    compress_with_options,
};

/// What a decoder did with an input: the output, the end, and the counters.
type Outcome = (Vec<u8>, Result<Status, Error>, u64, u64);

/// Decodes `input` in pieces of at most `step` bytes, until the end, an
/// error, or `stop` bytes of output.
fn run(dec: &mut XzDecoder, input: &[u8], step: usize, stop: usize) -> Outcome {
    let (mut ip, mut out, mut buf) = (0, Vec::new(), vec![0u8; step]);
    let end = loop {
        let to = (ip + step).min(input.len());
        match dec.decode(&input[ip..to], &mut buf, to == input.len()) {
            Ok((used, written, status)) => {
                ip += used;
                out.extend_from_slice(&buf[..written]);
                if status == Status::StreamEnd || out.len() >= stop {
                    break Ok(status);
                }
            }
            Err(e) => break Err(e),
        }
    };
    (out, end, dec.total_in(), dec.total_out())
}

fn data(r: &mut Rng, len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len + 300);
    while v.len() < len {
        if v.len() > 8 && r.below(3) != 0 {
            let back = 1 + r.below(v.len() as u64) as usize;
            for _ in 0..2 + r.below(200) {
                v.push(v[v.len() - back]);
            }
        } else {
            v.extend((0..1 + r.below(12)).map(|_| r.next() as u8));
        }
    }
    v.truncate(len);
    v
}

/// Files with different dictionary sizes, filters, checks and Block counts.
fn files(r: &mut Rng) -> Vec<(Vec<u8>, Vec<u8>)> {
    let preset = |p| EncoderOptions::preset(p).unwrap();
    let options = [
        preset(6),
        preset(0).check(Check::None),
        preset(1).block_size(5000),
        preset(6)
            .check(Check::Sha256)
            .filters(vec![Filter::bcj(BcjKind::X86)]),
        preset(3).block_size(70_000).check(Check::Crc32),
        preset(2).filters(vec![Filter::delta(4).unwrap()]),
    ];
    let mut v = Vec::new();
    for len in [0, 1, 4096, 30_000, 200_000] {
        for o in &options {
            let plain = data(r, len);
            v.push((compress_with_options(&plain, o).unwrap(), plain));
        }
    }
    v
}

/// One decoder for every file, in an order that grows and shrinks the
/// dictionary, reset after the end, in the middle, and after an error.
#[test]
fn a_reset_decoder_decodes_like_a_new_one() {
    let mut r = Rng(0x2440_2440_2440_2441);
    let files = files(&mut r);
    let mut dec = XzDecoder::new();
    for round in 0..150 {
        let (packed, plain) = &files[r.below(files.len() as u64) as usize];
        let step = [7, 100, 4096, 1 << 20][r.below(4) as usize];
        dec.reset();
        assert_eq!((dec.total_in(), dec.total_out(), dec.memusage()), (0, 0, 0));
        assert_eq!(dec.check(), None);
        match round % 3 {
            0 => {
                let _ = run(&mut dec, packed, step, plain.len() / 2 + 1);
            }
            1 => {
                let cut = r.below(packed.len() as u64) as usize;
                let (_, end, ..) = run(&mut dec, &packed[..cut], step, usize::MAX);
                assert_eq!(end, Err(Error::Truncated));
            }
            _ => {}
        }
        dec.reset();
        let got = run(&mut dec, packed, step, usize::MAX);
        let len = (packed.len() as u64, plain.len() as u64);
        assert!(
            got == (plain.clone(), Ok(Status::StreamEnd), len.0, len.1),
            "round {round}"
        );
    }
}

/// Corrupt files give the same output and error in a reset decoder whose
/// dictionary is full of other data as in a new one. A distance that
/// reached that data would show here.
#[test]
fn corrupt_files_never_reach_the_data_of_an_earlier_file() {
    let mut r = Rng(0x5EC2_E75E_C2E7_5EC3);
    // No check, so that the wrong output isn't cut short.
    let o = EncoderOptions::preset(6).unwrap().check(Check::None);
    let secret = compress_with_options(&vec![0xA5; 300_000], &o).unwrap();
    let packed: Vec<_> = [600, 5000, 40_000]
        .iter()
        .map(|&len| compress_with_options(&data(&mut r, len), &o).unwrap())
        .collect();
    let mut dec = XzDecoder::new();
    let (mut failed, mut wrong) = (0, 0);
    for i in 0..3000 {
        let good = &packed[i % packed.len()];
        let mut bad = good.clone();
        // After the Stream Header and Block Header.
        let at = 24 + r.below(bad.len() as u64 - 24) as usize;
        bad[at] ^= 1 + r.below(255) as u8;
        dec.reset();
        let (_, end, ..) = run(&mut dec, &secret, 1 << 16, usize::MAX);
        assert_eq!(end, Ok(Status::StreamEnd));
        dec.reset();
        let got = run(&mut dec, &bad, 4096, usize::MAX);
        let new = run(&mut XzDecoder::new(), &bad, 4096, usize::MAX);
        assert!(got == new, "case {i}");
        failed += u32::from(new.1.is_err());
        wrong += u32::from(!new.0.is_empty());
    }
    assert!(failed > 2000 && wrong > 1000, "{failed} {wrong}");
}

/// The options stay, with the memory limit last set, and a kept dictionary
/// doesn't get a file past a lower limit.
#[test]
fn reset_keeps_the_options() {
    let plain = data(&mut Rng(1), 10_000);
    let o = EncoderOptions::preset(6).unwrap();
    let packed = compress_with_options(&plain, &o).unwrap();
    let two = [&packed[..], &packed[..]].concat();
    let mut dec = XzDecoder::with_options(DecoderOptions::new().concatenated(false));
    for _ in 0..2 {
        let (out, end, used, _) = run(&mut dec, &two, 1 << 20, usize::MAX);
        assert_eq!((end, used), (Ok(Status::StreamEnd), packed.len() as u64));
        assert!(out == plain);
        dec.reset();
    }
    dec.set_memlimit(1 << 20);
    dec.reset();
    assert_eq!(dec.memlimit(), 1 << 20);
    let (_, end, ..) = run(&mut dec, &packed, 1 << 20, usize::MAX);
    let new = DecoderOptions::new().concatenated(false).memlimit(1 << 20);
    let (_, fresh, ..) = run(
        &mut XzDecoder::with_options(new),
        &packed,
        1 << 20,
        usize::MAX,
    );
    assert_eq!(end, fresh);
    // Raising it continues, as in a new decoder.
    dec.set_memlimit(u64::MAX);
    dec.reset();
    assert!(run(&mut dec, &packed, 1 << 20, usize::MAX).0 == plain);
}

/// With threads: after the end, in the middle, and after an error.
#[test]
fn reset_with_threads() {
    let plain = data(&mut Rng(2), 400_000);
    let o = EncoderOptions::preset(1)
        .unwrap()
        .threads(2)
        .block_size(50_000);
    let packed = compress_with_options(&plain, &o).unwrap();
    let mut bad = packed.clone();
    let at = bad.len() / 2;
    bad[at] ^= 0x55;
    let mut dec = XzDecoder::with_options(DecoderOptions::new().threads(3));
    for _ in 0..3 {
        assert!(run(&mut dec, &packed, 1 << 14, usize::MAX).0 == plain);
        dec.reset();
        let _ = run(&mut dec, &packed, 1 << 14, 60_000);
        dec.reset();
        assert!(run(&mut dec, &bad, 1 << 14, usize::MAX).1.is_err());
        dec.reset();
    }
}
