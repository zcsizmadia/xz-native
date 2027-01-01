//! Shared benchmark inputs. Benchmark-only crate; see `benches/`.

/// Deterministic xorshift generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Criterion samples per benchmark in the decode and encode suites: 10 by
/// default (each iteration takes up to seconds), or `XZ_BENCH_SAMPLES` for
/// longer, steadier runs. Criterion's `--sample-size` can't override it,
/// since a group's own setting wins.
pub fn sample_size() -> usize {
    std::env::var("XZ_BENCH_SAMPLES")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n >= 10)
        .unwrap_or(10)
}

/// Decodes an `.xz` file of `len` bytes with rscodec, which allocates nothing
/// itself: a new output buffer, dictionary and decoder per call, as the other
/// decoders allocate theirs.
#[cfg(feature = "rscodec")]
pub fn rscodec_decompress(packed: &[u8], len: usize) -> Vec<u8> {
    use rscodec::stream::Status;
    use rscodec::xz::{Decoder, Limits, dictionary_bytes};
    let dict = dictionary_bytes(packed).unwrap().expect("Block Header");
    let limits = Limits {
        input_bytes: u64::MAX,
        output_bytes: len as u64,
    };
    let mut out = vec![0; len];
    let p = Decoder::new(vec![0; len.min(dict as usize)], limits)
        .decode(packed, &mut out, usize::MAX)
        .unwrap();
    assert_eq!((p.status, p.written), (Status::Done, len));
    out
}

/// Benchmark inputs. Set `XZ_BENCH_FILE` to add a real file (for example a
/// tarball of the Silesia corpus).
pub fn datasets() -> Vec<(String, Vec<u8>)> {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let size = 8 << 20;

    // Text-like: words from a skewed vocabulary.
    let words: Vec<Vec<u8>> = (0..4000)
        .map(|_| {
            let len = 2 + (r.next() % 9) as usize;
            (0..len).map(|_| b'a' + (r.next() % 26) as u8).collect()
        })
        .collect();
    let mut text = Vec::with_capacity(size);
    while text.len() < size {
        let i = ((r.next() % 4000) * (r.next() % 4000) / 4000) as usize;
        text.extend_from_slice(&words[i]);
        text.push(if r.next().is_multiple_of(12) {
            b'\n'
        } else {
            b' '
        });
    }
    text.truncate(size);

    // Binary-like: structured records with small integers and repeats.
    let mut bin = Vec::with_capacity(size);
    while bin.len() < size {
        let v = r.next();
        bin.extend_from_slice(&((v % 1000) as u32).to_le_bytes());
        bin.extend_from_slice(&[0xE8, (v >> 8) as u8, (v >> 16) as u8 & 0x0F, 0, 0]);
        if v.is_multiple_of(5) {
            let back = (v as usize >> 20) % bin.len().max(1);
            let start = bin.len() - back.min(bin.len());
            let chunk: Vec<u8> = bin[start..(start + 64).min(bin.len())].to_vec();
            bin.extend_from_slice(&chunk);
        }
    }
    bin.truncate(size);

    let random: Vec<u8> = (0..(4 << 20)).map(|_| r.next() as u8).collect();

    let mut v = vec![
        ("text".into(), text),
        ("binary".into(), bin),
        ("random".into(), random),
    ];
    if let Some(path) = std::env::var_os("XZ_BENCH_FILE") {
        let data = std::fs::read(&path).expect("XZ_BENCH_FILE");
        v.push(("file".into(), data));
    }
    v
}
