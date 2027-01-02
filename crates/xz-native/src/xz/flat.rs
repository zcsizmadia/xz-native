//! One-shot .xz decoding with the whole input in memory.
//!
//! Every Block starts with an LZMA2 dictionary reset, so a Block can be
//! decoded straight into the output `Vec`, which then serves as the
//! dictionary: no ring buffer, no wrapping and no copy from the dictionary to
//! the output. Without other filters, the integrity check runs on the fresh
//! output in L2-sized steps while it is still in cache.

use super::format::*;
use super::stream::{DecoderOptions, IndexDecoder, RecordHash, UnsupportedCheck};
use crate::check::{Check, CheckState};
use crate::error::{Error, Result};
use crate::filter::{ChainDecoder, Filter, InPlaceFilters};
use crate::lzma::dict::{Dict, DictBuf, EXTRA as DICT_EXTRA};
use crate::lzma::lzma2::Lzma2Decoder;
use crate::lzma::{LzCodec, Progress};
use alloc::vec;
use alloc::vec::Vec;

/// Threaded decoding: Blocks up to this size go through a buffer of the thread
/// (see [`decode_parallel`]). Only on Linux: on Windows the extra copy made
/// incompressible data 20-25% slower and gained nothing.
#[cfg(feature = "std")]
const SCRATCH_MAX: Option<usize> = if cfg!(target_os = "linux") {
    Some(4 << 20)
} else {
    None
};

/// Output decoded per step before filtering and checking it.
const STEP: usize = 256 << 10;
/// Largest plausible LZMA compression ratio, to bound up-front allocation
/// on claimed (not yet verified) sizes.
const MAX_RATIO: usize = 8192;

/// Whether an Index record's sizes are plausible enough to allocate the
/// Block's output up front: at most [`MAX_RATIO`] times its Unpadded Size.
#[cfg(feature = "std")]
pub(crate) fn plausible_block(unpadded_size: u64, uncompressed_size: u64) -> bool {
    uncompressed_size <= unpadded_size.saturating_mul(MAX_RATIO as u64)
}

fn take<'a>(input: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8]> {
    let s = input
        .get(*pos..pos.checked_add(n).ok_or(Error::Data)?)
        .ok_or(Error::Truncated)?;
    *pos += n;
    Ok(s)
}

/// Walks the LZMA2 chunk headers. Returns the uncompressed size and the
/// compressed length including the end marker.
fn lzma2_sizes(input: &[u8]) -> Result<(u64, usize)> {
    let mut p = 0;
    let mut total = 0u64;
    loop {
        let c = *input.get(p).ok_or(Error::Truncated)?;
        p += 1;
        let (uncompressed, compressed) = match c {
            0x00 => return Ok((total, p)),
            0x01 | 0x02 => {
                let h = take(input, &mut p, 2)?;
                let u = u16::from_be_bytes([h[0], h[1]]) as usize + 1;
                (u, u)
            }
            0x80.. => {
                let h = take(input, &mut p, if c >= 0xC0 { 5 } else { 4 })?;
                let u = ((c as usize & 0x1F) << 16 | (h[0] as usize) << 8 | h[1] as usize) + 1;
                (u, u16::from_be_bytes([h[2], h[3]]) as usize + 1)
            }
            _ => return Err(Error::Data),
        };
        total += uncompressed as u64;
        take(input, &mut p, compressed)?;
    }
}

/// The input ends inside a Block. liblzma decodes up to the end of the input
/// before it reports truncation, so corrupt data before the cut is a data
/// error. Decode the Block again, streaming, to find out which it is.
#[cold]
fn truncated_block_error(area: &[u8], hdr: &BlockHeader) -> Error {
    let mut chain = match ChainDecoder::new(&hdr.filters, hdr.uncompressed_size) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let mut buf = vec![0u8; STEP];
    let mut ip = 0;
    let mut total = 0u64;
    loop {
        let (used, written, progress) = match chain.decode(&area[ip..], &mut buf) {
            Ok(r) => r,
            Err(e) => return e,
        };
        ip += used;
        total += written as u64;
        if hdr.uncompressed_size.is_some_and(|u| total > u) {
            return Error::Data;
        }
        if progress == Progress::End || (used == 0 && written == 0) {
            return Error::Truncated;
        }
    }
}

