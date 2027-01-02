//! LZMA decoder (LZMA1 and the LZMA part of LZMA2).
//!
//! The algorithm follows liblzma 5.8's `lzma_decoder.c` and the range decoder
//! of `range_decoder.h`. Resumability is done differently: instead of a
//! per-bit state machine there are two instances of the same symbol decoder,
//! selected by a const generic:
//!
//! * fast (`SAFE = false`): used while at least `FAST_MIN` input bytes are
//!   available, which is more than one symbol can ever need, so it never runs
//!   out of input.
//! * safe (`SAFE = true`): used for the last few bytes of an input buffer. It
//!   decodes one symbol from a small staging buffer and records the original
//!   value of every probability it touches. If the input runs out mid-symbol,
//!   the probabilities are rolled back and the bytes are kept for the next
//!   call. Nothing is written to the dictionary until a symbol is complete.

use super::dict::{Dict, DictBuf};
use super::{LzmaProps, NUM_STATES};
use crate::error::{Error, Result};
use alloc::boxed::Box;
use core::hint::select_unpredictable;

const TOP: u32 = 1 << 24;
const BIT_MODEL_TOTAL_BITS: u32 = 11;
const BIT_MODEL_TOTAL: u32 = 1 << BIT_MODEL_TOTAL_BITS;
const MOVE_BITS: u32 = 5;
/// Added to a probability before the update shift when the bit is 0 (liblzma
/// `RC_BIT_MODEL_OFFSET`): `p - ((p + OFFSET) >> MOVE_BITS)` equals
/// `p + ((TOTAL - p) >> MOVE_BITS)` modulo 2^16, which is how it is stored.
const BIT_MODEL_OFFSET: u32 = ((1u32 << MOVE_BITS) - 1).wrapping_sub(BIT_MODEL_TOTAL);
const PROB_INIT: u16 = (BIT_MODEL_TOTAL / 2) as u16;

/// More input than any single symbol can consume (liblzma: 20).
pub(crate) const FAST_MIN: usize = 21;

const POS_STATES_MAX: usize = 16;
const DIST_STATES: usize = 4;
const DIST_SLOTS: usize = 64;
const DIST_MODEL_START: u32 = 4;
const DIST_MODEL_END: u32 = 14;
const FULL_DISTANCES: usize = 128;
const ALIGN_BITS: u32 = 4;
const MATCH_LEN_MIN: u32 = 2;
const LITERAL_CODER_SIZE: usize = 0x300;

// Offsets into the flat probability array.
const IS_MATCH: usize = 0;
const IS_REP: usize = IS_MATCH + NUM_STATES * POS_STATES_MAX;
const IS_REP0: usize = IS_REP + NUM_STATES;
const IS_REP1: usize = IS_REP0 + NUM_STATES;
const IS_REP2: usize = IS_REP1 + NUM_STATES;
const IS_REP0_LONG: usize = IS_REP2 + NUM_STATES;
const DIST_SLOT: usize = IS_REP0_LONG + NUM_STATES * POS_STATES_MAX;
const DIST_SPECIAL: usize = DIST_SLOT + DIST_STATES * DIST_SLOTS;
const ALIGN: usize = DIST_SPECIAL + FULL_DISTANCES - DIST_MODEL_END as usize;
const LEN: usize = ALIGN + (1 << ALIGN_BITS);
const LEN_SIZE: usize = 2 + 2 * POS_STATES_MAX * 8 + 256;
const REP_LEN: usize = LEN + LEN_SIZE;
pub(super) const LITERAL: usize = REP_LEN + LEN_SIZE;
/// Probability array size for the largest supported lc + lp (4).
const PROBS_SIZE: usize = LITERAL + (LITERAL_CODER_SIZE << 4);

// Offsets inside a length decoder.
const LEN_CHOICE: usize = 0;
const LEN_CHOICE2: usize = 1;
const LEN_LOW: usize = 2;
const LEN_MID: usize = LEN_LOW + POS_STATES_MAX * 8;
const LEN_HIGH: usize = LEN_MID + POS_STATES_MAX * 8;

type Probs = [u16; PROBS_SIZE];

#[derive(Debug, Clone, Copy)]
struct Rc {
    range: u32,
    code: u32,
}

/// Probability values to restore if a safe-mode symbol runs out of input.
struct Undo {
    n: usize,
    idx: [u16; 32],
    old: [u16; 32],
}

impl Undo {
    const fn new() -> Self {
        Self {
            n: 0,
            idx: [0; 32],
            old: [0; 32],
        }
    }

    #[inline(always)]
    fn push(&mut self, i: usize, old: u16) {
        self.idx[self.n] = i as u16;
        self.old[self.n] = old;
        self.n += 1;
    }

