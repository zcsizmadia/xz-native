//! AArch64 inline assembly for the range decoder's bit trees: the same blocks
//! as in `x86_asm.rs`, with the same trees and results.
//!
//! Each step decodes one bit without a branch on it, and loads both possible
//! next probabilities before the bit is known. The compiler does that for the
//! Rust version too, but it computes the new code as `code - (bit ? bound : 0)`,
//! which makes every bit wait one instruction longer than subtracting first and
//! selecting afterwards. Only baseline AArch64 instructions are used, so no CPU
//! feature detection is needed.
//!
//! Used only by the fast decoding path, where at least `FAST_MIN` input bytes
//! remain (more than one symbol can read), so the input reads need no bounds
//! checks; probability indices stay inside their tree as in the Rust version.
#![allow(unsafe_code)]

use super::decoder::LITERAL;
use core::arch::asm;

/// Reads the next input byte if the range is below 2^24, then decodes a bit
/// with the probability in `{p}`: updates the range and the code, and stores the
/// new probability at `$slot`. The carry flag is the bit.
macro_rules! decode {
    ($slot:expr) => {
        concat!(
            "lsr {t0:w}, {range:w}, #24\n",
            "cbnz {t0:w}, 2f\n",
            "ldrb {t0:w}, [{in_buf}, {in_pos}]\n",
            "lsl {range:w}, {range:w}, #8\n",
            "add {in_pos}, {in_pos}, #1\n",
            "orr {code:w}, {t0:w}, {code:w}, lsl #8\n",
            "2:\n",
            "lsr {bound:w}, {range:w}, #11\n",
            "mul {bound:w}, {bound:w}, {p:w}\n",
            "sub {range:w}, {range:w}, {bound:w}\n",
            "subs {t0:w}, {code:w}, {bound:w}\n",
            "csel {range:w}, {range:w}, {bound:w}, hs\n",
            "csel {code:w}, {t0:w}, {code:w}, hs\n",
            // p - (p >> 5) for a 1, and for a 0 p + ((2048 - p) >> 5), which
            // is p - ((p - 2017) >> 5) with a signed shift.
            "sub {t0:w}, {p:w}, #2017\n",
            "csel {t0:w}, {p:w}, {t0:w}, hs\n",
            "sub {t0:w}, {p:w}, {t0:w}, asr #5\n",
            "strh {t0:w}, ",
            $slot,
            "\n",
        )
    };
}

/// A step of a bit tree whose node `{sym}` has its probability in `{p}`. Leaves
/// the next node and its probability there.
macro_rules! middle {
    () => {
        concat!(
            "add {t1}, {base}, {sym}, lsl #2\n",
            "ldrh {p0:w}, [{t1}]\n",
            "ldrh {p1:w}, [{t1}, #2]\n",
            decode!("[{base}, {sym}, lsl #1]"),
            "adc {sym:w}, {sym:w}, {sym:w}\n",
            "csel {p:w}, {p1:w}, {p0:w}, hs\n",
        )
    };
}

/// The last step of a bit tree, which has no children to load.
macro_rules! last {
    () => {
        concat!(
            decode!("[{base}, {sym}, lsl #1]"),
            "adc {sym:w}, {sym:w}, {sym:w}\n",
        )
    };
}

/// Decodes a bit tree whose root is `probs[1]`, with the value of `probs[1]` in
/// `root`. Returns the symbol with the leading 1 bit.
macro_rules! tree {
    ($range:ident, $code:ident, $input:ident, $pos:ident, $probs:ident, $root:expr, $($step:expr),+) => {{
        let mut in_pos = *$pos;
        let mut sym: usize = 1;
        asm!(
            $($step),+,
            range = inout(reg) *$range,
            code = inout(reg) *$code,
            bound = out(reg) _,
            t0 = out(reg) _,
            t1 = out(reg) _,
            p = inout(reg) $root => _,
            p0 = out(reg) _,
            p1 = out(reg) _,
            sym = inout(reg) sym,
            in_buf = in(reg) $input.as_ptr(),
            in_pos = inout(reg) in_pos,
            base = in(reg) $probs,
            options(nostack),
        );
        // A symbol reads at most 20 bytes and the fast path keeps FAST_MIN
        // available, so the end of the input is never passed.
        debug_assert!(in_pos <= $input.len());
        *$pos = in_pos;
        sym as u32
    }};
}