/// The input that can hold a Block's Compressed Data, and whether it ends
/// before the declared end of that data.
fn block_area<'a>(input: &'a [u8], hdr: &BlockHeader) -> (&'a [u8], bool) {
    match hdr.compressed_size.map(usize::try_from) {
        Some(Ok(c)) if c <= input.len() => (&input[..c], false),
        Some(_) => (input, true),
        None => (input, false),
    }
}

/// The uncompressed size and the compressed length of a Block, from its
/// LZMA2 chunk headers and checked against its header.
/// [`Error::Truncated`] means that the input ends inside the Block.
fn block_sizes(input: &[u8], hdr: &BlockHeader) -> Result<(u64, usize)> {
    let (area, cut) = block_area(input, hdr);
    let (total, comp_len) = match lzma2_sizes(area) {
        // Like liblzma: running out of the declared Compressed Size is a
        // data error, running out of input means decoding up to the cut.
        Err(Error::Truncated) if hdr.compressed_size.is_some() && !cut => {
            return Err(Error::Data);
        }
        r => r?,
    };
    if hdr.uncompressed_size.is_some_and(|u| u != total)
        || hdr.compressed_size.is_some_and(|c| c != comp_len as u64)
        || total > VLI_MAX
    {
        return Err(Error::Data);
    }
    Ok((total, comp_len))
}

/// Decodes one Block (after its header) and appends it to `out`. Returns the
/// bytes consumed (Compressed Data, Block Padding and Check) and the
/// Index record.
pub(crate) fn decode_block(
    input: &[u8],
    out: &mut Vec<u8>,
    hdr: &BlockHeader,
    check: Check,
    verify: bool,
) -> Result<(usize, u64, u64)> {
    let (total, comp_len) = match block_sizes(input, hdr) {
        Err(Error::Truncated) => {
            return Err(truncated_block_error(block_area(input, hdr).0, hdr));
        }
        r => r?,
    };
    let start = out.len();
    let target = usize::try_from(total)
        .ok()
        .and_then(|t| start.checked_add(t))
        .ok_or(Error::MemLimit)?;
    // Plus the slack that the LZMA decoder's over-copying needs past the end.
    out.reserve(total.min(comp_len.saturating_mul(MAX_RATIO) as u64) as usize + DICT_EXTRA);
    crate::hugepage::hint_spare(out);

    let mut dict = Dict::new_flat(core::mem::take(out), start, lzma2_dict(hdr));
    let check_kind = if verify { check } else { Check::None };
    let r = decode_flat(
        &mut dict,
        &input[..comp_len],
        hdr,
        start,
        target,
        check_kind,
    );
    // The caller's buffer goes back on every path, errors included.
    *out = dict.into_buf();
    out.truncate(if r.is_ok() { target } else { start });
    let (pos, unpadded) = finish_block(input, comp_len, hdr, check, r?)?;
    Ok((pos, unpadded, total))
}

/// [`decode_block`] into the start of `out`, which must have room for the
/// Block. Nothing after the Block is written. The errors only say that the
/// Block didn't decode: the caller finds the exact one.
fn decode_block_to_slice(
    input: &[u8],
    out: &mut [u8],
    hdr: &BlockHeader,
    check: Check,
    verify: bool,
) -> Result<(usize, u64, u64)> {
    let (total, comp_len) = block_sizes(input, hdr)?;
    let out = usize::try_from(total)
        .ok()
        .and_then(|t| out.get_mut(..t))
        .ok_or(Error::BufferTooSmall)?;
    let target = out.len();
    let mut dict = Dict::new_flat(out, 0, lzma2_dict(hdr));
    let check_kind = if verify { check } else { Check::None };
    let cs = decode_flat(&mut dict, &input[..comp_len], hdr, 0, target, check_kind)?;
    let (pos, unpadded) = finish_block(input, comp_len, hdr, check, cs)?;
    Ok((pos, unpadded, total))
}

