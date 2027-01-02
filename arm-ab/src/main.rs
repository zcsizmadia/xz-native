//! arm-ab <rounds> <files..>: one-shot decoding of whole files at -6, every
//! codec once per round in rotating order. Prints per codec the geometric mean
//! over the files of its median time relative to `base` in the same round.
use std::{hint::black_box, time::Instant};
type D = (&'static str, fn(&[u8], &mut [u8]));
fn rsc(s: &[u8], o: &mut [u8]) {
    use rscodec::xz::{Decoder, Limits, dictionary_bytes};
    let dict = dictionary_bytes(s).unwrap().unwrap();
    let limits = Limits { input_bytes: u64::MAX, output_bytes: o.len() as u64 };
    let p = Decoder::new(vec![0; o.len().min(dict as usize)], limits).decode(s, o, usize::MAX).unwrap();
    assert_eq!((p.status, p.written), (rscodec::stream::Status::Done, o.len()));
}
fn c(s: &[u8], o: &mut [u8]) {
    let mut d = liblzma::stream::Stream::new_stream_decoder(u64::MAX, 0).unwrap();
    d.process(s, o, liblzma::stream::Action::Finish).unwrap();
    assert_eq!(d.total_out() as usize, o.len());
}
fn main() {
    let cs: [D; 7] = [
        ("base", |s, o| assert_eq!(base::decompress_to_slice(s, o).unwrap(), o.len())),
        ("base2", |s, o| assert_eq!(base2::decompress_to_slice(s, o).unwrap(), o.len())),
        ("c1", |s, o| assert_eq!(c1::decompress_to_slice(s, o).unwrap(), o.len())),
        ("c2", |s, o| assert_eq!(c2::decompress_to_slice(s, o).unwrap(), o.len())),
        ("cand", |s, o| assert_eq!(cand::decompress_to_slice(s, o).unwrap(), o.len())),
        ("rscodec", rsc),
        ("liblzma", c),
    ];
    let k = cs.len();
    let a: Vec<String> = std::env::args().collect();
    let rounds: usize = a[1].parse().unwrap();
    let mut log = vec![0f64; k];
    let (mut in64, n) = (vec![vec![Vec::new(); k]; 1], a.len() - 2);
    println!("| file | base MiB/s | {} |", cs[1..].iter().map(|c| c.0).collect::<Vec<_>>().join(" | "));
    println!("|---|---|{}", "---|".repeat(k - 1));
    let med = |v: &mut Vec<f64>| { v.sort_by(f64::total_cmp); v[v.len() / 2] };
    let mut small: Vec<(Vec<u8>, usize)> = Vec::new();
    for path in &a[2..] {
        let data = std::fs::read(path).unwrap();
        let src = base::compress(&data, 6).unwrap();
        for p in data.chunks(64 << 10).step_by(37).take(8) { small.push((base::compress(p, 6).unwrap(), p.len())) }
        let mut out = vec![1u8; data.len()];
        let mut r = vec![Vec::new(); k];
        let mut b = Vec::new();
        for i in 0..rounds {
            let mut t = vec![0f64; k];
            for j in 0..k { let j = (i + j) % k; let s = Instant::now(); cs[j].1(black_box(&src), &mut out); t[j] = s.elapsed().as_secs_f64(); if i == 0 { assert!(out == data, "{} {path}", cs[j].0); out.fill(1) } }
            for j in 0..k { r[j].push(t[j] / t[0]) }
            b.push(t[0]);
        }
        let m: Vec<f64> = r.iter_mut().map(med).collect();
        for j in 0..k { log[j] += m[j].ln() }
        println!("| {} | {:.1} |{}", path.rsplit('/').next().unwrap(), data.len() as f64 / 1048576.0 / med(&mut b), m[1..].iter().map(|x| format!(" {x:.3} |")).collect::<String>());
    }
    println!("| **geomean** | |{}", log[1..].iter().map(|x| format!(" **{:.3}** |", (x / n as f64).exp())).collect::<String>());
    // All the 64 KiB pieces in one go.
    let mut out = vec![1u8; 64 << 10];
    for i in 0..rounds * 10 { let mut t = vec![0f64; k]; for j in 0..k { let j = (i + j) % k; let s = Instant::now(); for (p, l) in &small { cs[j].1(black_box(p), &mut out[..*l]) } t[j] = s.elapsed().as_secs_f64() } for j in 0..k { in64[0][j].push(t[j] / t[0]) } }
    println!("| 64 KiB pieces | |{}", (1..k).map(|j| format!(" {:.3} |", med(&mut in64[0][j]))).collect::<String>());
}
