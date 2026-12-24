//! The match finder on a second thread ([`EncoderOptions::match_finder_thread`]).
//!
//! The thread has its own window and searches every position; the encoder
//! gets the matches in batches. A binary tree is updated the same way by a
//! search and a skip, so the matches don't depend on what the encoder skips,
//! and the output is the same as with one thread. (That holds for the hash
//! chains too, but there a skip is much cheaper than a search.)

use super::lz_encoder::{MATCH_LEN_MAX, Match, Mf, MfAction};
use crate::filter::ChainEncoder;
use crate::options::EncoderOptions;
use alloc::vec::Vec;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::thread::{Builder, Scope};

/// Most positions in a batch.
const BATCH: usize = 1 << 14;
/// A batch with this many matches is full too. With [`QUEUE`], this bounds
/// the memory for matches to about 10 MiB.
const BATCH_MATCHES: usize = 4 * BATCH;
/// Batches waiting for the encoder.
const QUEUE: usize = 16;
/// Smaller inputs aren't worth starting a thread for.
const MIN_INPUT: usize = 64 << 10;

/// The matches of consecutive positions.
#[derive(Debug, Default)]
struct Batch {
    /// Number of matches at each position.
    counts: Vec<u16>,
    matches: Vec<Match>,
}

/// The encoder's end; unconnected by default.
#[derive(Debug, Default)]
pub(crate) struct Feed {
    /// New batches, and used ones on their way back. The mutex is never
    /// locked: it keeps the encoders `Sync`, which a `Receiver` isn't.
    channels: Option<Mutex<(Receiver<Batch>, Sender<Batch>)>>,
    batch: Batch,
    /// Next position and next match in `batch`.
    pos: usize,
    match_pos: usize,
}

impl Feed {
    #[cold]
    #[inline(never)]
    fn next_batch(&mut self) {
        let channels = self.channels.as_mut().expect("connected feed");
        let (rx, used) = channels.get_mut().expect("never locked");
        // Fails only if the thread panicked.
        let new = rx.recv().expect("match finder thread panicked");
        // The thread is gone once it has sent everything.
        let _ = used.send(core::mem::replace(&mut self.batch, new));
        self.pos = 0;
        self.match_pos = 0;
    }

    /// The matches at the next position; returns their number.
    #[inline]
    pub(super) fn find(&mut self, out: &mut [Match]) -> u32 {
        if self.pos == self.batch.counts.len() {
            self.next_batch();
        }
        let n = self.batch.counts[self.pos] as usize;
        self.pos += 1;
        let src = &self.batch.matches[self.match_pos..self.match_pos + n];
        // Usually a few matches: a loop beats a `memcpy` call.
        for (d, s) in out[..n].iter_mut().zip(src) {
            *d = *s;
        }
        self.match_pos += n;
        n as u32
    }

    /// Drops the matches of `amount` positions.
    pub(super) fn skip(&mut self, amount: u32) {
        let mut left = amount as usize;
        while left > 0 {
            if self.pos == self.batch.counts.len() {
                self.next_batch();
            }
            let n = left.min(self.batch.counts.len() - self.pos);
            let counts = &self.batch.counts[self.pos..self.pos + n];
            self.match_pos += counts.iter().map(|&c| c as usize).sum::<usize>();
            self.pos += n;
            left -= n;
        }
    }
}

/// Whether to encode `len` bytes, all given at once, with the thread: if it
/// is asked for, helps and there is only one Block.
pub(crate) fn applies(len: usize, opts: &EncoderOptions) -> bool {
    opts.match_finder_thread
        && !opts.is_multithreaded()
        && opts.lzma.mf.is_bt()
        && len >= MIN_INPUT
        && (opts.block_size == 0 || len as u64 <= opts.block_size)
}

/// Moves the match finder of the fresh `mf` to a new thread in `scope`. The
/// encoder must then encode exactly `data`, through a `chain` like the one
/// given here, and be dropped before `scope` ends. False if the thread
/// can't be started; `mf` is unusable then.
pub(crate) fn start<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    mf: &mut Mf,
    chain: ChainEncoder,
    data: &'env [u8],
) -> bool {
    let (tx, rx) = sync_channel(QUEUE);
    let (used_tx, used_rx) = channel();
    let finder = mf.split(Feed {
        channels: Some(Mutex::new((rx, used_tx))),
        ..Feed::default()
    });
    Builder::new()
        .name("xz-match-finder".into())
        .spawn_scoped(scope, move || find_all(finder, chain, data, &tx, &used_rx))
        .is_ok()
}