fn lzma2_dict(hdr: &BlockHeader) -> u32 {
    let Some(&Filter::Lzma2 { dict_size }) = hdr.filters.last() else {
        unreachable!("validated chain")
    };
    dict_size
}

/// Checks the Block Padding and the Check after the Compressed Data.
/// Returns the bytes consumed and the Unpadded Size.
fn finish_block(
    input: &[u8],
    comp_len: usize,
    hdr: &BlockHeader,
    check: Check,
    cs: CheckState,
) -> Result<(usize, u64)> {
    let mut pos = comp_len;
    let pad = (4 - comp_len % 4) % 4;
    if take(input, &mut pos, pad)?.iter().any(|&b| b != 0) {
        return Err(Error::Data);
    }
    let stored = take(input, &mut pos, check.size())?;
    let mut computed = [0u8; 64];
    let n = cs.finish(&mut computed);
    if n > 0 && computed[..n] != *stored {
        return Err(Error::CheckMismatch);
    }
    let unpadded = (hdr.header_size + comp_len + check.size()) as u64;
    if unpadded > UNPADDED_SIZE_MAX {
        return Err(Error::Data);
    }
    Ok((pos, unpadded))
}

/// The decode loop of [`decode_block`]: decodes `comp` into the flat
/// dictionary up to `target`. Returns the check state over the output.
fn decode_flat<B: DictBuf>(
    dict: &mut Dict<B>,
    comp: &[u8],
    hdr: &BlockHeader,
    start: usize,
    target: usize,
    check: Check,
) -> Result<CheckState> {
    let mut lz = Lzma2Decoder::new();
    let mut filters = InPlaceFilters::new(&hdr.filters, start);
    let has_filters = hdr.filters.len() > 1;
    let mut cs = CheckState::new(check);
    let mut ip = 0;
    let mut checked = start;
    loop {
        let lim = (dict.pos + STEP).min(target);
        dict.buf.grow(lim, target);
        dict.limit = lim;
        let before = (ip, dict.pos);
        let (used, progress) = lz.code(dict, &comp[ip..])?;
        ip += used;
        let reset = dict.need_reset;
        if reset {
            dict.reset();
        }
        let end = progress == Progress::End;
        // The output is also the dictionary, so filters may only rewrite it
        // once LZMA2 is done with it. Without filters, check while the
        // data is still in cache.
        if end || !has_filters {
            let done = filters.process(&mut dict.buf, start, dict.pos, end);
            cs.update(&dict.buf[checked..done]);
            checked = done;
        }
        if end {
            break;
        }
        if !reset && before == (ip, dict.pos) {
            return Err(if ip == comp.len() {
                Error::Truncated
            } else {
                Error::Data
            });
        }
    }
    if dict.pos != target || ip != comp.len() {
        return Err(Error::Data);
    }
    Ok(cs)
}

/// Decodes complete .xz data. Equivalent to driving [`super::stream::XzDecoder`]
/// over the whole input, but faster.
pub(crate) fn decompress(input: &[u8], opts: &DecoderOptions) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    decompress_into(input, opts, &mut out)?;
    Ok(out)
}

/// [`decompress`], appending to `out`. On error `out` is restored to its
/// original length.
pub(crate) fn decompress_into(
    input: &[u8],
    opts: &DecoderOptions,
    out: &mut Vec<u8>,
) -> Result<()> {
    let start = out.len();
    let r = decode_streams(input, opts, |input, hdr, check| {
        decode_block(input, out, hdr, check, !opts.ignore_check)
    });
    if r.is_err() {
        out.truncate(start);
    }
    r
}

/// [`decompress`] into the start of `out`; returns the size. The errors only
/// say that it didn't work (or that the data doesn't fit): the caller finds
/// the exact one with the streaming decoder.
pub(crate) fn decompress_to_slice(
    input: &[u8],
    opts: &DecoderOptions,
    out: &mut [u8],
) -> Result<usize> {
    let mut op = 0;
    decode_streams(input, opts, |input, hdr, check| {
        let r = decode_block_to_slice(input, &mut out[op..], hdr, check, !opts.ignore_check)?;
        op += r.2 as usize;
        Ok(r)
    })?;
    Ok(op)
}