    fn rollback(&mut self, probs: &mut Probs) {
        while self.n > 0 {
            self.n -= 1;
            probs[self.idx[self.n] as usize] = self.old[self.n];
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Stop {
    NeedInput,
    Data,
}

impl From<Stop> for Error {
    fn from(_: Stop) -> Self {
        Error::Data
    }
}

/// Outcome of one symbol.
enum Sym {
    /// Output written; the value is how much of a match is still pending.
    Out(u32),
    /// End of payload marker.
    Eopm,
}

/// Mutable coder state kept in locals during decoding.
#[derive(Debug, Clone, Copy)]
struct Locals {
    state: usize,
    reps: [u32; 4],
    /// In the fast path: the index of the coder of a literal that may come
    /// next. It is ready before the bit that tells whether one comes, which
    /// is often mispredicted.
    coder: usize,
    /// The first probability of that coder's plain tree.
    root: u32,
}

/// Range decoder input with the read position.
struct Input<'a, const SAFE: bool> {
    buf: &'a [u8],
    pos: usize,
}

impl<const SAFE: bool> Input<'_, SAFE> {
    #[inline(always)]
    fn normalize(&mut self, rc: &mut Rc) -> core::result::Result<(), Stop> {
        if rc.range < TOP {
            let b = if SAFE {
                *self.buf.get(self.pos).ok_or(Stop::NeedInput)?
            } else {
                fast_byte(self.buf, self.pos)
            };
            self.pos += 1;
            rc.range <<= 8;
            rc.code = (rc.code << 8) | b as u32;
        }
        Ok(())
    }
}

/// Reads an input byte on the fast path. The `portable` feature checks the
/// index instead.
#[cfg(not(feature = "portable"))]
#[inline(always)]
fn fast_byte(buf: &[u8], pos: usize) -> u8 {
    debug_assert!(pos < buf.len());
    // SAFETY: the fast path starts a symbol only with at least FAST_MIN
    // bytes left, more than one symbol can read.
    #[allow(unsafe_code)]
    unsafe {
        *buf.get_unchecked(pos)
    }
}

#[cfg(feature = "portable")]
#[inline(always)]
fn fast_byte(buf: &[u8], pos: usize) -> u8 {
    buf[pos]
}

/// Reads a probability. Every index is a constant offset plus a bit-tree
/// symbol or context bounded by its tree, so it is always within `Probs`:
/// `PROBS_SIZE` covers the largest literal coder (lc + lp = 4), and the
/// state and pos_state tables hold pos_state < 16 (pb <= 4). `reset`
/// asserts both bounds. The `portable` feature checks the index instead.
#[cfg(not(feature = "portable"))]
#[inline(always)]
fn prob(probs: &Probs, i: usize) -> u32 {
    debug_assert!(i < PROBS_SIZE);
    // SAFETY: see above; checked by debug assertions in tests and fuzzing.
    #[allow(unsafe_code)]
    unsafe {
        *probs.get_unchecked(i) as u32
    }
}

#[cfg(not(feature = "portable"))]
#[inline(always)]
fn set_prob(probs: &mut Probs, i: usize, p: u32) {
    debug_assert!(i < PROBS_SIZE);
    // SAFETY: as in `prob`.
    #[allow(unsafe_code)]
    unsafe {
        *probs.get_unchecked_mut(i) = p as u16;
    }
}

#[cfg(feature = "portable")]
#[inline(always)]
fn prob(probs: &Probs, i: usize) -> u32 {
    probs[i] as u32
}

#[cfg(feature = "portable")]
#[inline(always)]
fn set_prob(probs: &mut Probs, i: usize, p: u32) {
    probs[i] = p as u16;
}

/// Decodes one bit with the probability at `probs[i]`.
#[inline(always)]
fn bit<const SAFE: bool>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    probs: &mut Probs,
    undo: &mut Undo,
    i: usize,
) -> core::result::Result<u32, Stop> {
    inp.normalize(rc)?;
    let p = prob(probs, i);
    if SAFE {
        undo.push(i, p as u16);
    }
    let bound = (rc.range >> BIT_MODEL_TOTAL_BITS) * p;
    if rc.code < bound {
        rc.range = bound;
        set_prob(probs, i, p + ((BIT_MODEL_TOTAL - p) >> MOVE_BITS));
        Ok(0)
    } else {
        rc.range -= bound;
        rc.code -= bound;
        set_prob(probs, i, p - (p >> MOVE_BITS));
        Ok(1)
    }
}

/// Branchless probability update with a single formula for both bit values.
#[inline(always)]
fn updated(p: u32, one: bool) -> u32 {
    let offset = select_unpredictable(one, 0, BIT_MODEL_OFFSET);
    p.wrapping_sub(p.wrapping_add(offset) >> MOVE_BITS)
}

/// Branchless version of [`bit`] for bit trees, where the decoded bits are
/// unpredictable: the result selects with conditional moves instead of a
/// branch (what liblzma's x86-64 assembly does).
#[inline(always)]
fn bit_bl<const SAFE: bool>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    probs: &mut Probs,
    undo: &mut Undo,
    i: usize,
) -> core::result::Result<u32, Stop> {
    inp.normalize(rc)?;
    let p = prob(probs, i);
    if SAFE {
        undo.push(i, p as u16);
    }
    let bound = (rc.range >> BIT_MODEL_TOTAL_BITS) * p;
    let one = rc.code >= bound;
    rc.range = select_unpredictable(one, rc.range.wrapping_sub(bound), bound);
    rc.code = select_unpredictable(one, rc.code.wrapping_sub(bound), rc.code);
    let p = updated(p, one);
    set_prob(probs, i, p);
    Ok(one as u32)
}

/// Bit tree of `BITS` bits rooted at `base + 1`; returns the symbol
/// (without the leading 1 bit).
#[inline(always)]
fn bittree<const SAFE: bool, const BITS: u32>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    probs: &mut Probs,
    undo: &mut Undo,
    base: usize,
) -> core::result::Result<u32, Stop> {
    #[cfg(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        not(feature = "portable"),
        not(miri)
    ))]
    if !SAFE {
        debug_assert!(base + (1 << BITS) <= PROBS_SIZE);
        // SAFETY: the tree is inside `probs` (see `prob`), and the fast path
        // has at least FAST_MIN input bytes left, more than BITS.
        #[allow(unsafe_code)]
        unsafe {
            let p = probs.as_mut_ptr().add(base);
            let (r, c, i, pos) = (&mut rc.range, &mut rc.code, inp.buf, &mut inp.pos);
            return Ok(match BITS {
                3 => super::range_asm::bittree3(r, c, i, pos, p),
                6 => super::range_asm::bittree6(r, c, i, pos, p),
                8 => super::range_asm::bittree8(r, c, i, pos, p),
                _ => unreachable!(),
            });
        }
    }
    // Like liblzma's x86-64 assembly: load both children's probabilities
    // before the current bit is known and pick one afterwards, so the next
    // step doesn't wait for a load. The last level has no children.
    let mut sym = 1usize;
    let mut p = prob(probs, base + 1);
    for k in 0..BITS {
        let (p0, p1) = if k + 1 < BITS {
            (prob(probs, base + 2 * sym), prob(probs, base + 2 * sym + 1))
        } else {
            (0, 0)
        };
        inp.normalize(rc)?;
        let i = base + sym;
        if SAFE {
            undo.push(i, p as u16);
        }
        let bound = (rc.range >> BIT_MODEL_TOTAL_BITS) * p;
        let one = rc.code >= bound;
        rc.range = select_unpredictable(one, rc.range.wrapping_sub(bound), bound);
        rc.code = select_unpredictable(one, rc.code.wrapping_sub(bound), rc.code);
        set_prob(probs, i, updated(p, one));
        sym = 2 * sym + one as usize;
        p = select_unpredictable(one, p1, p0);
    }
    Ok(sym as u32 - (1 << BITS))
}

