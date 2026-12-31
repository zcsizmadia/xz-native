//! Streaming .xz decoder (liblzma `stream_decoder.c`, `block_decoder.c`,
//! `index_decoder.c` and `index_hash.c`).

use super::format::*;
use crate::check::{Check, CheckState, Crc32, crc64};
use crate::error::{Error, Result};
use crate::filter::ChainDecoder;
use crate::lzma::Progress;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::task::{Context, Poll, Waker};

/// Status returned by streaming decoders and encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Status {
    /// Call again with more input and/or output space.
    Ok,
    /// The end of the stream(s) was reached.
    StreamEnd,
}

/// What the .xz decoders do with a Stream whose check type this
/// implementation can't verify ([`Check::Unsupported`]; xz 5.8.5 knows
/// none it can't verify, but the format reserves IDs for future ones).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UnsupportedCheck {
    /// Decode without verifying the check, as liblzma does by default.
    #[default]
    Ignore,
    /// Like `Ignore`, but first report it with [`Error::UnsupportedCheck`],
    /// once per Stream; decoding goes on with the next call or read, like
    /// liblzma's `LZMA_TELL_UNSUPPORTED_CHECK` (as `xz -d` uses it to
    /// warn). [`XzDecoder`], [`crate::AutoDecoder`] and the readers report
    /// it; the one-shot functions and `XzSeekableReader` ignore it.
    Report,
    /// Fail with [`Error::Options`].
    Fail,
}

/// Options for the decoders ([`XzDecoder`], `XzReader`, the one-shot
/// functions, and the `.lzma` and `.lz` decoders, which use the fields that
/// apply to their format).
///
/// ```
/// use xz_native::DecoderOptions;
/// let opts = DecoderOptions::new().memlimit(256 << 20).threads(0);
/// ```
///
/// `#[non_exhaustive]`: it can't be built with a struct literal outside
/// this crate, so fields can be added in later versions.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct DecoderOptions {
    /// Memory usage limit in bytes (default: unlimited).
    pub memlimit: u64,
    /// Decode concatenated .xz streams (default: true, like `xz`). When
    /// false, decoding stops after the first Stream and the input after it
    /// is ignored (left unread by the readers), like `xz --single-stream`.
    pub concatenated: bool,
    /// Don't verify the integrity check (default: false).
    pub ignore_check: bool,
    /// What to do with a check type this implementation can't verify
    /// (default: [`UnsupportedCheck::Ignore`], as liblzma does).
    pub unsupported_check: UnsupportedCheck,
    /// With threads, report a decoding error as soon as it is found, even
    /// if the output before it hasn't been returned yet, like liblzma's
    /// `LZMA_FAIL_FAST` (default: false). Without it, the threaded decoder
    /// first returns all output before the error, as without threads. Which
    /// output comes before the error then depends on timing. Without
    /// threads, it is ignored.
    pub fail_fast: bool,
    /// Threads for decoding multi-Block .xz data (the one-shot functions,
    /// [`XzDecoder`], [`crate::AutoDecoder`], the .xz and auto readers, and
    /// read-ahead in [`crate::XzSeekableReader`]), default 1; 0 = one per
    /// CPU. Blocks are decoded in parallel: by the streaming decoders when
    /// their Block Headers store their sizes (as `xz -T` writes them), by
    /// the one-shot functions and `XzSeekableReader` in any case (they find
    /// the Blocks through the Index). The
    /// output and the error are those of single-threaded decoding, except
    /// with [`fail_fast`](Self::fail_fast) (less output before the error)
    /// and that a [`Error::Truncated`] from [`XzDecoder::decode`] is final.
    /// More than 16384 (`LZMA_THREADS_MAX`) is [`Error::Options`]. Without the
    /// `std` feature, it is ignored.
    pub threads: usize,
    /// Memory that decoding with threads may use for Blocks in flight
    /// (liblzma's `memlimit_threading`; default 2 GiB, 512 MiB on 32-bit
    /// targets). Above it, the decoder uses fewer threads, down to decoding
    /// on one thread, and never fails because of it: [`memlimit`] is the
    /// limit that fails (`memlimit_stop`). The smaller of the two applies.
    ///
    /// [`memlimit`]: DecoderOptions::memlimit
    pub memlimit_threading: u64,
}