/// Walks the Streams of a file. `block` decodes a Block from the input after
/// its header, like [`decode_block`].
fn decode_streams(
    input: &[u8],
    opts: &DecoderOptions,
    mut block: impl FnMut(&[u8], &BlockHeader, Check) -> Result<(usize, u64, u64)>,
) -> Result<()> {
    let mut pos = 0;
    let mut first = true;
    loop {
        let h: &[u8; 12] = take(input, &mut pos, STREAM_HEADER_SIZE)?
            .try_into()
            .unwrap();
        let flags = match decode_stream_header(h) {
            Err(Error::Format) if !first => return Err(Error::Data),
            r => r?,
        };
        let check = flags.check;
        if opts.unsupported_check == UnsupportedCheck::Fail
            && matches!(check, Check::Unsupported { .. })
        {
            return Err(Error::Options);
        }

        let mut blocks = RecordHash::default();
        while *input.get(pos).ok_or(Error::Truncated)? != 0 {
            let size = (input[pos] as usize + 1) * 4;
            let hdr = decode_block_header(take(input, &mut pos, size)?, check)?;
            let mem: u64 = hdr.filters.iter().map(|f| f.decoder_mem_usage()).sum();
            if mem > opts.memlimit {
                return Err(Error::MemLimit);
            }
            let (used, unpadded, uncompressed) = block(&input[pos..], &hdr, check)?;
            pos += used;
            blocks.add(unpadded, uncompressed)?;
        }

        let mut index = IndexDecoder::new();
        let (used, done) = index.feed(&input[pos..], Some(&blocks))?;
        pos += used;
        if !done {
            return Err(Error::Truncated);
        }
        let f: &[u8; 12] = take(input, &mut pos, STREAM_HEADER_SIZE)?
            .try_into()
            .unwrap();
        let (footer_flags, backward) = decode_stream_footer(f)?;
        if footer_flags != flags || backward != index.total_size() {
            return Err(Error::Data);
        }
        first = false;

        if !opts.concatenated {
            // Like `xz --single-stream` and lzma_stream_buffer_decode, the
            // rest of the input is ignored.
            return Ok(());
        }
        let pad = input[pos..].iter().take_while(|&&b| b == 0).count();
        pos += pad;
        if pad % 4 != 0 {
            return Err(Error::Data);
        }
        if pos == input.len() {
            break;
        }
    }
    if pos != input.len() {
        // Like `xz`, trailing data after the end is an error.
        return Err(Error::Data);
    }
    Ok(())
}

/// Decodes one Block of a parsed file into `out`, which has the size from its
/// Index record. The Block must match that record.
#[cfg(feature = "std")]
fn decode_entry(
    input: &[u8],
    b: &crate::seek::BlockEntry,
    opts: &DecoderOptions,
    out: &mut [u8],
) -> Result<()> {
    let start = usize::try_from(b.compressed_offset).map_err(|_| Error::Data)?;
    let end = usize::try_from(b.compressed_offset + b.unpadded_size.next_multiple_of(4))
        .map_err(|_| Error::Data)?;
    let block = input.get(start..end).ok_or(Error::Data)?;
    let size = (*block.first().ok_or(Error::Data)? as usize + 1) * 4;
    if block[0] == 0 || size > block.len() {
        return Err(Error::Data);
    }
    let hdr = decode_block_header(&block[..size], b.check)?;
    let mem: u64 = hdr.filters.iter().map(|f| f.decoder_mem_usage()).sum();
    if mem > opts.memlimit {
        return Err(Error::MemLimit);
    }
    let (used, unpadded, uncompressed) =
        decode_block_to_slice(&block[size..], out, &hdr, b.check, !opts.ignore_check)?;
    if size + used != block.len()
        || unpadded != b.unpadded_size
        || uncompressed != b.uncompressed_size
    {
        return Err(Error::Data);
    }
    Ok(())
}