/// Decodes a 3-bit tree whose root is `probs[1]`.
///
/// # Safety
///
/// `probs[..8]` must be in bounds, and the input must have at least as many
/// bytes left as the decoding can read (the fast path guarantees one symbol's
/// worth).
#[inline(always)]
pub(super) unsafe fn bittree3(
    range: &mut u32,
    code: &mut u32,
    input: &[u8],
    pos: &mut usize,
    probs: *mut u16,
) -> u32 {
    // SAFETY: the caller guarantees the input bytes and the tree.
    unsafe {
        let root = *probs.add(1) as u32;
        tree!(
            range,
            code,
            input,
            pos,
            probs,
            root,
            middle!(),
            middle!(),
            last!()
        ) - 8
    }
}

/// Decodes a 6-bit tree whose root is `probs[1]`.
///
/// # Safety
///
/// As for [`bittree3`], with `probs[..64]`.
#[inline(always)]
pub(super) unsafe fn bittree6(
    range: &mut u32,
    code: &mut u32,
    input: &[u8],
    pos: &mut usize,
    probs: *mut u16,
) -> u32 {
    // SAFETY: the caller guarantees the input bytes and the tree.
    unsafe {
        let root = *probs.add(1) as u32;
        tree!(
            range,
            code,
            input,
            pos,
            probs,
            root,
            middle!(),
            middle!(),
            middle!(),
            middle!(),
            middle!(),
            last!()
        ) - 64
    }
}

/// Decodes an 8-bit tree whose root is `probs[1]`.
///
/// # Safety
///
/// As for [`bittree3`], with `probs[..256]`.
#[inline(always)]
pub(super) unsafe fn bittree8(
    range: &mut u32,
    code: &mut u32,
    input: &[u8],
    pos: &mut usize,
    probs: *mut u16,
) -> u32 {
    // SAFETY: the caller guarantees the input bytes and the tree.
    unsafe {
        let root = *probs.add(1) as u32;
        tree!(
            range,
            code,
            input,
            pos,
            probs,
            root,
            middle!(),
            middle!(),
            middle!(),
            middle!(),
            middle!(),
            middle!(),
            middle!(),
            last!()
        ) - 0x100
    }
}

/// One bit of a matched literal while all bits before it equal those of the
/// match byte. `{node}` is the index of its probability, in `{p}`.
///
/// If this bit is equal too, the next node depends only on the match byte, so
/// its probability loads without waiting for this bit. The first bit that
/// differs leaves for the plain literal tree at `$tree`. That branch is
/// mispredicted about once per matched literal, which costs less than waiting
/// for a load at every bit.
///
/// `$have` is the shift of `match_byte` (with bit 8 set) that gives the symbol
/// after this bit, `$next` the one that moves the bit after it to bit 8.
macro_rules! matched {
    ($have:literal, $next:literal, $tree:literal) => {
        concat!(
            decode!("[{base}, {node}, lsl #1]"),
            "adc {sym:w}, {sym:w}, {sym:w}\n",
            "lsr {t1:w}, {match_byte:w}, #",
            $have,
            "\n",
            "ldrh {p:w}, [{base}, {sym}, lsl #1]\n",
            "lsl {node:w}, {match_byte:w}, #",
            $next,
            "\n",
            "cmp {sym:w}, {t1:w}\n",
            "b.ne ",
            $tree,
            "\n",
            "and {node:w}, {node:w}, #0x100\n",
            "add {t1:w}, {t1:w}, #0x100\n",
            "add {node:w}, {node:w}, {t1:w}\n",
            "ldrh {p:w}, [{base}, {node}, lsl #1]\n",
        )
    };
}

/// Finds the coder of a literal after this one, and the first probability of
/// its tree, when `{sym}` has the first 4 bits of this literal. They are enough,
/// since lc is at most 4, so a next literal doesn't wait for the other bits. The
/// rest of this literal doesn't change that probability, even in the same coder.
macro_rules! next_coder {
    () => {
        concat!(
            "add {next:w}, {next:w}, {sym:w}, lsl #4\n",
            "and {next:w}, {next:w}, {mask:w}\n",
            "lsl {next:w}, {next:w}, {lc:w}\n",
            "add {next:w}, {next:w}, {next:w}, lsl #1\n",
            "add {t1}, {probs}, {next}, lsl #1\n",
            "ldrh {next_root:w}, [{t1}, #{root}]\n",
        )
    };
}

/// What selects the coder of the next literal besides the byte before it.
pub(super) struct NextLiteral {
    /// Its position.
    pub(super) pos: u32,
    /// As in `Params`.
    pub(super) mask: u32,
    pub(super) lc: u32,
}