/// Finishes a literal from tree node `sym` (1..0x200) with the plain literal
/// probabilities, preloading like [`bittree`]. The children of the last level
/// are still inside the 0x300-entry coder, so preloading needs no bound check.
#[inline(always)]
fn literal_tail<const SAFE: bool>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    probs: &mut Probs,
    undo: &mut Undo,
    base: usize,
    mut sym: u32,
) -> core::result::Result<u32, Stop> {
    if sym >= 0x100 {
        return Ok(sym);
    }
    let mut s = sym as usize;
    let mut p = prob(probs, base + s);
    while s < 0x100 {
        let (p0, p1) = (prob(probs, base + 2 * s), prob(probs, base + 2 * s + 1));
        inp.normalize(rc)?;
        let i = base + s;
        if SAFE {
            undo.push(i, p as u16);
        }
        let bound = (rc.range >> BIT_MODEL_TOTAL_BITS) * p;
        let one = rc.code >= bound;
        rc.range = select_unpredictable(one, rc.range.wrapping_sub(bound), bound);
        rc.code = select_unpredictable(one, rc.code.wrapping_sub(bound), rc.code);
        set_prob(probs, i, updated(p, one));
        s = 2 * s + one as usize;
        p = select_unpredictable(one, p1, p0);
    }
    sym = s as u32;
    Ok(sym)
}

/// Reverse bit tree of `bits` bits rooted at `base + 1`.
#[inline(always)]
fn bittree_rev<const SAFE: bool>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    probs: &mut Probs,
    undo: &mut Undo,
    base: usize,
    bits: u32,
) -> core::result::Result<u32, Stop> {
    let mut i = 1usize;
    let mut out = 0u32;
    for k in 0..bits {
        let b = bit_bl(rc, inp, probs, undo, base + i)?;
        i = (i << 1) + b as usize;
        out |= b << k;
    }
    Ok(out)
}

/// The 4 align bits of a distance: a reverse bit tree at `ALIGN` whose node
/// at step `k` is `2^k + sym`, `sym` being the bits decoded so far
/// (liblzma's `rc_bittree_rev4`). This numbers each level's nodes in another
/// order than [`bittree_rev`], which only permutes which probability each
/// context uses; both paths must use the same order.
#[inline(always)]
fn align_bits<const SAFE: bool>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    probs: &mut Probs,
    undo: &mut Undo,
) -> core::result::Result<u32, Stop> {
    #[cfg(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        not(feature = "portable"),
        not(miri)
    ))]
    if !SAFE {
        const { assert!(ALIGN + (1 << ALIGN_BITS) <= PROBS_SIZE) };
        // SAFETY: the tree is inside `probs` (see `prob`), and the fast path
        // has at least FAST_MIN input bytes left.
        #[allow(unsafe_code)]
        return Ok(unsafe {
            super::range_asm::bittree_rev4(
                &mut rc.range,
                &mut rc.code,
                inp.buf,
                &mut inp.pos,
                probs.as_mut_ptr().add(ALIGN),
            )
        });
    }
    let mut sym = 0u32;
    for k in 0..ALIGN_BITS {
        sym |= bit_bl(rc, inp, probs, undo, ALIGN + (1 << k) + sym as usize)? << k;
    }
    Ok(sym)
}

/// Decodes `count` (at least 1) bits with fixed probability 1/2.
/// (Dividing for them is an idea from the blazing-xz crate.)
#[inline(always)]
fn direct_bits<const SAFE: bool>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    mut count: u32,
) -> core::result::Result<u32, Stop> {
    debug_assert!(count >= 1);
    let mut v = 0u32;
    // One bit at a time up to the next normalization. In corrupt data the code
    // can be above the range; then, as in the safe path, all bits go this way.
    while SAFE || rc.range >= TOP || rc.code >= rc.range {
        inp.normalize(rc)?;
        rc.range >>= 1;
        let one = rc.code >= rc.range;
        rc.code = select_unpredictable(one, rc.code.wrapping_sub(rc.range), rc.code);
        v = (v << 1) + one as u32;
        count -= 1;
        if count == 0 {
            return Ok(v);
        }
    }
    // After a normalization the low 8 bits of the range are 0, so halving it up
    // to 8 times is exact, and a division gives that many bits at once. Then the
    // range needs the next normalization, and the code stays below the range.
    // (One bit at a time may need it earlier, which gives the same.)
    loop {
        inp.normalize(rc)?;
        let n = count.min(8);
        rc.range >>= n;
        let bits = rc.code / rc.range;
        rc.code -= bits * rc.range;
        v = (v << n) + bits;
        count -= n;
        if count == 0 {
            return Ok(v);
        }
    }
}

/// Decodes a length. Also returns which tree the slot of a distance after it
/// uses, which for all but the shortest lengths doesn't depend on the last
/// bits.
#[inline(always)]
fn len_decode<const SAFE: bool>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    probs: &mut Probs,
    undo: &mut Undo,
    base: usize,
    pos_state: usize,
) -> core::result::Result<(u32, usize), Stop> {
    if bit(rc, inp, probs, undo, base + LEN_CHOICE)? == 0 {
        let low = bittree::<SAFE, 3>(rc, inp, probs, undo, base + LEN_LOW + pos_state * 8)?;
        let dist_state = low.min(DIST_STATES as u32 - 1) as usize;
        return Ok((MATCH_LEN_MIN + low, dist_state));
    }
    let len = if bit(rc, inp, probs, undo, base + LEN_CHOICE2)? == 0 {
        8 + bittree::<SAFE, 3>(rc, inp, probs, undo, base + LEN_MID + pos_state * 8)?
    } else {
        16 + bittree::<SAFE, 8>(rc, inp, probs, undo, base + LEN_HIGH)?
    };
    Ok((MATCH_LEN_MIN + len, DIST_STATES - 1))
}

/// What selects a literal coder: 256 times the position plus the previous
/// byte.
#[inline(always)]
fn position_and_previous<B: DictBuf>(dict: &Dict<B>) -> u32 {
    ((dict.pos as u32) << 8) + dict.get0() as u32
}