/// [`DecoderOptions::memlimit_threading`] by default.
pub(crate) const DEFAULT_MEMLIMIT_THREADING: u64 = if usize::BITS >= 64 {
    2_147_483_648 // 2 GiB
} else {
    536_870_912 // 512 MiB
};

impl DecoderOptions {
    /// The defaults: no memory limit, concatenated streams, checks
    /// verified, one thread.
    pub const fn new() -> Self {
        Self {
            memlimit: u64::MAX,
            concatenated: true,
            ignore_check: false,
            unsupported_check: UnsupportedCheck::Ignore,
            fail_fast: false,
            threads: 1,
            memlimit_threading: DEFAULT_MEMLIMIT_THREADING,
        }
    }
}

impl Default for DecoderOptions {
    fn default() -> Self {
        Self::new()
    }
}

crate::options::setters!(DecoderOptions {
    memlimit: u64,
    concatenated: bool,
    ignore_check: bool,
    unsupported_check: UnsupportedCheck,
    fail_fast: bool,
    threads: usize,
    memlimit_threading: u64,
});

/// Running summary of Block or Index records, compared at the Index.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordHash {
    count: u64,
    unpadded: u64,
    uncompressed: u64,
    hash: u64,
}

impl RecordHash {
    pub(crate) fn add(&mut self, unpadded: u64, uncompressed: u64) -> Result<()> {
        self.count += 1;
        self.unpadded = self
            .unpadded
            .checked_add(unpadded)
            .filter(|&v| v <= VLI_MAX)
            .ok_or(Error::Data)?;
        self.uncompressed = self
            .uncompressed
            .checked_add(uncompressed)
            .filter(|&v| v <= VLI_MAX)
            .ok_or(Error::Data)?;
        let mut rec = [0u8; 16];
        rec[..8].copy_from_slice(&unpadded.to_le_bytes());
        rec[8..].copy_from_slice(&uncompressed.to_le_bytes());
        self.hash = crc64(&rec, self.hash);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexSeq {
    Indicator,
    Count,
    Unpadded,
    Uncompressed,
    Padding,
    Crc,
}

#[derive(Debug)]
pub(crate) struct IndexDecoder {
    seq: IndexSeq,
    vli: VliReader,
    remaining: u64,
    unpadded: u64,
    records: RecordHash,
    crc: Crc32,
    /// Bytes of the Index so far (excluding the CRC32 field).
    size: u64,
    crc_pos: usize,
    /// The records as `(unpadded, uncompressed)` pairs, if kept.
    list: Option<Vec<(u64, u64)>>,
    /// Most records `list` may hold (the memory limit).
    max_records: u64,
}

impl IndexDecoder {
    pub(crate) fn new() -> Self {
        Self {
            seq: IndexSeq::Indicator,
            vli: VliReader::default(),
            remaining: 0,
            unpadded: 0,
            records: RecordHash::default(),
            crc: Crc32::default(),
            size: 0,
            crc_pos: 0,
            list: None,
            max_records: u64::MAX,
        }
    }

    /// An Index decoder that keeps the records and fails with
    /// [`Error::MemLimit`] if the Index has more than `max_records`.
    #[cfg(feature = "std")]
    pub(crate) fn with_records(max_records: u64) -> Self {
        Self {
            list: Some(Vec::new()),
            max_records,
            ..Self::new()
        }
    }

    /// The records kept by [`Self::with_records`], as `(unpadded,
    /// uncompressed)` pairs.
    #[cfg(feature = "std")]
    pub(crate) fn into_records(self) -> Vec<(u64, u64)> {
        self.list.unwrap_or_default()
    }

    /// Feeds bytes; returns `(consumed, done)`. With `blocks`, the Index must
    /// match the Blocks decoded before it.
    pub(crate) fn feed(
        &mut self,
        inp: &[u8],
        blocks: Option<&RecordHash>,
    ) -> Result<(usize, bool)> {
        let mut i = 0;
        let hashed = 0;
        while i < inp.len() {
            if self.seq == IndexSeq::Crc {
                // Like liblzma's index_hash.c, each CRC32 byte is compared
                // as it arrives, so a wrong one is a data error even when
                // the input ends before the rest.
                self.crc.update(&inp[hashed..i]);
                let want = self.crc.value().to_le_bytes();
                while self.crc_pos < 4 && i < inp.len() {
                    if inp[i] != want[self.crc_pos] {
                        return Err(Error::Data);
                    }
                    self.crc_pos += 1;
                    i += 1;
                }
                return Ok((i, self.crc_pos == 4));
            }
            let b = inp[i];
            i += 1;
            self.size += 1;
            match self.seq {
                IndexSeq::Indicator => {
                    if b != 0 {
                        return Err(Error::Data);
                    }
                    self.seq = IndexSeq::Count;
                }
                IndexSeq::Count => {
                    if let Some(v) = self.vli.push(b)? {
                        if blocks.is_some_and(|b| v != b.count) {
                            return Err(Error::Data);
                        }
                        if v > self.max_records {
                            return Err(Error::MemLimit);
                        }
                        self.remaining = v;
                        self.seq = if v == 0 {
                            IndexSeq::Padding
                        } else {
                            IndexSeq::Unpadded
                        };
                    }
                }
                IndexSeq::Unpadded => {
                    if let Some(v) = self.vli.push(b)? {
                        if !(UNPADDED_SIZE_MIN..=UNPADDED_SIZE_MAX).contains(&v) {
                            return Err(Error::Data);
                        }
                        self.unpadded = v;
                        self.seq = IndexSeq::Uncompressed;
                    }
                }
                IndexSeq::Uncompressed => {
                    if let Some(v) = self.vli.push(b)? {
                        self.records.add(self.unpadded, v)?;
                        // The records so far can't add up to more than the
                        // Blocks (index_hash.c checks after each record).
                        if blocks.is_some_and(|b| {
                            self.records.unpadded > b.unpadded
                                || self.records.uncompressed > b.uncompressed
                        }) {
                            return Err(Error::Data);
                        }
                        if let Some(list) = &mut self.list {
                            list.push((self.unpadded, v));
                        }
                        self.remaining -= 1;
                        self.seq = if self.remaining == 0 {
                            IndexSeq::Padding
                        } else {
                            IndexSeq::Unpadded
                        };
                    }
                }
                IndexSeq::Padding => {
                    if b != 0 {
                        return Err(Error::Data);
                    }
                }
                IndexSeq::Crc => unreachable!(),
            }
            if self.seq == IndexSeq::Padding && self.size.is_multiple_of(4) {
                // The records must match the Blocks before the CRC32 is read.
                if blocks.is_some_and(|b| self.records != *b) {
                    return Err(Error::Data);
                }
                self.seq = IndexSeq::Crc;
            }
        }
        self.crc.update(&inp[hashed..i]);
        Ok((i, false))
    }

    /// Total Index size including the CRC32.
    pub(crate) fn total_size(&self) -> u64 {
        self.size + 4
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockSeq {
    Data,
    Padding,
    Check,
}

/// Decoder for one Block after its header: the compressed data, Block
/// Padding and the integrity check (liblzma `block_decoder.c`).
#[derive(Debug)]
pub(crate) struct BlockDecoder {
    seq: BlockSeq,
    chain: ChainDecoder,
    check_type: Check,
    header_size: u64,
    declared_compressed: Option<u64>,
    declared_uncompressed: Option<u64>,
    compressed: u64,
    padding: u64,
    uncompressed: u64,
    check: CheckState,
    check_buf: [u8; 64],
    check_pos: usize,
}

impl BlockDecoder {
    /// Memory the filters of a Block need, the figure compared with the
    /// memory limit.
    pub(crate) fn mem_usage(h: &BlockHeader) -> u64 {
        h.filters.iter().map(|f| f.decoder_mem_usage()).sum()
    }

    /// Creates the decoder for a decoded Block Header, enforcing the memory
    /// limit.
    #[cfg(feature = "std")]
    pub(crate) fn new(h: &BlockHeader, check: Check, opts: &DecoderOptions) -> Result<Self> {
        Self::with_spare(h, check, opts, &mut None)
    }

    /// Like `new`, in the memory of `spare`, the decoder of an earlier
    /// Block, if there is one. More memory than the limit now allows isn't
    /// kept.
    pub(crate) fn with_spare(
        h: &BlockHeader,
        check: Check,
        opts: &DecoderOptions,
        spare: &mut Option<Self>,
    ) -> Result<Self> {
        if Self::mem_usage(h) > opts.memlimit {
            return Err(Error::MemLimit);
        }
        let spare = spare
            .take()
            .filter(|b| b.chain.dict_held() as u64 <= opts.memlimit);
        Ok(Self {
            seq: BlockSeq::Data,
            chain: match spare {
                Some(b) => b.chain.recycle(&h.filters, h.uncompressed_size)?,
                None => ChainDecoder::new(&h.filters, h.uncompressed_size)?,
            },
            check_type: check,
            header_size: h.header_size as u64,
            declared_compressed: h.compressed_size,
            declared_uncompressed: h.uncompressed_size,
            compressed: 0,
            padding: 0,
            uncompressed: 0,
            check: if opts.ignore_check {
                CheckState::new(Check::None)
            } else {
                CheckState::new(check)
            },
            check_buf: [0; 64],
            check_pos: 0,
        })
    }

    /// Unpadded Size of the Block once it is done.
    pub(crate) fn unpadded_size(&self) -> u64 {
        self.header_size + self.compressed + self.check_type.size() as u64
    }

    /// Uncompressed bytes decoded so far.
    pub(crate) fn uncompressed(&self) -> u64 {
        self.uncompressed
    }

    /// Decodes until the input or output runs out or the Block (including
    /// its check) ends. Returns `(input consumed, output written, done)`.
    pub(crate) fn decode(
        &mut self,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(usize, usize, bool)> {
        let (mut ip, mut op) = (0, 0);
        let done = self.decode_partial(input, output, &mut ip, &mut op)?;
        Ok((ip, op, done))
    }

    /// [`Self::decode`] that keeps its progress in `ip` (input consumed) and
    /// `op` (output written) also on error, when `output[..op]` is still
    /// valid data. Returns true when the Block is done.
    pub(crate) fn decode_partial(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        ip: &mut usize,
        op: &mut usize,
    ) -> Result<bool> {
        loop {
            match self.seq {
                BlockSeq::Data => {
                    let check_size = self.check_type.size() as u64;
                    // Never read past the declared or largest valid size.
                    let max_comp = match self.declared_compressed {
                        Some(c) => c - self.compressed,
                        None => UNPADDED_SIZE_MAX - self.header_size - check_size - self.compressed,
                    };
                    let avail = ((input.len() - *ip) as u64).min(max_comp) as usize;
                    let (u, w, p) = self
                        .chain
                        .decode(&input[*ip..*ip + avail], &mut output[*op..])?;
                    *ip += u;
                    self.compressed += u as u64;
                    self.uncompressed += w as u64;
                    if self
                        .declared_uncompressed
                        .is_some_and(|d| self.uncompressed > d)
                        || self.uncompressed > VLI_MAX
                    {
                        return Err(Error::Data);
                    }
                    self.check.update(&output[*op..*op + w]);
                    *op += w;
                    if p == Progress::End {
                        if self
                            .declared_compressed
                            .is_some_and(|d| d != self.compressed)
                            || self
                                .declared_uncompressed
                                .is_some_and(|d| d != self.uncompressed)
                        {
                            return Err(Error::Data);
                        }
                        self.seq = BlockSeq::Padding;
                    } else if u == 0 && w == 0 {
                        if max_comp == 0 && *op < output.len() {
                            // Declared compressed size used up mid-block.
                            return Err(Error::Data);
                        }
                        return Ok(false);
                    }
                }
                BlockSeq::Padding => {
                    if (self.compressed + self.padding).is_multiple_of(4) {
                        self.seq = BlockSeq::Check;
                        continue;
                    }
                    let Some(&byte) = input.get(*ip) else {
                        return Ok(false);
                    };
                    if byte != 0 {
                        return Err(Error::Data);
                    }
                    *ip += 1;
                    self.padding += 1;
                }
                BlockSeq::Check => {
                    let size = self.check_type.size();
                    let n = (size - self.check_pos).min(input.len() - *ip);
                    self.check_buf[self.check_pos..self.check_pos + n]
                        .copy_from_slice(&input[*ip..*ip + n]);
                    self.check_pos += n;
                    *ip += n;
                    if self.check_pos < size {
                        return Ok(false);
                    }
                    let state = core::mem::replace(&mut self.check, CheckState::None);
                    let mut computed = [0u8; 64];
                    let n = state.finish(&mut computed);
                    if n > 0 && computed[..n] != self.check_buf[..n] {
                        return Err(Error::CheckMismatch);
                    }
                    return Ok(true);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seq {
    StreamHeader,
    BlockHeaderFirst,
    BlockHeader,
    Block,
    Index,
    StreamFooter,
    StreamPadding,
    Done,
}

/// Streaming .xz decoder with a push interface similar to `lzma_code`.
///
/// With [`DecoderOptions::threads`] other than 1, it decodes like
/// `lzma_stream_decoder_mt`: Blocks whose headers store their sizes (as
/// `xz -T` and liblzma's multithreaded encoder write them) are copied from
/// the input and decoded in parallel by worker threads, and the output is
/// the same as without threads. A call then returns the decoded data of the
/// Blocks that are done. When none is, a call that was given input returns
/// after consuming it, so that the next call brings more Blocks to the
/// workers; only a call without new input, or one that can't take more
/// Blocks for now, waits for a Block if there is output space
/// ([`poll_decode`](Self::poll_decode) returns `Pending` instead). The input consumed runs
/// ahead of the output by up to `2 * threads` Blocks, within
/// `min(memlimit, memlimit_threading)` bytes of Blocks in flight.
///
/// Decoding input that arrives in pieces (from a socket, say), with a
/// memory limit for untrusted data; `finish` tells it that no more input
/// follows:
///
/// ```
/// use xz_native::{DecoderOptions, Status, XzDecoder};
///
/// let packed = xz_native::compress(b"hello push decoder", 6)?;
/// let mut dec = XzDecoder::with_options(DecoderOptions::new().memlimit(64 << 20));
/// let mut out = Vec::new();
/// let mut buf = [0u8; 4096];
/// let mut chunks = packed.chunks(7).peekable();
/// while let Some(mut chunk) = chunks.next() {
///     let last = chunks.peek().is_none();
///     loop {
///         let (used, written, status) = dec.decode(chunk, &mut buf, last)?;
///         chunk = &chunk[used..];
///         out.extend_from_slice(&buf[..written]);
///         if status == Status::StreamEnd || (chunk.is_empty() && written == 0) {
///             break;
///         }
///     }
/// }
/// assert_eq!(out, b"hello push decoder");
/// # Ok::<(), xz_native::Error>(())
/// ```
#[derive(Debug)]
pub struct XzDecoder {
    opts: DecoderOptions,
    seq: Seq,
    first_stream: bool,
    flags: Option<StreamFlags>,
    buf: Box<[u8; 1024]>,
    buf_pos: usize,
    buf_need: usize,
    block: Option<BlockDecoder>,
    /// The decoder of the last Block, whose memory the next one uses.
    spare: Option<BlockDecoder>,
    blocks: RecordHash,
    index: Option<IndexDecoder>,
    padding: u64,
    memusage: u64,
    /// Bytes consumed from the input and written to the output so far.
    total_in: u64,
    total_out: u64,
    /// The error that ended decoding; later calls return it.
    error: Option<Error>,
    /// The multithreaded engine, with [`DecoderOptions::threads`]; it does
    /// all the work then.
    #[cfg(feature = "std")]
    mt: Option<Box<super::mt::MtDecoder>>,
}

impl Default for XzDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl XzDecoder {
    /// Creates a decoder with default options.
    pub fn new() -> Self {
        Self::with_options(DecoderOptions::default())
    }

    /// Creates a decoder with the given options.
    pub fn with_options(opts: DecoderOptions) -> Self {
        Self {
            opts,
            seq: Seq::StreamHeader,
            first_stream: true,
            flags: None,
            buf: Box::new([0; 1024]),
            buf_pos: 0,
            buf_need: STREAM_HEADER_SIZE,
            block: None,
            spare: None,
            blocks: RecordHash::default(),
            index: None,
            padding: 0,
            memusage: 0,
            total_in: 0,
            total_out: 0,
            error: None,
            #[cfg(feature = "std")]
            mt: match super::mt::thread_count(opts.threads) {
                1 => None,
                threads => Some(Box::new(super::mt::MtDecoder::new(opts, threads))),
            },
        }
    }

    /// Starts over with a new file, as a new decoder with the same options
    /// (and the memory limit last set) would, at any point: after the end of
    /// a file, in the middle of one, or after an error.
    ///
    /// The dictionary's memory is kept for the next file, which makes
    /// decoding many small files faster. It is freed when the decoder is
    /// dropped, or when a file needs a larger one. With threads, only the
    /// options are kept.
    ///
    /// ```
    /// use xz_native::{Status, XzDecoder};
    ///
    /// let files = [xz_native::compress(b"one", 6)?, xz_native::compress(b"two", 6)?];
    /// let mut dec = XzDecoder::new();
    /// let mut out = [0u8; 16];
    /// for (file, data) in files.iter().zip([b"one", b"two"]) {
    ///     dec.reset();
    ///     let (_, written, status) = dec.decode(file, &mut out, true)?;
    ///     assert_eq!((&out[..written], status), (&data[..], Status::StreamEnd));
    /// }
    /// # Ok::<(), xz_native::Error>(())
    /// ```
    pub fn reset(&mut self) {
        let spare = self.block.take().or(self.spare.take());
        *self = Self::with_options(self.opts);
        self.spare = spare;
    }

    /// Memory the current Block needs: the figure compared with the memory
    /// limit, so after [`Error::MemLimit`] the amount that would have been
    /// needed. 0 before the first Block Header. Like `lzma_memusage`, without
    /// liblzma's fixed overhead. With threads, it is for the last Block
    /// Header read, which can be ahead of the output.
    pub fn memusage(&self) -> u64 {
        #[cfg(feature = "std")]
        if let Some(mt) = &self.mt {
            return mt.memusage();
        }
        self.memusage
    }

    /// The memory limit ([`DecoderOptions::memlimit`]).
    pub fn memlimit(&self) -> u64 {
        #[cfg(feature = "std")]
        if let Some(mt) = &self.mt {
            return mt.memlimit();
        }
        self.opts.memlimit
    }

    /// Changes the memory limit (`lzma_memlimit_set`). It applies from the
    /// next Block Header. After [`Error::MemLimit`], raise it and call
    /// [`decode`](Self::decode) again with the same remaining input to
    /// continue.
    pub fn set_memlimit(&mut self, memlimit: u64) {
        #[cfg(feature = "std")]
        if let Some(mt) = &mut self.mt {
            mt.set_memlimit(memlimit);
        }
        self.opts.memlimit = memlimit;
    }

    /// Check type of the current stream, once its header has been read.
    /// With threads, it is that of the Stream being read, which can be
    /// ahead of the output.
    pub fn check(&self) -> Option<Check> {
        #[cfg(feature = "std")]
        if let Some(mt) = &self.mt {
            return mt.check();
        }
        self.flags.map(|f| f.check)
    }

    /// Fills `self.buf` up to `buf_need`; returns true when complete.
    fn fill(&mut self, inp: &[u8], ip: &mut usize) -> bool {
        let n = (self.buf_need - self.buf_pos).min(inp.len() - *ip);
        self.buf[self.buf_pos..self.buf_pos + n].copy_from_slice(&inp[*ip..*ip + n]);
        self.buf_pos += n;
        *ip += n;
        self.buf_pos == self.buf_need
    }

    fn expect(&mut self, seq: Seq, need: usize) {
        self.seq = seq;
        self.buf_pos = 0;
        self.buf_need = need;
    }

    /// Decodes from `input` into `output`. Set `finish` when `input` holds
    /// the end of the data. Returns `(input consumed, output written,
    /// status)`.
    ///
    /// # Errors
    ///
    /// [`Error::Format`] if the input isn't .xz, [`Error::Data`] or
    /// [`Error::CheckMismatch`] for corrupt data, [`Error::Options`] for a
    /// filter or option this implementation doesn't support,
    /// [`Error::MemLimit`] above [`DecoderOptions::memlimit`],
    /// [`Error::Truncated`] when `finish` is set and the input ends early,
    /// and [`Error::UnsupportedCheck`] with [`UnsupportedCheck::Report`].
    ///
    /// They work like liblzma's: the progress made before an error is
    /// returned first, as `Ok`, and the next call returns the error. After
    /// that, every call returns it again, except for [`Error::MemLimit`]
    /// (raise the limit with [`set_memlimit`](Self::set_memlimit) and call
    /// again) and [`Error::Truncated`] (more input can still be passed;
    /// not with threads, where it is final like the other errors).
    pub fn decode(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        finish: bool,
    ) -> Result<(usize, usize, Status)> {
        match self.decode_waking(None, input, output, finish) {
            Poll::Ready(r) => r,
            Poll::Pending => unreachable!("only with a waker"),
        }
    }

    /// [`decode`](Self::decode), or with `waker` [`poll_decode`](Self::poll_decode).
    pub(crate) fn decode_waking(
        &mut self,
        waker: Option<&Waker>,
        input: &[u8],
        output: &mut [u8],
        finish: bool,
    ) -> Poll<Result<(usize, usize, Status)>> {
        if let Some(e) = crate::push::pending(&mut self.error) {
            return Poll::Ready(Err(e));
        }
        let (mut ip, mut op) = (0, 0);
        #[cfg(feature = "std")]
        let r = match &mut self.mt {
            Some(mt) => {
                mt.waker = waker.cloned();
                mt.blocked = false;
                let r = mt.decode(input, output, finish, &mut ip, &mut op);
                mt.waker = None;
                if mt.blocked && ip == 0 && op == 0 && r.is_ok() {
                    return Poll::Pending;
                }
                r
            }
            None => self.run(input, output, finish, &mut ip, &mut op),
        };
        #[cfg(not(feature = "std"))]
        let r = {
            let _ = waker;
            self.run(input, output, finish, &mut ip, &mut op)
        };
        let r = crate::push::settle(&mut self.error, ip, op, r);
        if let Ok((used, written, _)) = r {
            self.total_in += used as u64;
            self.total_out += written as u64;
        }
        Poll::Ready(r)
    }

    /// [`decode`](Self::decode) for async code: where the multithreaded
    /// decoder would wait for a worker to finish the next Block, it returns
    /// [`Poll::Pending`] instead, and a worker wakes `cx`'s waker when it
    /// finishes one. `Pending` means that nothing was consumed or written;
    /// call again with the same arguments once woken. A call that made
    /// progress before it would have waited returns that progress.
    /// Without threads, it never returns `Pending`.
    ///
    /// The async readers ([`crate::tokio`], [`crate::futures`]) use it, so
    /// they don't block the executor thread while workers decode.
    ///
    /// ```
    /// use std::task::{Context, Poll, Waker};
    /// use xz_native::{DecoderOptions, EncoderOptions, Status, XzDecoder};
    ///
    /// let data = vec![7u8; 1 << 20];
    /// let packed = xz_native::compress_with_options(
    ///     &data,
    ///     &EncoderOptions::preset(1)?.threads(2).block_size(256 << 10),
    /// )?;
    /// let mut dec = XzDecoder::with_options(DecoderOptions::default().threads(2));
    /// // A real executor provides the waker; this one only spins.
    /// let mut cx = Context::from_waker(Waker::noop());
    /// let (mut input, mut out, mut buf) = (&packed[..], Vec::new(), vec![0u8; 4096]);
    /// loop {
    ///     match dec.poll_decode(&mut cx, input, &mut buf, true) {
    ///         Poll::Pending => std::thread::yield_now(),
    ///         Poll::Ready(r) => {
    ///             let (used, written, status) = r?;
    ///             input = &input[used..];
    ///             out.extend_from_slice(&buf[..written]);
    ///             if status == Status::StreamEnd {
    ///                 break;
    ///             }
    ///         }
    ///     }
    /// }
    /// assert_eq!(out, data);
    /// # Ok::<(), xz_native::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode).
    pub fn poll_decode(
        &mut self,
        cx: &mut Context<'_>,
        input: &[u8],
        output: &mut [u8],
        finish: bool,
    ) -> Poll<Result<(usize, usize, Status)>> {
        self.decode_waking(Some(cx.waker()), input, output, finish)
    }

    /// Compressed bytes consumed from the input so far.
    pub fn total_in(&self) -> u64 {
        self.total_in
    }

    /// Uncompressed bytes written to the output so far.
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Progress like liblzma's `lzma_get_progress()`: `(compressed bytes
    /// decoded, uncompressed bytes produced)`. Without threads, they are
    /// [`total_in`](Self::total_in) and [`total_out`](Self::total_out).
    /// With threads, they count what has actually been decoded, by whole
    /// Blocks (a worker decodes a Block in one go), including data read
    /// ahead and not yet returned; they never go down.
    pub fn progress(&self) -> (u64, u64) {
        #[cfg(feature = "std")]
        if let Some(mt) = &self.mt {
            return mt.progress();
        }
        (self.total_in, self.total_out)
    }

    fn run(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        finish: bool,
        ip: &mut usize,
        op: &mut usize,
    ) -> Result<Status> {
        loop {
            match self.seq {
                Seq::StreamHeader => {
                    if !self.fill(input, ip) {
                        break;
                    }
                    let h: &[u8; 12] = self.buf[..12].try_into().unwrap();
                    let flags = match decode_stream_header(h) {
                        Err(Error::Format) if !self.first_stream => return Err(Error::Data),
                        r => r?,
                    };
                    if self.opts.unsupported_check == UnsupportedCheck::Fail
                        && matches!(flags.check, Check::Unsupported { .. })
                    {
                        return Err(Error::Options);
                    }
                    self.flags = Some(flags);
                    self.blocks = RecordHash::default();
                    self.expect(Seq::BlockHeaderFirst, 1);
                    if self.opts.unsupported_check == UnsupportedCheck::Report
                        && matches!(flags.check, Check::Unsupported { .. })
                    {
                        return Err(Error::UnsupportedCheck);
                    }
                }
                Seq::BlockHeaderFirst => {
                    let Some(&b) = input.get(*ip) else { break };
                    if b == 0 {
                        self.index = Some(IndexDecoder::new());
                        self.seq = Seq::Index;
                    } else {
                        self.buf[0] = b;
                        *ip += 1;
                        self.buf_pos = 1;
                        self.buf_need = (b as usize + 1) * 4;
                        self.seq = Seq::BlockHeader;
                    }
                }
                Seq::BlockHeader => {
                    if !self.fill(input, ip) {
                        break;
                    }
                    let check = self.flags.unwrap().check;
                    let h = decode_block_header(&self.buf[..self.buf_need], check)?;
                    self.memusage = BlockDecoder::mem_usage(&h);
                    // On Error::MemLimit the header stays in `buf`, so the
                    // next call fails without consuming anything and can be
                    // retried with a higher limit.
                    self.block = Some(BlockDecoder::with_spare(
                        &h,
                        check,
                        &self.opts,
                        &mut self.spare,
                    )?);
                    self.seq = Seq::Block;
                }
                Seq::Block => {
                    let b = self.block.as_mut().unwrap();
                    let (u, w, done) = b.decode(&input[*ip..], &mut output[*op..])?;
                    *ip += u;
                    *op += w;
                    if !done {
                        break;
                    }
                    let b = self.block.take().unwrap();
                    self.blocks.add(b.unpadded_size(), b.uncompressed())?;
                    self.spare = Some(b);
                    self.expect(Seq::BlockHeaderFirst, 1);
                }
                Seq::Index => {
                    let idx = self.index.as_mut().unwrap();
                    let (n, done) = idx.feed(&input[*ip..], Some(&self.blocks))?;
                    *ip += n;
                    if !done {
                        break;
                    }
                    self.expect(Seq::StreamFooter, STREAM_HEADER_SIZE);
                }
                Seq::StreamFooter => {
                    if !self.fill(input, ip) {
                        break;
                    }
                    let f: &[u8; 12] = self.buf[..12].try_into().unwrap();
                    let (flags, backward) = decode_stream_footer(f)?;
                    let idx = self.index.take().unwrap();
                    if Some(flags) != self.flags || backward != idx.total_size() {
                        return Err(Error::Data);
                    }
                    self.first_stream = false;
                    if !self.opts.concatenated {
                        self.seq = Seq::Done;
                        return Ok(Status::StreamEnd);
                    }
                    self.padding = 0;
                    self.seq = Seq::StreamPadding;
                }
                Seq::StreamPadding => {
                    while *ip < input.len() && input[*ip] == 0 {
                        *ip += 1;
                        self.padding += 1;
                    }
                    if *ip == input.len() {
                        break;
                    }
                    if !self.padding.is_multiple_of(4) {
                        return Err(Error::Data);
                    }
                    self.expect(Seq::StreamHeader, STREAM_HEADER_SIZE);
                }
                Seq::Done => return Ok(Status::StreamEnd),
            }
        }

        if finish && *ip == input.len() && *op < output.len() {
            if self.seq == Seq::StreamPadding {
                if !self.padding.is_multiple_of(4) {
                    return Err(Error::Data);
                }
                self.seq = Seq::Done;
                return Ok(Status::StreamEnd);
            }
            return Err(Error::Truncated);
        }
        Ok(Status::Ok)
    }
}