/// Multithreaded [`decompress`]: decodes the Blocks of a multi-Block file in
/// parallel, located through the Index. Any problem, including an Index that
/// can't be parsed, falls back to the single-threaded decoder, so results and
/// errors are the same as without threads.
#[cfg(feature = "std")]
pub(crate) fn decompress_threads(input: &[u8], opts: &DecoderOptions) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    decompress_threads_into(input, opts, &mut out)?;
    Ok(out)
}

/// The Blocks of a file to decode in parallel and the number of threads, or
/// `None` to decode on one thread.
#[cfg(feature = "std")]
fn parallel_plan(
    input: &[u8],
    opts: &DecoderOptions,
) -> Option<(Vec<crate::seek::BlockEntry>, usize)> {
    let threads = super::mt::thread_count(opts.threads);
    if threads < 2 || !opts.concatenated {
        return None;
    }
    let blocks = crate::seek::parse_slice(input, opts).ok()?;
    // The sizes come from the Index, before any Block is verified. Leave
    // implausible ones to the single-threaded decoder, which allocates as
    // it decodes.
    if blocks.len() < 2
        || !blocks
            .iter()
            .all(|b| plausible_block(b.unpadded_size, b.uncompressed_size))
    {
        return None;
    }
    // As in the streaming decoder, the Blocks being decoded count towards
    // memlimit_threading (and memlimit): as many workers as fit, and one
    // thread if that's one.
    let largest = blocks
        .iter()
        .map(|b| b.uncompressed_size)
        .max()
        .unwrap_or(0);
    let room = opts.memlimit_threading.min(opts.memlimit);
    let fit = usize::try_from(room / largest.max(1)).unwrap_or(usize::MAX);
    let threads = threads.min(fit);
    (threads >= 2).then_some((blocks, threads))
}

/// The part of `scratch` to decode a Block of `len` bytes into, or `None` to
/// decode it in place: it is too large (see [`SCRATCH_MAX`]), or there is no
/// memory for the buffer.
#[cfg(feature = "std")]
fn scratch_for(scratch: &mut Vec<u8>, len: usize) -> Option<&mut [u8]> {
    if len > SCRATCH_MAX? {
        return None;
    }
    let size = len.max(scratch.len());
    scratch.try_reserve(size - scratch.len()).ok()?;
    scratch.resize(size, 0);
    Some(&mut scratch[..len])
}

/// A Block and the part of the output that it decodes into.
#[cfg(feature = "std")]
type Job<'b, 'o> = (&'b crate::seek::BlockEntry, std::sync::Mutex<&'o mut [u8]>);

/// Divides `out` among `blocks`, in the order in which to decode them: the
/// largest compressed size, so about the longest time, first. In file order, a
/// long Block near the end kept one thread busy while the others had nothing
/// left to do (#258).
#[cfg(feature = "std")]
fn jobs<'b, 'o>(blocks: &'b [crate::seek::BlockEntry], out: &'o mut [u8]) -> Vec<Job<'b, 'o>> {
    let mut jobs = Vec::with_capacity(blocks.len());
    let mut rest = out;
    for b in blocks {
        let (slot, r) = rest.split_at_mut(b.uncompressed_size as usize);
        jobs.push((b, std::sync::Mutex::new(slot)));
        rest = r;
    }
    jobs.sort_by_key(|(b, _)| core::cmp::Reverse(b.unpadded_size));
    jobs
}