/// Starts loading the source of a match whose distance is known except for
/// the low 4 bits: its first line and the one with the byte after its end,
/// which a literal after the match needs. Far sources are often not in the
/// cache.
#[inline(always)]
fn prefetch_source<B: DictBuf>(dict: &Dict<B>, distance: u32, len: u32) {
    #[cfg(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        not(feature = "portable")
    ))]
    {
        // Only a hint, so a wrapped or invalid distance doesn't matter.
        let first = dict
            .buf
            .as_ptr()
            .wrapping_add(dict.pos)
            .wrapping_sub(distance as usize + 16);
        super::lz_encoder::prefetch(first);
        super::lz_encoder::prefetch(first.wrapping_add(15 + len as usize));
    }
    #[cfg(not(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        not(feature = "portable")
    )))]
    let _ = (dict, distance, len);
}

#[inline(always)]
fn state_after_literal(state: usize) -> usize {
    if state < 4 {
        0
    } else if state < 10 {
        state - 3
    } else {
        state - 6
    }
}

/// Writes a decoded literal and updates the state.
#[inline(always)]
fn finish_literal<const SAFE: bool, B: DictBuf>(
    st: &mut Locals,
    dict: &mut Dict<B>,
    probs: &Probs,
    p: Params,
    byte: u32,
    at_limit: bool,
) -> core::result::Result<Sym, Stop> {
    if at_limit {
        return Err(Stop::Data);
    }
    st.state = state_after_literal(st.state);
    dict.put(byte as u8);
    if !SAFE {
        st.coder = p.literal_coder(((dict.pos as u32) << 8) + byte);
        st.root = prob(probs, st.coder + 1);
    }
    Ok(Sym::Out(0))
}

/// Static per-stream parameters used by the symbol decoder.
#[derive(Debug, Clone, Copy)]
struct Params {
    lc: u32,
    literal_mask: u32,
    pos_mask: usize,
}

impl Params {
    /// Index of the literal coder after [`position_and_previous`].
    #[inline(always)]
    fn literal_coder(self, pos_prev: u32) -> usize {
        LITERAL + 3 * ((pos_prev & self.literal_mask) << self.lc) as usize
    }
}

/// Decodes one complete LZMA symbol and applies it to the dictionary.
///
/// `at_limit` means the dictionary is at its write limit and only an EOPM is
/// acceptable. All reads happen before the first dictionary write, so a
/// `NeedInput` stop leaves the dictionary untouched.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn symbol<const SAFE: bool, B: DictBuf>(
    rc: &mut Rc,
    inp: &mut Input<'_, SAFE>,
    probs: &mut Probs,
    undo: &mut Undo,
    st: &mut Locals,
    dict: &mut Dict<B>,
    p: Params,
    eopm_valid: bool,
    at_limit: bool,
) -> core::result::Result<Sym, Stop> {
    let pos_state = dict.pos & p.pos_mask;
    let state = st.state;

    if bit(
        rc,
        inp,
        probs,
        undo,
        IS_MATCH + state * POS_STATES_MAX + pos_state,
    )? == 0
    {
        // Literal
        let base = if SAFE {
            p.literal_coder(position_and_previous(dict))
        } else {
            debug_assert_eq!(st.coder, p.literal_coder(position_and_previous(dict)));
            st.coder
        };
        #[cfg(all(target_arch = "aarch64", not(feature = "portable"), not(miri)))]
        if !SAFE {
            debug_assert!(base + 0x300 <= PROBS_SIZE);
            debug_assert_eq!(st.root, prob(probs, base + 1));
            let match_byte = if state < 7 {
                None
            } else {
                Some(dict.get(st.reps[0]) as u32)
            };
            // SAFETY: the literal coder is inside `probs` (see `prob`), and so
            // is the next one, which `mask` and `lc` select as in
            // `Params::literal_coder`. The fast path has at least FAST_MIN input
            // bytes left. `reset` asserts lc <= 4.
            #[allow(unsafe_code)]
            let (byte, coder, root) = unsafe {
                super::range_asm::literal_and_next(
                    &mut rc.range,
                    &mut rc.code,
                    inp.buf,
                    &mut inp.pos,
                    probs.as_mut_ptr(),
                    base,
                    st.root,
                    match_byte,
                    super::range_asm::NextLiteral {
                        pos: dict.pos as u32 + 1,
                        mask: p.literal_mask,
                        lc: p.lc,
                    },
                )
            };
            if at_limit {
                return Err(Stop::Data);
            }
            st.state = state_after_literal(state);
            dict.put(byte as u8);
            debug_assert_eq!(coder, p.literal_coder(position_and_previous(dict)));
            debug_assert_eq!(root, prob(probs, coder + 1));
            st.coder = coder;
            st.root = root;
            return Ok(Sym::Out(0));
        }
        #[cfg(all(target_arch = "x86_64", not(feature = "portable"), not(miri)))]
        if !SAFE && state < 7 {
            debug_assert!(base + 0x300 <= PROBS_SIZE);
            debug_assert_eq!(st.root, prob(probs, base + 1));
            // SAFETY: the literal coder is inside `probs` (see `prob`), and
            // the fast path has at least FAST_MIN input bytes left.
            #[allow(unsafe_code)]
            let byte = unsafe {
                let p = probs.as_mut_ptr().add(base);
                super::range_asm::literal(
                    &mut rc.range,
                    &mut rc.code,
                    inp.buf,
                    &mut inp.pos,
                    p,
                    st.root,
                )
            };
            return finish_literal::<SAFE, B>(st, dict, probs, p, byte, at_limit);
        }
        let byte = if state < 7 {
            bittree::<SAFE, 8>(rc, inp, probs, undo, base)?
        } else {
            // Matched literal: while the decoded bits equal the match byte's,
            // the probabilities come from the upper half of the coder. After
            // the first difference the rest is a plain literal tree (LZMA SDK).
            #[cfg(all(target_arch = "x86_64", not(feature = "portable"), not(miri)))]
            if !SAFE {
                debug_assert!(base + 0x300 <= PROBS_SIZE);
                // SAFETY: the literal coder is inside `probs` (see `prob`), and
                // the fast path has at least FAST_MIN input bytes left.
                #[allow(unsafe_code)]
                let byte = unsafe {
                    super::range_asm::matched_literal(
                        &mut rc.range,
                        &mut rc.code,
                        inp.buf,
                        &mut inp.pos,
                        probs.as_mut_ptr().add(base),
                        dict.get(st.reps[0]) as u32,
                    )
                };
                return finish_literal::<SAFE, B>(st, dict, probs, p, byte, at_limit);
            }
            let mut match_byte = dict.get(st.reps[0]) as u32;
            let mut sym = 1u32;
            while sym < 0x100 {
                match_byte <<= 1;
                let match_bit = match_byte & 0x100;
                let b = bit_bl(
                    rc,
                    inp,
                    probs,
                    undo,
                    base + (0x100 + match_bit + sym) as usize,
                )?;
                sym = (sym << 1) + b;
                if b << 8 != match_bit {
                    break;
                }
            }
            literal_tail(rc, inp, probs, undo, base, sym)? - 0x100
        };
        return finish_literal::<SAFE, B>(st, dict, probs, p, byte, at_limit);
    }

    let len;
    if bit(rc, inp, probs, undo, IS_REP + state)? == 0 {
        // Simple match
        let dist_state;
        (len, dist_state) = len_decode(rc, inp, probs, undo, LEN, pos_state)?;
        let slot = bittree::<SAFE, 6>(rc, inp, probs, undo, DIST_SLOT + dist_state * DIST_SLOTS)?;
        let dist = if slot < DIST_MODEL_START {
            slot
        } else {
            let limit = (slot >> 1) - 1;
            let base = (2 | (slot & 1)) << limit;
            if slot < DIST_MODEL_END {
                base + bittree_rev(
                    rc,
                    inp,
                    probs,
                    undo,
                    DIST_SPECIAL + base as usize - slot as usize - 1,
                    limit,
                )?
            } else {
                let d = base + (direct_bits(rc, inp, limit - ALIGN_BITS)? << ALIGN_BITS);
                if !SAFE {
                    prefetch_source(dict, d, len);
                }
                // Can wrap only for the end marker.
                d.wrapping_add(align_bits(rc, inp, probs, undo)?)
            }
        };
        if dist == u32::MAX {
            return if eopm_valid {
                Ok(Sym::Eopm)
            } else {
                Err(Stop::Data)
            };
        }
        if at_limit || dist as usize >= dict.full() {
            return Err(Stop::Data);
        }
        st.state = if state < 7 { 7 } else { 10 };
        st.reps = [dist, st.reps[0], st.reps[1], st.reps[2]];
    } else {
        if dict.is_empty() {
            return Err(Stop::Data);
        }
        if bit(rc, inp, probs, undo, IS_REP0 + state)? == 0 {
            if bit(
                rc,
                inp,
                probs,
                undo,
                IS_REP0_LONG + state * POS_STATES_MAX + pos_state,
            )? == 0
            {
                // Short rep: one byte from rep0
                if at_limit {
                    return Err(Stop::Data);
                }
                st.state = if state < 7 { 9 } else { 11 };
                let b = dict.get(st.reps[0]);
                dict.put(b);
                if !SAFE {
                    st.coder = p.literal_coder(((dict.pos as u32) << 8) + b as u32);
                    st.root = prob(probs, st.coder + 1);
                }
                return Ok(Sym::Out(0));
            }
        } else {
            let r = st.reps;
            st.reps = if bit(rc, inp, probs, undo, IS_REP1 + state)? == 0 {
                [r[1], r[0], r[2], r[3]]
            } else if bit(rc, inp, probs, undo, IS_REP2 + state)? == 0 {
                [r[2], r[0], r[1], r[3]]
            } else {
                [r[3], r[0], r[1], r[2]]
            };
        }
        (len, _) = len_decode(rc, inp, probs, undo, REP_LEN, pos_state)?;
        if at_limit {
            return Err(Stop::Data);
        }
        st.state = if state < 7 { 8 } else { 11 };
    }
    let left = dict.repeat(st.reps[0], len);
    if !SAFE {
        st.coder = p.literal_coder(((dict.pos as u32) << 8) + dict.buf[dict.pos - 1] as u32);
        st.root = prob(probs, st.coder + 1);
    }
    Ok(Sym::Out(left))
}