/// Sends the matches of all of `data`; stops early if the encoder is gone.
fn find_all(
    mut mf: Mf,
    mut chain: ChainEncoder,
    data: &[u8],
    tx: &SyncSender<Batch>,
    used: &Receiver<Batch>,
) {
    let mut found = [Match::default(); MATCH_LEN_MAX as usize + 1];
    let mut in_pos = 0;
    let mut batch = Batch::default();
    while mf.action == MfAction::Run {
        // The filters accept the encoder's input, so they can't fail here.
        if mf
            .fill_window(&mut chain, data, &mut in_pos, MfAction::Finish)
            .is_err()
        {
            return;
        }
        while mf.read_pos < mf.read_limit {
            let n = mf.find_raw(&mut found);
            batch.counts.push(n as u16);
            batch.matches.extend_from_slice(&found[..n as usize]);
            if batch.counts.len() == BATCH || batch.matches.len() >= BATCH_MATCHES {
                let mut next = used.try_recv().unwrap_or_default();
                next.counts.clear();
                next.matches.clear();
                if tx.send(core::mem::replace(&mut batch, next)).is_err() {
                    return;
                }
            }
        }
    }
    let _ = tx.send(batch);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lzma::lzma2_encoder::Lzma2Encoder;
    use crate::options::{LzmaOptions, MatchFinder};
    use crate::{BcjKind, Filter};
    use alloc::vec;

    /// Matches at all distances, incompressible stretches and long runs.
    fn mixed(n: usize) -> Vec<u8> {
        let mut x = 0x9E37_79B9u32;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as usize
        };
        let mut data = vec![0xE8];
        while data.len() < n {
            let len = 1 + rnd() % 2000;
            match rnd() % 4 {
                0 => (0..len).for_each(|_| data.push(rnd() as u8)),
                1 => (0..len).for_each(|_| data.push(b'a' + (rnd() % 4) as u8)),
                2 => data.resize(data.len() + len, 0),
                _ => {
                    let d = 1 + rnd() % data.len();
                    (0..len).for_each(|_| data.push(data[data.len() - d]));
                }
            }
        }
        data.truncate(n);
        data
    }

    /// The LZMA2 stream of `data`, written in pieces of `piece` bytes.
    fn lzma2(data: &[u8], o: &LzmaOptions, f: &[Filter], thread: bool, piece: usize) -> Vec<u8> {
        std::thread::scope(|s| {
            let mut lz = Lzma2Encoder::new_lz(o, f).unwrap();
            if thread {
                assert!(start(s, &mut lz.mf, ChainEncoder::new(f), data));
            }
            let mut out = Vec::new();
            let mut buf = vec![0; piece];
            let mut ip = 0;
            loop {
                let mut op = 0;
                let end = lz
                    .code(data, &mut ip, &mut buf, &mut op, MfAction::Finish)
                    .unwrap();
                out.extend_from_slice(&buf[..op]);
                if end {
                    return out;
                }
            }
        })
    }

    #[test]
    fn same_output() {
        let filters = [
            Filter::Bcj {
                kind: BcjKind::X86,
                start_offset: 0,
            },
            Filter::Delta { distance: 4 },
        ];
        // The window is about 600 KiB, so the largest input slides it.
        let sizes: &[usize] = if cfg!(miri) {
            &[300]
        } else {
            &[
                0,
                1,
                2,
                3,
                4,
                5,
                64,
                273,
                4096,
                BATCH,
                BATCH + 1,
                70_000,
                1_500_000,
            ]
        };
        let data = mixed(*sizes.last().unwrap());
        for mf in [
            MatchFinder::Hc4,
            MatchFinder::Bt2,
            MatchFinder::Bt3,
            MatchFinder::Bt4,
        ] {
            for nice_len in [8, 273] {
                // One case is enough for Miri, and takes long there.
                if cfg!(miri) && (mf, nice_len) != (MatchFinder::Bt4, 273) {
                    continue;
                }
                let o = LzmaOptions {
                    dict_size: 1 << 14,
                    mf,
                    nice_len,
                    ..LzmaOptions::default()
                };
                for &n in sizes {
                    for f in [&filters[..], &filters[..0]] {
                        if cfg!(miri) && f.is_empty() {
                            continue;
                        }
                        let one = lzma2(&data[..n], &o, f, false, 4096);
                        let two = lzma2(&data[..n], &o, f, true, 4096);
                        assert!(one == two, "{mf:?}, nice_len {nice_len}, {n} bytes, {f:?}");
                    }
                }
            }
        }
    }

    /// Dropping the encoder early must stop the thread, even with a full
    /// queue.
    #[test]
    fn dropped_encoder_stops_the_thread() {
        let data = mixed(if cfg!(miri) { 500 } else { 1_000_000 });
        std::thread::scope(|s| {
            let o = LzmaOptions {
                dict_size: 1 << 14,
                ..LzmaOptions::default()
            };
            let mut lz = Lzma2Encoder::new_lz(&o, &[]).unwrap();
            assert!(start(s, &mut lz.mf, ChainEncoder::new(&[]), &data));
            drop(lz);
        });
    }

    #[test]
    fn when_it_applies() {
        let on = EncoderOptions::preset(6).unwrap().match_finder_thread(true);
        assert!(applies(MIN_INPUT, &on));
        assert!(!applies(MIN_INPUT - 1, &on));
        assert!(!applies(1 << 20, &on.clone().match_finder_thread(false)));
        assert!(!applies(1 << 20, &on.clone().threads(2)));
        assert!(!applies(1 << 20, &on.clone().multithreaded(true)));
        assert!(applies(1 << 20, &on.clone().block_size(1 << 20)));
        assert!(!applies((1 << 20) + 1, &on.clone().block_size(1 << 20)));
        for preset in 0..=9 {
            let o = EncoderOptions::preset(preset).unwrap();
            assert_eq!(applies(1 << 20, &o.match_finder_thread(true)), preset >= 4);
        }
    }
}