/// Decodes `blocks` in parallel into `out`, which has exactly their size.
/// Returns whether everything decoded.
///
/// On Linux, small Blocks are decoded into a buffer that the worker reuses,
/// then copied. Writing straight into fresh memory saves the copy, but every
/// first write to a huge page holds the process's memory map while the kernel
/// clears 2 MiB, and starting a thread needs the same lock. So the first
/// workers held up the start of the others: 25% less speed with 32 threads and
/// 1 MiB Blocks (#253). Large Blocks take long enough for that not to matter,
/// and are decoded in place.
#[cfg(feature = "std")]
fn decode_parallel(
    input: &[u8],
    opts: &DecoderOptions,
    blocks: &[crate::seek::BlockEntry],
    threads: usize,
    out: &mut [u8],
) -> bool {
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let jobs = jobs(blocks, out);
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let spawned = std::thread::scope(|s| {
        let mut spawned = 0;
        for _ in 0..threads.min(blocks.len()) {
            let r = std::thread::Builder::new().spawn_scoped(s, || {
                let mut scratch = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= jobs.len() || failed.load(Ordering::Relaxed) {
                        break;
                    }
                    let (block, slot) = &jobs[i];
                    let mut slot = slot.lock().unwrap();
                    let r = match scratch_for(&mut scratch, slot.len()) {
                        Some(buf) => decode_entry(input, block, opts, buf)
                            .map(|()| slot.copy_from_slice(buf)),
                        None => decode_entry(input, block, opts, &mut slot),
                    };
                    if r.is_err() {
                        failed.store(true, Ordering::Relaxed);
                    }
                }
            });
            // If the OS refuses more threads, the ones there are do the
            // work.
            if r.is_err() {
                break;
            }
            spawned += 1;
        }
        spawned
    });
    spawned > 0 && !failed.load(Ordering::Relaxed)
}

/// [`decompress_to_slice`] with threads.
#[cfg(feature = "std")]
pub(crate) fn decompress_threads_to_slice(
    input: &[u8],
    opts: &DecoderOptions,
    out: &mut [u8],
) -> Result<usize> {
    if opts.threads > super::mt::THREADS_MAX {
        return Err(Error::Options);
    }
    let Some((blocks, threads)) = parallel_plan(input, opts) else {
        return decompress_to_slice(input, opts, out);
    };
    let total = blocks
        .last()
        .map_or(0, |b| b.uncompressed_offset + b.uncompressed_size);
    let out = usize::try_from(total)
        .ok()
        .and_then(|t| out.get_mut(..t))
        .ok_or(Error::BufferTooSmall)?;
    if decode_parallel(input, opts, &blocks, threads, out) {
        Ok(out.len())
    } else {
        Err(Error::Data)
    }
}