/// Streaming LZMA decoder state.
pub(crate) struct LzmaDecoder {
    probs: Box<Probs>,
    params: Params,
    st: Locals,
    rc: Rc,
    rc_init_left: u8,
    /// Remaining length of a match that didn't fit before the limit.
    pending: u32,
    /// Input bytes kept from a symbol that ran out of input.
    tmp: [u8; FAST_MIN],
    tmp_len: usize,
    /// Remaining uncompressed size, if known.
    remaining: Option<u64>,
    allow_eopm: bool,
    /// The known size was reached but the range coder isn't finished, so
    /// the next symbol must be an end marker.
    expect_eopm: bool,
    /// An end marker was decoded; waiting to finish the range decoder.
    eopm_seen: bool,
}

impl core::fmt::Debug for LzmaDecoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LzmaDecoder")
            .field("remaining", &self.remaining)
            .finish_non_exhaustive()
    }
}

/// Result of [`LzmaDecoder::decode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    /// More input or output space is needed.
    Ok,
    /// End of the LZMA data.
    End,
}

impl LzmaDecoder {
    pub(crate) fn new(props: LzmaProps) -> Self {
        let mut d = Self::without_props();
        d.reset(props);
        d
    }

    /// A decoder that needs a [`Self::reset`] before it decodes. Only that
    /// fills the probabilities, and only as many as the properties need:
    /// for a small file, filling them more than once takes a noticeable part
    /// of the time (#245).
    pub(crate) fn without_props() -> Self {
        // Through a `Vec`, because `Box::new` of an array this large builds
        // it on the stack and copies it.
        let probs = alloc::vec![0; PROBS_SIZE].into_boxed_slice();
        Self {
            probs: probs.try_into().expect("PROBS_SIZE elements"),
            params: Params {
                lc: 0,
                literal_mask: 0,
                pos_mask: 0,
            },
            st: Locals {
                state: 0,
                reps: [0; 4],
                coder: 0,
                root: 0,
            },
            rc: Rc {
                range: u32::MAX,
                code: 0,
            },
            rc_init_left: 5,
            pending: 0,
            tmp: [0; FAST_MIN],
            tmp_len: 0,
            remaining: None,
            allow_eopm: true,
            expect_eopm: false,
            eopm_seen: false,
        }
    }