/// Decodes a literal with the coder at `probs[coder]`, whose plain tree starts
/// with the probability `root`. After a match, `match_byte` is the byte at the
/// last distance. Returns the byte, and for a literal after it the index of its
/// coder and the first probability there.
///
/// # Safety
///
/// `probs` must have `PROBS_SIZE` values, with both coders in bounds, `next.lc`
/// must be at most 4, and the input must have enough bytes left (the fast path
/// guarantees one symbol's worth).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn literal_and_next(
    range: &mut u32,
    code: &mut u32,
    input: &[u8],
    pos: &mut usize,
    probs: *mut u16,
    coder: usize,
    root: u32,
    match_byte: Option<u32>,
    next: NextLiteral,
) -> (u32, usize, u32) {
    // SAFETY: the caller guarantees the input bytes and the coders.
    unsafe {
        let base = probs.add(coder);
        let mut in_pos = *pos;
        let mut sym: usize = 1;
        // `next_coder` adds the byte with a 1 bit above it, which the 1 taken
        // from the position makes up for.
        let mut next_coder = (next.pos.wrapping_sub(1) << 8) as usize;
        let next_root: u32;
        if let Some(match_byte) = match_byte {
            let match_byte = (match_byte | 0x100) as usize;
            // The upper halves of the coder: 0x100 for a match bit of 0, 0x200
            // for 1.
            let node = 0x101 + ((match_byte << 1) & 0x100);
            asm!(
                "ldrh {p:w}, [{base}, {node}, lsl #1]\n",
                matched!("7", "2", "21f"),
                matched!("6", "3", "22f"),
                matched!("5", "4", "23f"),
                matched!("4", "5", "24f"),
                next_coder!(),
                matched!("3", "6", "25f"),
                matched!("2", "7", "26f"),
                matched!("1", "8", "27f"),
                decode!("[{base}, {node}, lsl #1]"),
                "adc {sym:w}, {sym:w}, {sym:w}\n",
                "b 28f\n",
                "21:\n",
                middle!(),
                "22:\n",
                middle!(),
                "23:\n",
                middle!(),
                "24:\n",
                next_coder!(),
                middle!(),
                "25:\n",
                middle!(),
                "26:\n",
                middle!(),
                "27:\n",
                last!(),
                "28:\n",
                range = inout(reg) *range,
                code = inout(reg) *code,
                bound = out(reg) _,
                t0 = out(reg) _,
                t1 = out(reg) _,
                p = out(reg) _,
                p0 = out(reg) _,
                p1 = out(reg) _,
                sym = inout(reg) sym,
                match_byte = in(reg) match_byte,
                node = inout(reg) node => _,
                in_buf = in(reg) input.as_ptr(),
                in_pos = inout(reg) in_pos,
                base = in(reg) base,
                probs = in(reg) probs,
                next = inout(reg) next_coder,
                next_root = out(reg) next_root,
                mask = in(reg) next.mask,
                lc = in(reg) next.lc,
                root = const (LITERAL + 1) * 2,
                options(nostack),
            );
        } else {
            asm!(
                middle!(),
                middle!(),
                middle!(),
                middle!(),
                next_coder!(),
                middle!(),
                middle!(),
                middle!(),
                last!(),
                range = inout(reg) *range,
                code = inout(reg) *code,
                bound = out(reg) _,
                t0 = out(reg) _,
                t1 = out(reg) _,
                p = inout(reg) root => _,
                p0 = out(reg) _,
                p1 = out(reg) _,
                sym = inout(reg) sym,
                in_buf = in(reg) input.as_ptr(),
                in_pos = inout(reg) in_pos,
                base = in(reg) base,
                probs = in(reg) probs,
                next = inout(reg) next_coder,
                next_root = out(reg) next_root,
                mask = in(reg) next.mask,
                lc = in(reg) next.lc,
                root = const (LITERAL + 1) * 2,
                options(nostack),
            );
        }
        // A symbol reads at most 20 bytes and the fast path keeps FAST_MIN
        // available, so the end of the input is never passed.
        debug_assert!(in_pos <= input.len());
        *pos = in_pos;
        (sym as u32 - 0x100, LITERAL + next_coder, next_root)
    }
}

