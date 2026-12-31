//! The end of an LZMA2 chunk has its own path in the decoder, for the last
//! symbols when all of the chunk's input is there. Fed one byte at a time,
//! the decoder rarely takes it, so both ways have to agree.

use xz_native::{EncoderOptions, Error, Status, XzDecoder};

/// Decodes with at most `step` bytes of input and `room` of output per call.
fn decode(packed: &[u8], step: usize, room: usize) -> (Vec<u8>, Result<(), Error>) {
    let mut dec = XzDecoder::new();
    let (mut out, mut ip, mut buf) = (Vec::new(), 0, vec![0; room]);
    loop {
        let end = packed.len().min(ip + step);
        match dec.decode(&packed[ip..end], &mut buf, end == packed.len()) {
            Ok((used, written, status)) => {
                ip += used;
                out.extend_from_slice(&buf[..written]);
                if status == Status::StreamEnd {
                    return (out, Ok(()));
                }
            }
            Err(e) => return (out, Err(e)),
        }
    }
}

fn data(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    let mut v = Vec::new();
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        match x % 3 {
            0 => v.extend_from_slice(b"chunk end "),
            1 => v.push(x as u8 >> 3),
            _ => v.extend(std::iter::repeat_n(
                b'a' + (x >> 9) as u8 % 4,
                x as usize % 9,
            )),
        }
    }
    v.truncate(n);
    v
}

#[test]
fn valid_ends_decode_at_every_size() {
    let sizes = if cfg!(miri) { 1..12 } else { 1..400 };
    for n in sizes {
        let plain = data(n, n as u32 * 77);
        let packed = xz_native::compress(&plain, 6).unwrap();
        assert_eq!(xz_native::decompress(&packed).unwrap(), plain, "{n}");
        let mut out = vec![0; n];
        assert_eq!(xz_native::decompress_to_slice(&packed, &mut out), Ok(n));
        assert_eq!(out, plain, "{n}");
        for (step, room) in [(packed.len(), n + 1), (packed.len(), 1), (1, n + 1), (7, 3)] {
            assert_eq!(decode(&packed, step, room), (plain.clone(), Ok(())), "{n}");
        }
    }
}

/// Every byte near the end of the chunk changed: the same error, whichever
/// path finds it.
#[test]
#[cfg_attr(miri, ignore = "slow")]
fn corrupt_ends_fail_alike() {
    let mut failed = 0;
    for n in [5, 40, 300, 2000, 70_000] {
        let plain = data(n, 9);
        let opts = EncoderOptions::preset(6).unwrap();
        let packed = xz_native::compress_with_options(&plain, &opts).unwrap();
        // The Check, the Index and the Footer take 8, 8 or 12, and 12 bytes.
        let end = packed.len() - 28;
        for at in end.saturating_sub(48).max(24)..end {
            for flip in [1u8, 0x10, 0x80, 0xFF] {
                let mut bad = packed.clone();
                bad[at] ^= flip;
                let slow = decode(&bad, 1, 1 << 17);
                for (step, room) in [(bad.len(), 1 << 17), (bad.len(), 13), (30, 1 << 17)] {
                    let fast = decode(&bad, step, room);
                    assert_eq!(fast.1, slow.1, "n={n} at={at} flip={flip} step={step}");
                }
                failed += usize::from(slow.1.is_err());
                assert_eq!(xz_native::decompress(&bad).is_err(), slow.1.is_err());
            }
        }
    }
    assert!(failed > 100, "{failed}");
}