    /// Resets the probabilities, state and range decoder with new
    /// properties (keeps the dictionary).
    pub(crate) fn reset(&mut self, props: LzmaProps) {
        let lc = props.lc as u32;
        let lp = props.lp as u32;
        // The unchecked probability reads depend on these bounds: the
        // literal coders end within `Probs` for lc + lp <= 4, and pos_state
        // stays below 16 for pb <= 4. Every caller validates them; this
        // keeps the invariant local to the code that relies on it.
        assert!(lc + lp <= 4 && props.pb <= 4, "invalid LZMA properties");
        self.params = Params {
            lc,
            literal_mask: (0x100 << lp) - (0x100 >> lc),
            pos_mask: (1 << props.pb) - 1,
        };
        let used = LITERAL + (LITERAL_CODER_SIZE << (lc + lp));
        self.probs[..used].fill(PROB_INIT);
        self.st = Locals {
            state: 0,
            reps: [0; 4],
            coder: 0,
            root: 0,
        };
        self.reset_rc();
    }

    fn reset_rc(&mut self) {
        self.rc = Rc {
            range: u32::MAX,
            code: 0,
        };
        self.rc_init_left = 5;
        self.pending = 0;
        self.tmp_len = 0;
        self.expect_eopm = false;
        self.eopm_seen = false;
    }

    /// Sets the uncompressed size of what follows (`None` = unknown, EOPM
    /// required) and whether an EOPM may follow a known size. Also starts a
    /// new range decoder (LZMA2 chunks each have their own).
    pub(crate) fn set_uncompressed(&mut self, size: Option<u64>, allow_eopm: bool) {
        self.remaining = size;
        self.allow_eopm = allow_eopm;
        self.reset_rc();
    }

    #[inline]
    fn next_byte(&mut self, inp: &[u8], ip: &mut usize) -> Option<u8> {
        if self.tmp_len > 0 {
            let b = self.tmp[0];
            self.tmp.copy_within(1..self.tmp_len, 0);
            self.tmp_len -= 1;
            Some(b)
        } else if *ip < inp.len() {
            *ip += 1;
            Some(inp[*ip - 1])
        } else {
            None
        }
    }

    /// Final normalization; `None` if a byte is needed but unavailable,
    /// otherwise whether the range decoder ended cleanly.
    fn try_finish(&mut self, inp: &[u8], ip: &mut usize) -> Option<bool> {
        if self.rc.range < TOP {
            let b = self.next_byte(inp, ip)?;
            self.rc.range <<= 8;
            self.rc.code = (self.rc.code << 8) | b as u32;
        }
        Some(self.rc.code == 0 && self.tmp_len == 0)
    }

    /// Decodes from `inp` into `dict` up to `dict.limit`. Returns the number
    /// of input bytes consumed. Input that ends mid-symbol is buffered
    /// internally and counts as consumed.
    ///
    /// `ends` says that `inp` goes to the end of the LZMA data, so running out
    /// of it is an error. That allows a faster end.
    pub(crate) fn decode<B: DictBuf>(
        &mut self,
        dict: &mut Dict<B>,
        inp: &[u8],
        ends: bool,
    ) -> Result<(usize, Progress)> {
        let mut ip = 0;
        while self.rc_init_left > 0 {
            let Some(&b) = inp.get(ip) else {
                return Ok((ip, Progress::Ok));
            };
            if self.rc_init_left == 5 && b != 0 {
                return Err(Error::Data);
            }
            self.rc.code = (self.rc.code << 8) | b as u32;
            ip += 1;
            self.rc_init_left -= 1;
        }

        let saved_limit = dict.limit;
        let start = dict.pos;
        let mut might_finish = false;
        if let Some(rem) = self.remaining
            && rem <= (dict.limit - dict.pos) as u64
        {
            dict.limit = dict.pos + rem as usize;
            might_finish = true;
        }
        dict.init_to_limit();
        let r = self.run(dict, inp, &mut ip, might_finish, ends);
        dict.limit = saved_limit;

        if let Some(rem) = &mut self.remaining {
            *rem -= (dict.pos - start) as u64;
            if *rem == 0 && self.pending > 0 {
                return Err(Error::Data);
            }
        }
        r.map(|p| (ip, p))
    }

    fn run<B: DictBuf>(
        &mut self,
        dict: &mut Dict<B>,
        inp: &[u8],
        ip: &mut usize,
        might_finish: bool,
        ends: bool,
    ) -> Result<Progress> {
        if self.eopm_seen {
            return match self.try_finish(inp, ip) {
                None => Ok(Progress::Ok),
                Some(true) => Ok(Progress::End),
                Some(false) => Err(Error::Data),
            };
        }
        if self.pending > 0 {
            self.pending = dict.repeat(self.st.reps[0], self.pending);
            if self.pending > 0 {
                return Ok(Progress::Ok);
            }
        }
        let mut eopm_valid = self.remaining.is_none() || self.expect_eopm;
        loop {
            let at_limit = dict.pos == dict.limit;
            if at_limit {
                if !might_finish {
                    return Ok(Progress::Ok);
                }
                if !self.expect_eopm {
                    match self.try_finish(inp, ip) {
                        None => return Ok(Progress::Ok),
                        Some(true) => return Ok(Progress::End),
                        Some(false) if !self.allow_eopm => return Err(Error::Data),
                        Some(false) => {
                            self.expect_eopm = true;
                            eopm_valid = true;
                        }
                    }
                }
            }

            if !at_limit && self.tmp_len == 0 && (ends || inp.len() - *ip >= FAST_MIN) {
                let n = inp.len() - *ip;
                if n < FAST_MIN {
                    // The last symbols: the fast loop goes on in a copy with
                    // enough zeros after the end, which only corrupt data
                    // reads. The safe path below costs small files several
                    // percent (#245).
                    let mut buf = [0u8; 2 * FAST_MIN];
                    buf[..n].copy_from_slice(&inp[*ip..]);
                    let mut used = 0;
                    let r = self.run_fast(dict, &buf[..n + FAST_MIN], &mut used, eopm_valid)?;
                    if used > n {
                        return Err(Error::Data);
                    }
                    *ip += used;
                    match r {
                        None => continue,
                        Some(p) => return Ok(p),
                    }
                }
                match self.run_fast(dict, inp, ip, eopm_valid)? {
                    None => continue,
                    Some(p) => return Ok(p),
                }
            }

            // Safe path: one symbol through the staging buffer.
            let mut buf = [0u8; FAST_MIN];
            let tl = self.tmp_len;
            buf[..tl].copy_from_slice(&self.tmp[..tl]);
            let n_new = (inp.len() - *ip).min(FAST_MIN - tl);
            buf[tl..tl + n_new].copy_from_slice(&inp[*ip..*ip + n_new]);
            let n = tl + n_new;

            let mut rc = self.rc;
            let mut st = self.st;
            let mut undo = Undo::new();
            let mut input = Input::<true> {
                buf: &buf[..n],
                pos: 0,
            };
            let r = symbol::<true, B>(
                &mut rc,
                &mut input,
                &mut self.probs,
                &mut undo,
                &mut st,
                dict,
                self.params,
                eopm_valid,
                at_limit,
            );
            match r {
                Err(Stop::NeedInput) => {
                    undo.rollback(&mut self.probs);
                    if n == FAST_MIN {
                        return Err(Error::Data);
                    }
                    self.tmp[..n].copy_from_slice(&buf[..n]);
                    self.tmp_len = n;
                    *ip += n_new;
                    return Ok(Progress::Ok);
                }
                Err(Stop::Data) => return Err(Error::Data),
                Ok(sym) => {
                    let used = input.pos;
                    self.rc = rc;
                    self.st = st;
                    let from_tmp = used.min(tl);
                    self.tmp.copy_within(from_tmp..tl, 0);
                    self.tmp_len = tl - from_tmp;
                    *ip += used - from_tmp;
                    match sym {
                        Sym::Out(pending) => {
                            self.pending = pending;
                            if pending > 0 {
                                return Ok(Progress::Ok);
                            }
                        }
                        Sym::Eopm => {
                            self.eopm_seen = true;
                            return match self.try_finish(inp, ip) {
                                None => Ok(Progress::Ok),
                                Some(true) => Ok(Progress::End),
                                Some(false) => Err(Error::Data),
                            };
                        }
                    }
                }
            }
        }
    }