/// [`decompress_threads`], appending to `out` like [`decompress_into`].
#[cfg(feature = "std")]
pub(crate) fn decompress_threads_into(
    input: &[u8],
    opts: &DecoderOptions,
    out: &mut Vec<u8>,
) -> Result<()> {
    if opts.threads > super::mt::THREADS_MAX {
        return Err(Error::Options);
    }
    let Some((blocks, threads)) = parallel_plan(input, opts) else {
        return decompress_into(input, opts, out);
    };
    let total = blocks
        .last()
        .map_or(0, |b| b.uncompressed_offset + b.uncompressed_size);
    let base = out.len();
    let Some(total) = usize::try_from(total).ok().filter(|t| {
        base.checked_add(*t)
            .is_some_and(|n| n <= isize::MAX as usize)
    }) else {
        return decompress_into(input, opts, out);
    };

    // The output is allocated once, so there are no per-Block allocations and
    // no serial concatenation. If that fails, the single-threaded decoder
    // allocates as it decodes.
    if base == 0 && out.capacity() < total {
        // Fresh zeroed pages: the workers fault them in in parallel.
        match crate::lzma::dict::zeroed(total) {
            Ok(v) => *out = v,
            Err(_) => return decompress_into(input, opts, out),
        }
    } else {
        if out.try_reserve(total).is_err() {
            return decompress_into(input, opts, out);
        }
        out.resize(base + total, 0);
    }
    if !decode_parallel(input, opts, &blocks, threads, &mut out[base..]) {
        // Report exactly what the single-threaded decoder reports.
        out.truncate(base);
        return decompress_into(input, opts, out);
    }
    Ok(())
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    #[test]
    fn plausible_block_ratio() {
        assert!(plausible_block(10, 10 * 8192));
        assert!(!plausible_block(10, 10 * 8192 + 1));
        assert!(plausible_block(10, 0));
        assert!(plausible_block(u64::MAX, u64::MAX));
        assert!(!plausible_block(0, 1));
    }

    // The public functions decode again with the streaming (or the
    // single-threaded) decoder when a function here fails, so only calling
    // these directly shows that the fast paths work.

    const BLOCK: usize = 10_000;

    /// Text in Blocks of [`BLOCK`] bytes, the last one shorter.
    fn sample(blocks: usize) -> (Vec<u8>, Vec<u8>) {
        let data: Vec<u8> = b"the fast path must work by itself "
            .iter()
            .copied()
            .cycle()
            .take(blocks * BLOCK - 1234)
            .collect();
        let opts = crate::EncoderOptions::preset(1)
            .unwrap()
            .block_size(BLOCK as u64);
        let packed = crate::compress_with_options(&data, &opts).unwrap();
        (data, packed)
    }

    /// `packed` with a wrong Check in its first Block.
    fn bad_check(packed: &[u8]) -> Vec<u8> {
        let first = &crate::seek::parse_slice(packed, &DecoderOptions::new()).unwrap()[0];
        let mut bad = packed.to_vec();
        // The Check is the end of the Unpadded Size, after the Block Padding.
        let end = first.compressed_offset + first.unpadded_size.next_multiple_of(4);
        let last = end as usize - 1;
        bad[last] = !bad[last];
        bad
    }

    /// The order changes only the speed (#258), so the other tests can't see it.
    #[test]
    fn jobs_start_with_the_largest_compressed_block() {
        // Sizes in the output that don't follow the compressed ones.
        let mut packed = Vec::new();
        let (small, _) = sample(1);
        for data in [
            vec![7u8; 90_000],
            small[..3_000].to_vec(),
            vec![1; 10],
            small,
        ] {
            packed.extend(crate::compress(&data, 0).unwrap());
        }
        let expected = crate::decompress(&packed).unwrap();
        let opts = DecoderOptions::new().threads(4);
        let (blocks, _) = parallel_plan(&packed, &opts).unwrap();
        let mut out = vec![0; expected.len()];
        let jobs = jobs(&blocks, &mut out);
        assert!(jobs.is_sorted_by(|a, b| a.0.unpadded_size >= b.0.unpadded_size));
        assert!(!blocks.is_sorted_by(|a, b| a.unpadded_size >= b.unpadded_size));
        for (block, slot) in jobs {
            decode_entry(&packed, block, &opts, slot.into_inner().unwrap()).unwrap();
        }
        assert!(out == expected);
    }

    /// Which Blocks go through the buffer changes only the speed (#253), so the
    /// other tests can't see it.
    #[test]
    fn small_blocks_use_the_scratch_buffer() {
        let linux = cfg!(target_os = "linux");
        let mut buf = Vec::new();
        for (len, small) in [
            (1000, true),
            (10, true),
            (4_194_304, true),
            (4_194_305, false),
        ] {
            let part = scratch_for(&mut buf, len).map(|b| b.len());
            assert_eq!(part, (linux && small).then_some(len), "{len}");
        }
        // It grows to the largest Block and no further.
        assert_eq!(buf.len(), if linux { 4_194_304 } else { 0 });
        assert!(buf.capacity() < 4_194_304 + 1000);
    }

    /// Blocks on both sides of the Linux `SCRATCH_MAX` in one file, in both
    /// orders, with more Blocks than threads so that the buffers are reused.
    #[test]
    #[cfg_attr(miri, ignore = "too much data for Miri")]
    fn threads_mix_small_and_large_blocks() {
        const LIMIT: usize = 4 << 20;
        let data: Vec<u8> = (0..2 * LIMIT as u32 + 70_000)
            .map(|i| ((i / 7) ^ (i >> 9)) as u8)
            .collect();
        let pack = |data: &[u8], block: usize| {
            let opts = crate::EncoderOptions::preset(0)
                .unwrap()
                .block_size(block as u64);
            crate::compress_with_options(data, &opts).unwrap()
        };
        let (head, tail) = data.split_at(LIMIT + 1);
        // Streams of one large Block, of small ones, and of one at the limit
        // followed by a small one.
        let mut packed = pack(head, LIMIT + 1);
        packed.extend(pack(&tail[..LIMIT / 4], 300_000));
        packed.extend(pack(&tail[LIMIT / 4..], LIMIT));
        packed.extend(pack(&data, LIMIT));
        let expected = [&data[..], &data[..]].concat();
        for threads in [2, 3, 8] {
            let opts = DecoderOptions::new().threads(threads);
            assert!(decompress_threads(&packed, &opts).unwrap() == expected);
            let mut out = vec![0xA5; expected.len() + 40];
            assert_eq!(
                decompress_threads_to_slice(&packed, &opts, &mut out),
                Ok(expected.len())
            );
            assert!(out[..expected.len()] == expected[..]);
            assert!(out[expected.len()..].iter().all(|&b| b == 0xA5));
        }
    }

    #[test]
    fn slice_fast_path_decodes() {
        let (data, packed) = sample(3);
        for threads in [1, 2, 4, crate::xz::mt::THREADS_MAX] {
            let opts = DecoderOptions::new().threads(threads);
            for extra in [0, 100] {
                let mut out = vec![0; data.len() + extra];
                assert_eq!(
                    decompress_to_slice(&packed, &opts, &mut out),
                    Ok(data.len())
                );
                assert!(out[..data.len()] == data);
                out.fill(0);
                assert_eq!(
                    decompress_threads_to_slice(&packed, &opts, &mut out),
                    Ok(data.len()),
                    "threads={threads}"
                );
                assert!(out[..data.len()] == data, "threads={threads}");
            }
        }
        let opts = DecoderOptions::new().threads(crate::xz::mt::THREADS_MAX + 1);
        assert_eq!(
            decompress_threads_to_slice(&packed, &opts, &mut vec![0; data.len()]),
            Err(Error::Options)
        );
    }

    #[test]
    fn slice_fast_path_verifies_checks() {
        let (data, packed) = sample(3);
        let bad = bad_check(&packed);
        let opts = DecoderOptions::new().threads(2);
        let mut out = vec![0; data.len()];
        assert_eq!(
            decompress_to_slice(&bad, &opts, &mut out),
            Err(Error::CheckMismatch)
        );
        assert!(decompress_threads_to_slice(&bad, &opts, &mut out).is_err());
        let opts = opts.ignore_check(true);
        for f in [decompress_to_slice, decompress_threads_to_slice] {
            out.fill(0);
            assert_eq!(f(&bad, &opts, &mut out), Ok(data.len()));
            assert!(out == data);
        }
    }

    #[test]
    fn blocks_decode_in_parallel() {
        let (data, packed) = sample(3);
        let opts = DecoderOptions::new().threads(2);
        let (blocks, threads) = parallel_plan(&packed, &opts).unwrap();
        let mut out = vec![0; data.len()];
        assert!(decode_parallel(&packed, &opts, &blocks, threads, &mut out));
        assert!(out == data);
        assert!(!decode_parallel(
            &bad_check(&packed),
            &opts,
            &blocks,
            threads,
            &mut out
        ));
    }

    #[test]
    fn parallel_plan_blocks_and_threads() {
        let plan = |packed: &[u8], opts: DecoderOptions| {
            parallel_plan(packed, &opts).map(|(blocks, threads)| (blocks.len(), threads))
        };
        let opts = DecoderOptions::new();
        let (_, two) = sample(2);
        let (_, three) = sample(3);
        assert_eq!(plan(&two, opts.threads(2)), Some((2, 2)));
        assert_eq!(plan(&three, opts.threads(4)), Some((3, 4)));
        // One thread, one Block, or data that may follow the Stream.
        assert_eq!(plan(&three, opts.threads(1)), None);
        assert_eq!(plan(&sample(1).1, opts.threads(4)), None);
        assert_eq!(plan(&three, opts.threads(4).concatenated(false)), None);
        assert_eq!(plan(&three[..three.len() - 1], opts.threads(4)), None);

        // As many threads as Blocks fit in the limit.
        let fits = |n: usize| (n * BLOCK) as u64;
        let opts = opts.threads(4);
        assert_eq!(plan(&three, opts.memlimit_threading(fits(3))), Some((3, 3)));
        assert_eq!(
            plan(&three, opts.memlimit_threading(fits(3) - 1)),
            Some((3, 2))
        );
        assert_eq!(plan(&three, opts.memlimit_threading(fits(2) - 1)), None);
    }
}