/// One step of the 4-bit reverse bit tree. The node of step `k` is `2^k + sym`,
/// where `sym` holds the bits decoded so far. `$add` is `2^k`; `$cur` is the
/// byte offset of node `2^k` and `$next0`/`$next1` those of the next step's
/// nodes for a 0 and a 1 bit.
macro_rules! rev {
    ($add:literal, $cur:literal, $next0:literal, $next1:literal) => {
        concat!(
            "add {t1}, {base}, {sym}, lsl #1\n",
            "ldrh {p0:w}, [{t1}, #",
            $next0,
            "]\n",
            "ldrh {p1:w}, [{t1}, #",
            $next1,
            "]\n",
            rev!($add, $cur),
            "csel {p:w}, {p1:w}, {p0:w}, hs\n",
        )
    };
    (last, $add:literal, $cur:literal) => {
        concat!("add {t1}, {base}, {sym}, lsl #1\n", rev!($add, $cur))
    };
    ($add:literal, $cur:literal) => {
        concat!(
            decode!(concat!("[{t1}, #", $cur, "]")),
            "add {t0:w}, {sym:w}, #",
            $add,
            "\n",
            "csel {sym:w}, {t0:w}, {sym:w}, hs\n",
        )
    };
}

/// Decodes the 4-bit reverse bit tree whose root is `probs[1]` (the align bits
/// of a distance), node `2^k + sym` at step `k` (liblzma's `rc_bittree_rev4`).
/// Returns the 4 bits, the first decoded lowest.
///
/// # Safety
///
/// `probs[..16]` must be in bounds, and the input must have enough bytes left
/// (the fast path guarantees one symbol's worth).
#[inline(always)]
pub(super) unsafe fn bittree_rev4(
    range: &mut u32,
    code: &mut u32,
    input: &[u8],
    pos: &mut usize,
    probs: *mut u16,
) -> u32 {
    // SAFETY: the caller guarantees the input bytes and the tree.
    unsafe {
        let mut in_pos = *pos;
        let mut sym: usize = 0;
        asm!(
            "ldrh {p:w}, [{base}, #2]\n",
            rev!("1", "2", "4", "6"),
            rev!("2", "4", "8", "12"),
            rev!("4", "8", "16", "24"),
            rev!(last, "8", "16"),
            range = inout(reg) *range,
            code = inout(reg) *code,
            bound = out(reg) _,
            t0 = out(reg) _,
            t1 = out(reg) _,
            p = out(reg) _,
            p0 = out(reg) _,
            p1 = out(reg) _,
            sym = inout(reg) sym,
            in_buf = in(reg) input.as_ptr(),
            in_pos = inout(reg) in_pos,
            base = in(reg) probs,
            options(nostack),
        );
        // A symbol reads at most 20 bytes and the fast path keeps FAST_MIN
        // available, so the end of the input is never passed.
        debug_assert!(in_pos <= input.len());
        *pos = in_pos;
        sym as u32
    }
}

/// Decodes a reverse bit tree of `bits` (1-31) bits whose root is `probs[1]`,
/// with the nodes of a plain tree (liblzma's `rc_bittree_rev`). Returns the
/// bits, the first decoded lowest.
///
/// # Safety
///
/// `probs[..1 << bits]` must be in bounds, `bits` at least 1, and the input
/// must have enough bytes left (the fast path guarantees one symbol's worth).
#[inline(always)]
pub(super) unsafe fn bittree_rev(
    range: &mut u32,
    code: &mut u32,
    input: &[u8],
    pos: &mut usize,
    probs: *mut u16,
    bits: u32,
) -> u32 {
    // SAFETY: the caller guarantees the input bytes and the tree.
    unsafe {
        let mut in_pos = *pos;
        let mut sym: usize = 1;
        asm!(
            "ldrh {p:w}, [{base}, #2]\n",
            "subs {left:w}, {left:w}, #1\n",
            "b.eq 4f\n",
            "3:\n",
            middle!(),
            "subs {left:w}, {left:w}, #1\n",
            "b.ne 3b\n",
            "4:\n",
            last!(),
            range = inout(reg) *range,
            code = inout(reg) *code,
            bound = out(reg) _,
            t0 = out(reg) _,
            t1 = out(reg) _,
            p = out(reg) _,
            p0 = out(reg) _,
            p1 = out(reg) _,
            left = inout(reg) bits => _,
            sym = inout(reg) sym,
            in_buf = in(reg) input.as_ptr(),
            in_pos = inout(reg) in_pos,
            base = in(reg) probs,
            options(nostack),
        );
        // A symbol reads at most 20 bytes and the fast path keeps FAST_MIN
        // available, so the end of the input is never passed.
        debug_assert!(in_pos <= input.len());
        *pos = in_pos;
        // The leading 1 bit ends up just below the result.
        (sym as u32).reverse_bits() >> (32 - bits)
    }
}