    /// Decodes symbols while plenty of input is available. Returns `None` to
    /// continue in the caller's loop, or the final progress.
    fn run_fast<B: DictBuf>(
        &mut self,
        dict: &mut Dict<B>,
        inp: &[u8],
        ip: &mut usize,
        eopm_valid: bool,
    ) -> Result<Option<Progress>> {
        let (r, pos) = self.fast_loop(dict.view(), inp, ip, eopm_valid);
        dict.pos = pos;
        r
    }

    /// [`Self::run_fast`]. Also returns the new position in the dictionary.
    #[inline(never)]
    fn fast_loop(
        &mut self,
        mut dict: Dict<&mut [u8]>,
        inp: &[u8],
        ip: &mut usize,
        eopm_valid: bool,
    ) -> (Result<Option<Progress>>, usize) {
        let dict = &mut dict;
        let mut rc = self.rc;
        let mut st = self.st;
        st.coder = self.params.literal_coder(position_and_previous(dict));
        st.root = prob(&self.probs, st.coder + 1);
        let params = self.params;
        let fast_end = inp.len() - FAST_MIN;
        assert!(dict.limit <= dict.buf.len());
        let mut input = Input::<false> { buf: inp, pos: *ip };
        let mut undo = Undo::new();
        let mut out = None;
        while input.pos <= fast_end && dict.pos < dict.limit {
            match symbol::<false, &mut [u8]>(
                &mut rc,
                &mut input,
                &mut self.probs,
                &mut undo,
                &mut st,
                dict,
                params,
                eopm_valid,
                false,
            ) {
                Ok(Sym::Out(0)) => {}
                Ok(Sym::Out(pending)) => {
                    self.pending = pending;
                    out = Some(Progress::Ok);
                    break;
                }
                Ok(Sym::Eopm) => {
                    self.eopm_seen = true;
                    break;
                }
                Err(e) => {
                    self.rc = rc;
                    self.st = st;
                    *ip = input.pos;
                    return (Err(e.into()), dict.pos);
                }
            }
        }
        self.rc = rc;
        self.st = st;
        *ip = input.pos;
        if self.eopm_seen {
            let r = match self.try_finish(inp, ip) {
                None => Ok(Some(Progress::Ok)),
                Some(true) => Ok(Some(Progress::End)),
                Some(false) => Err(Error::Data),
            };
            return (r, dict.pos);
        }
        (Ok(out), dict.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Direct bits by division must give the bits, the range decoder and the
    /// input position of one bit at a time, after the normalization that
    /// follows.
    #[test]
    fn divided_direct_bits_match_single_bits() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for k in 0..if cfg!(miri) { 500 } else { 400_000 } {
            let n = 1 + k % 26;
            let (a, b) = (random(), random());
            let mut buf = [0; 24];
            for c in buf.chunks_exact_mut(8) {
                c.copy_from_slice(&random().to_le_bytes());
            }
            // Ranges of every size from 2^16, the smallest after a bit with
            // a probability.
            let range = ((a as u32) | 1 << 31) >> ((a >> 32) % 16);
            let code = match b >> 61 {
                0 => 0,
                1 => range - 1,
                2 => range / 2,
                // Corrupt data.
                3 => range.saturating_add((b as u32) >> 8),
                _ => b as u32 % range,
            };
            let (mut rc, mut rc1) = (Rc { range, code }, Rc { range, code });
            let mut inp = Input::<false> { buf: &buf, pos: 3 };
            let mut inp1 = Input::<true> { buf: &buf, pos: 3 };
            let v = direct_bits(&mut rc, &mut inp, n).unwrap();
            let v1 = direct_bits(&mut rc1, &mut inp1, n).unwrap();
            // What follows, the align bits, starts with this.
            inp.normalize(&mut rc).unwrap();
            inp1.normalize(&mut rc1).unwrap();
            assert_eq!(
                (v, rc.range, rc.code, inp.pos),
                (v1, rc1.range, rc1.code, inp1.pos),
                "{range:#x} {code:#x} {n}"
            );
        }
    }

    #[test]
    fn single_formula_update_matches_both_branches() {
        for p in 1..BIT_MODEL_TOTAL {
            assert_eq!(
                updated(p, true) as u16,
                (p - (p >> MOVE_BITS)) as u16,
                "p={p} bit=1"
            );
            assert_eq!(
                updated(p, false) as u16,
                (p + ((BIT_MODEL_TOTAL - p) >> MOVE_BITS)) as u16,
                "p={p} bit=0"
            );
        }
    }

    /// The fast path (the x86-64 assembly where it is used) and the checked
    /// path decode the reverse bit trees (align bits, and the low bits of
    /// distance slots 4 to 13) alike: same result, coder state, input
    /// position and probabilities.
    #[test]
    fn reverse_trees_fast_match_checked() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let steps = if cfg!(miri) { 50 } else { 20_000 };
        for _ in 0..steps {
            let mut probs = alloc::boxed::Box::new([0u16; PROBS_SIZE]);
            for p in &mut probs[DIST_SPECIAL..ALIGN + 16] {
                *p = 1 + (next() % (BIT_MODEL_TOTAL as u64 - 1)) as u16;
            }
            let buf: alloc::vec::Vec<u8> = (0..FAST_MIN + 8).map(|_| next() as u8).collect();
            // A normalized coder: range >= 2^24 (or about to be refilled), code < range.
            let range = (next() as u32).max(1 << 20);
            let rc = Rc {
                range,
                code: (next() as u32) % range,
            };
            let (mut rc_a, mut rc_b) = (rc, rc);
            let (mut probs_a, mut probs_b) = (probs.clone(), probs);
            let mut in_a = Input::<false> { buf: &buf, pos: 0 };
            let mut in_b = Input::<true> { buf: &buf, pos: 0 };
            let bits = 1 + (next() % 6) as u32;
            let (a, b) = if bits == 6 {
                (
                    align_bits(&mut rc_a, &mut in_a, &mut probs_a, &mut Undo::new()),
                    align_bits(&mut rc_b, &mut in_b, &mut probs_b, &mut Undo::new()),
                )
            } else {
                let base = DIST_SPECIAL + (next() % 32) as usize;
                (
                    bittree_rev(
                        &mut rc_a,
                        &mut in_a,
                        &mut probs_a,
                        &mut Undo::new(),
                        base,
                        bits,
                    ),
                    bittree_rev(
                        &mut rc_b,
                        &mut in_b,
                        &mut probs_b,
                        &mut Undo::new(),
                        base,
                        bits,
                    ),
                )
            };
            let (a, b) = (a.unwrap(), b.unwrap());
            assert_eq!(a, b);
            assert_eq!((rc_a.range, rc_a.code), (rc_b.range, rc_b.code));
            assert_eq!(in_a.pos, in_b.pos);
            assert!(probs_a[..] == probs_b[..]);
        }
    }

    /// The fast and the checked path decode any symbol alike, from any coder
    /// state and probabilities and with all literal and position parameters:
    /// same output, state, coder state, input position and probabilities. Debug
    /// assertions check the next literal coder that the fast path prepares.
    #[test]
    fn symbols_fast_match_checked() {
        let mut x = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let steps = if cfg!(miri) { 20 } else { 6_000 };
        let mut kinds = [0u32; 3];
        for _ in 0..steps {
            let (lc, lp) =
                [(0, 0), (3, 0), (4, 0), (0, 4), (2, 2), (1, 3), (0, 2)][(next() % 7) as usize];
            let pb = (next() % 5) as u32;
            let p = Params {
                lc,
                literal_mask: (0x100 << lp) - (0x100 >> lc),
                pos_mask: (1 << pb) - 1,
            };
            let mut probs = alloc::boxed::Box::new([0u16; PROBS_SIZE]);
            for q in probs.chunks_mut(4) {
                let r = next();
                for (k, q) in q.iter_mut().enumerate() {
                    *q = 31 + ((r >> (16 * k)) % (BIT_MODEL_TOTAL as u64 - 61)) as u16;
                }
            }
            let buf: alloc::vec::Vec<u8> = (0..FAST_MIN + 8).map(|_| next() as u8).collect();
            let range = (next() as u32).max(1 << 20);
            let rc = Rc {
                range,
                code: (next() as u32) % range,
            };
            let mut dict = Dict::new_flat(alloc::vec::Vec::new(), 0, u32::MAX);
            let filled = 40 + (next() % 600) as usize;
            dict.limit = filled + 300;
            dict.init_to_limit();
            for _ in 0..filled {
                dict.put(next() as u8);
            }
            let mut rep = || (next() % filled as u64) as u32;
            let reps = [rep(), rep(), rep(), rep()];
            let coder = p.literal_coder(position_and_previous(&dict));
            let st = Locals {
                state: (next() % 12) as usize,
                reps,
                coder,
                root: prob(&probs, coder + 1),
            };
            let (mut rc_a, mut rc_b, mut st_a, mut st_b) = (rc, rc, st, st);
            let (mut probs_a, mut probs_b) = (probs.clone(), probs);
            let mut in_a = Input::<false> { buf: &buf, pos: 0 };
            let mut in_b = Input::<true> { buf: &buf, pos: 0 };
            let mut old = dict.buf.clone();
            let pos = dict.pos;
            let a = symbol::<false, _>(
                &mut rc_a,
                &mut in_a,
                &mut probs_a,
                &mut Undo::new(),
                &mut st_a,
                &mut dict,
                p,
                true,
                false,
            );
            let (end, out) = (dict.pos, dict.buf.clone());
            core::mem::swap(&mut dict.buf, &mut old);
            dict.pos = pos;
            let b = symbol::<true, _>(
                &mut rc_b,
                &mut in_b,
                &mut probs_b,
                &mut Undo::new(),
                &mut st_b,
                &mut dict,
                p,
                true,
                false,
            );
            match (a, b) {
                (Ok(Sym::Out(a)), Ok(Sym::Out(b))) => {
                    assert_eq!(a, b);
                    kinds[usize::from(end - pos > 1)] += 1;
                }
                // A distance before the start of the data.
                (Err(Stop::Data), Err(Stop::Data)) => kinds[2] += 1,
                _ => panic!("different results"),
            }
            assert_eq!(end, dict.pos);
            assert!(out[..end] == dict.buf[..end]);
            assert_eq!((st_a.state, st_a.reps), (st_b.state, st_b.reps));
            assert_eq!((rc_a.range, rc_a.code), (rc_b.range, rc_b.code));
            assert_eq!(in_a.pos, in_b.pos);
            assert!(probs_a[..] == probs_b[..]);
        }
        assert!(cfg!(miri) || kinds.iter().all(|&n| n > 100), "{kinds:?}");
    }
}
