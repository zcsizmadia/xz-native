//! x86-64 inline assembly for the range decoder's bit trees, ported from
//! liblzma 5.8.5 `range_decoder.h` (`LZMA_RANGE_DECODER_CONFIG` 0x1F0).
//!
//! Each step decodes one bit branchlessly with CMOV, and loads both possible
//! next probabilities before the current bit is known. The two probability
//! registers alternate between steps so no moves are needed. Only baseline
//! x86-64 instructions are used, so no CPU feature detection is needed.
//!
//! Used only by the fast decoding path, where at least `FAST_MIN` input bytes
//! remain (more than one symbol can read), so the input reads need no bounds
//! checks; probability indices stay inside their tree as in the Rust version.
#![allow(unsafe_code)]

use core::arch::asm;

/// Reads the next input byte if the range is below 2^24. The input is
/// addressed as base plus index, so the Rust side's index needs no
/// conversion to and from a pointer around each block.
macro_rules! normalize {
    () => {
        concat!(
            "cmp ${top}, {range:e}\n",
            "jae 1f\n",
            "shl $8, {code:e}\n",
            "movb ({in_buf},{in_pos}), {code:l}\n",
            "shl $8, {range:e}\n",
            "inc {in_pos}\n",
            "1:\n",
        )
    };
}

/// Computes the bound into `range` and sets CF to the inverted bit; `t0` and
/// `t1` keep what `range` and `code` need to become for a 1 or a 0 bit.
macro_rules! calc {
    ($p:literal) => {
        concat!(
            "mov {range:e}, {t0:e}\n",
            "shr $11, {range:e}\n",
            "imul {",
            $p,
            ":e}, {range:e}\n",
            "sub {range:e}, {t0:e}\n",
            "mov {code:e}, {t1:e}\n",
            "sub {range:e}, {code:e}\n",
        )
    };
}

/// Applies the decoded bit: range, code, the probability update and its
/// store, and the new symbol (`sbb` adds the bit).
macro_rules! finish {
    ($p:literal, $sbb:literal) => {
        concat!(
            "lea {off}({",
            $p,
            ":r}), {t0:e}\n",
            "cmovb {t1:e}, {code:e}\n",
            "mov {sym:e}, {t1:e}\n",
            "cmovae {",
            $p,
            ":e}, {t0:e}\n",
            "sbb ",
            $sbb,
            ", {sym:e}\n",
            "shr $5, {t0:e}\n",
            "sub {t0:e}, {",
            $p,
            ":e}\n",
            "mov {",
            $p,
            ":x}, ({base},{t1:r},1)\n",
        )
    };
}

/// First step: the symbol is known to be 1.
macro_rules! first {
    ($a:literal, $b:literal) => {
        concat!(
            "movzwl 2({base}), {",
            $a,
            ":e}\n",
            "mov $2, {sym:e}\n",
            "movzwl 4({base}), {",
            $b,
            ":e}\n",
            normalize!(),
            calc!($a),
            "cmovae {t0:e}, {range:e}\n",
            "movzwl 6({base}), {t0:e}\n",
            "cmovae {t0:e}, {",
            $b,
            ":e}\n",
            finish!($a, "$-1"),
        )
    };
}

/// [`first!`] with the root's probability already loaded.
macro_rules! first_loaded {
    ($a:literal, $b:literal) => {
        concat!(
            "mov $2, {sym:e}\n",
            "movzwl 4({base}), {",
            $b,
            ":e}\n",
            normalize!(),
            calc!($a),
            "cmovae {t0:e}, {range:e}\n",
            "movzwl 6({base}), {t0:e}\n",
            "cmovae {t0:e}, {",
            $b,
            ":e}\n",
            finish!($a, "$-1"),
        )
    };
}

/// Middle step: preloads both children of the next node.
macro_rules! middle {
    ($a:literal, $b:literal) => {
        concat!(
            "movzwl ({base},{sym:r},4), {",
            $b,
            ":e}\n",
            normalize!(),
            calc!($a),
            "cmovae {t0:e}, {range:e}\n",
            "movzwl 2({base},{sym:r},4), {t0:e}\n",
            "lea ({sym:r},{sym:r}), {sym:e}\n",
            "cmovae {t0:e}, {",
            $b,
            ":e}\n",
            finish!($a, "$-1"),
        )
    };
}

/// Last step: no preloading; `sbb` also removes the tree's leading 1 bit.
macro_rules! last {
    ($a:literal) => {
        concat!(
            "add {sym:e}, {sym:e}\n",
            normalize!(),
            calc!($a),
            "cmovae {t0:e}, {range:e}\n",
            finish!($a, "${last_sbb}"),
        )
    };
}

/// Decodes a `BITS`-bit tree whose root is `probs[base + 1]`. `range`,
/// `code` and the input position are updated in place.
macro_rules! bittree_fn {
    ($name:ident, $bits:literal, $($step:expr),+ $(,)?) => {
        /// # Safety
        ///
        /// `probs[base..base + 2^BITS]` must be in bounds, and the input must
        /// have at least as many bytes left as the decoding can read (the fast
        /// path guarantees one symbol's worth).
        #[inline(always)]
        pub(super) unsafe fn $name(
            range: &mut u32,
            code: &mut u32,
            input: &[u8],
            pos: &mut usize,
            probs: *mut u16,
        ) -> u32 {
            // SAFETY: the caller guarantees the input bytes and the tree.
            unsafe {
                let mut in_pos = *pos;
                let sym: usize;
                asm!(
                    $($step),+,
                    range = inout(reg) *range,
                    code = inout(reg) *code,
                    t0 = out(reg) _,
                    t1 = out(reg) _,
                    p0 = out(reg) _,
                    p1 = out(reg) _,
                    sym = out(reg) sym,
                    in_buf = in(reg) input.as_ptr(),
            in_pos = inout(reg) in_pos,
                    base = in(reg) probs,
                    top = const 1 << 24,
                    off = const -2017,
                    last_sbb = const (1 << $bits) - 1,
                    options(att_syntax, nostack),
                );
                // A symbol reads at most 20 bytes and the fast path keeps FAST_MIN
                // available, so the end of the input is never passed.
                debug_assert!(in_pos <= input.len());
                *pos = in_pos;
                sym as u32
            }
        }
    };
}

bittree_fn!(
    bittree3,
    3,
    first!("p0", "p1"),
    middle!("p1", "p0"),
    last!("p0")
);
bittree_fn!(
    bittree6,
    6,
    first!("p0", "p1"),
    middle!("p1", "p0"),
    middle!("p0", "p1"),
    middle!("p1", "p0"),
    middle!("p0", "p1"),
    last!("p1"),
);
bittree_fn!(
    bittree8,
    8,
    first!("p0", "p1"),
    middle!("p1", "p0"),
    middle!("p0", "p1"),
    middle!("p1", "p0"),
    middle!("p0", "p1"),
    middle!("p1", "p0"),
    middle!("p0", "p1"),
    last!("p1"),
);

/// Decodes a plain literal whose coder starts at `probs`, with the value of
/// `probs[1]` in `root`.
///
/// # Safety
///
/// As for `bittree8`.
#[inline(always)]
pub(super) unsafe fn literal(
    range: &mut u32,
    code: &mut u32,
    input: &[u8],
    pos: &mut usize,
    probs: *mut u16,
    root: u32,
) -> u32 {
    // SAFETY: the caller guarantees the input bytes and the tree.
    unsafe {
        let mut in_pos = *pos;
        let sym: usize;
        asm!(
            first_loaded!("p0", "p1"),
            middle!("p1", "p0"),
            middle!("p0", "p1"),
            middle!("p1", "p0"),
            middle!("p0", "p1"),
            middle!("p1", "p0"),
            middle!("p0", "p1"),
            last!("p1"),
            range = inout(reg) *range,
            code = inout(reg) *code,
            t0 = out(reg) _,
            t1 = out(reg) _,
            p0 = inout(reg) root => _,
            p1 = out(reg) _,
            sym = out(reg) sym,
            in_buf = in(reg) input.as_ptr(),
            in_pos = inout(reg) in_pos,
            base = in(reg) probs,
            top = const 1 << 24,
            off = const -2017,
            last_sbb = const 0xFF,
            options(att_syntax, nostack),
        );
        // A symbol reads at most 20 bytes and the fast path keeps FAST_MIN
        // available, so the end of the input is never passed.
        debug_assert!(in_pos <= input.len());
        *pos = in_pos;
        sym as u32
    }
}

/// One bit of a matched literal while all bits before it equal those of the
/// match byte. `{node}` is the index of its probability, in `{p0}`.
///
/// If this bit is equal too, the next node depends only on the match byte,
/// so its probability loads without waiting for this bit. The first bit
/// that differs leaves for the plain literal tree at `$tree`, whose step
/// takes its probability in `$q`. That branch is mispredicted about once per
/// matched literal, which costs less than waiting for a load at every bit.
///
/// `$have` is the shift of `match_byte` (with bit 8 set) that gives the
/// symbol after this bit, `$next` the one that moves the bit after it to
/// bit 8.
macro_rules! matched {
    ($have:literal, $next:literal, $tree:literal, $q:literal) => {
        concat!(
            matched!(@decode),
            "movzwl ({base},{sym:r},2), {",
            $q,
            ":e}\n",
            "mov {match_byte:e}, {t0:e}\n",
            "shr $",
            $have,
            ", {t0:e}\n",
            "mov {match_byte:e}, {node:e}\n",
            "shl $",
            $next,
            ", {node:e}\n",
            "and $0x100, {node:e}\n",
            "cmp {t0:e}, {sym:e}\n",
            "jne ",
            $tree,
            "\n",
            "lea 0x100({node:r},{t0:r}), {node:e}\n",
            "movzwl ({base},{node:r},2), {p0:e}\n",
        )
    };
    (last) => {
        concat!(matched!(@decode), "sub $0x100, {sym:e}\n")
    };
    (@decode) => {
        concat!(
            normalize!(),
            calc!("p0"),
            "cmovae {t0:e}, {range:e}\n",
            "lea {off}({p0:r}), {t0:e}\n",
            "cmovb {t1:e}, {code:e}\n",
            "lea ({sym:r},{sym:r}), {sym:e}\n",
            "cmovae {p0:e}, {t0:e}\n",
            "sbb $-1, {sym:e}\n",
            "shr $5, {t0:e}\n",
            "sub {t0:e}, {p0:e}\n",
            "mov {p0:x}, ({base},{node:r},2)\n",
        )
    };
}

/// Decodes a matched literal whose coder starts at `probs` (index 0).
/// Returns the byte.
///
/// # Safety
///
/// `probs[..0x300]` must be in bounds, and the input must have enough bytes
/// left (the fast path guarantees one symbol's worth).
#[inline(always)]
pub(super) unsafe fn matched_literal(
    range: &mut u32,
    code: &mut u32,
    input: &[u8],
    pos: &mut usize,
    probs: *mut u16,
    match_byte: u32,
) -> u32 {
    // SAFETY: the caller guarantees the input bytes and the coder.
    unsafe {
        let mut in_pos = *pos;
        let mut sym: usize = 1;
        let match_byte = (match_byte | 0x100) as usize;
        // The upper halves of the coder: 0x100 for a match bit of 0, 0x200
        // for 1.
        let mut node = 0x101 + ((match_byte << 1) & 0x100);
        asm!(
            "movzwl ({base},{node:r},2), {p0:e}\n",
            matched!("7", "2", "21f", "p1"),
            matched!("6", "3", "22f", "p0"),
            matched!("5", "4", "23f", "p1"),
            matched!("4", "5", "24f", "p0"),
            matched!("3", "6", "25f", "p1"),
            matched!("2", "7", "26f", "p0"),
            matched!("1", "8", "27f", "p1"),
            matched!(last),
            "jmp 28f\n",
            "21:\n",
            middle!("p1", "p0"),
            "22:\n",
            middle!("p0", "p1"),
            "23:\n",
            middle!("p1", "p0"),
            "24:\n",
            middle!("p0", "p1"),
            "25:\n",
            middle!("p1", "p0"),
            "26:\n",
            middle!("p0", "p1"),
            "27:\n",
            last!("p1"),
            "28:\n",
            range = inout(reg) *range,
            code = inout(reg) *code,
            t0 = out(reg) _,
            t1 = out(reg) _,
            p0 = out(reg) _,
            p1 = out(reg) _,
            sym = inout(reg) sym,
            match_byte = in(reg) match_byte,
            node = inout(reg) node,
            in_buf = in(reg) input.as_ptr(),
            in_pos = inout(reg) in_pos,
            base = in(reg) probs,
            top = const 1 << 24,
            off = const -2017,
            last_sbb = const 0xFF,
            options(att_syntax, nostack),
        );
        let _ = node;
        // A symbol reads at most 20 bytes and the fast path keeps FAST_MIN
        // available, so the end of the input is never passed.
        debug_assert!(in_pos <= input.len());
        *pos = in_pos;
        sym as u32
    }
}

/// One step of the 4-bit reverse bit tree. The node of step `k` is
/// `2^k + sym`, where `sym` holds the bits decoded so far (liblzma's
/// indexing, which builds the result in `sym` directly). `$add` is `2^k`;
/// `$cur` is the byte offset of node `2^k` and `$next0`/`$next1` those of
/// the next step's nodes for a 0 and a 1 bit.
macro_rules! rev {
    (first, $a:literal, $b:literal) => {
        concat!(
            "movzwl 2({base}), {",
            $a,
            ":e}\n",
            "xor {sym:e}, {sym:e}\n",
            "movzwl 4({base}), {",
            $b,
            ":e}\n",
            normalize!(),
            calc!($a),
            "cmovae {t0:e}, {range:e}\n",
            "movzwl 6({base}), {t0:e}\n",
            "cmovae {t0:e}, {",
            $b,
            ":e}\n",
            "lea 1({sym:r}), {t0:e}\n",
            "cmovb {t1:e}, {code:e}\n",
            "cmovae {t0:e}, {sym:e}\n",
            rev!(@update, $a),
            "mov {",
            $a,
            ":x}, 2({base})\n",
        )
    };
    (middle, $a:literal, $b:literal, $add:literal, $cur:literal, $next0:literal, $next1:literal) => {
        concat!(
            "movzwl ",
            $next0,
            "({base},{sym:r},2), {",
            $b,
            ":e}\n",
            normalize!(),
            calc!($a),
            "cmovae {t0:e}, {range:e}\n",
            "movzwl ",
            $next1,
            "({base},{sym:r},2), {t0:e}\n",
            "cmovae {t0:e}, {",
            $b,
            ":e}\n",
            rev!(@bit, $a, $add, $cur),
        )
    };
    (last, $a:literal, $add:literal, $cur:literal) => {
        concat!(
            normalize!(),
            calc!($a),
            "cmovae {t0:e}, {range:e}\n",
            rev!(@bit, $a, $add, $cur),
        )
    };
    (@bit, $a:literal, $add:literal, $cur:literal) => {
        concat!(
            "lea ",
            $add,
            "({sym:r}), {t0:e}\n",
            "cmovb {t1:e}, {code:e}\n",
            "mov {sym:e}, {t1:e}\n",
            "cmovae {t0:e}, {sym:e}\n",
            rev!(@update, $a),
            "mov {",
            $a,
            ":x}, ",
            $cur,
            "({base},{t1:r},2)\n",
        )
    };
    (@update, $a:literal) => {
        concat!(
            "lea {off}({",
            $a,
            ":r}), {t0:e}\n",
            "cmovae {",
            $a,
            ":e}, {t0:e}\n",
            "shr $5, {t0:e}\n",
            "sub {t0:e}, {",
            $a,
            ":e}\n",
        )
    };
}

/// Decodes the 4-bit reverse bit tree whose root is `probs[1]` (the align
/// bits of a distance), node `2^k + sym` at step `k` (liblzma's
/// `rc_bittree_rev4`). Returns the 4 bits, the first decoded lowest.
///
/// # Safety
///
/// `probs[..16]` must be in bounds, and the input must have enough bytes
/// left (the fast path guarantees one symbol's worth).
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
        let sym: usize;
        asm!(
            rev!(first, "p0", "p1"),
            rev!(middle, "p1", "p0", "2", "4", "8", "12"),
            rev!(middle, "p0", "p1", "4", "8", "16", "24"),
            rev!(last, "p1", "8", "16"),
            range = inout(reg) *range,
            code = inout(reg) *code,
            t0 = out(reg) _,
            t1 = out(reg) _,
            p0 = out(reg) _,
            p1 = out(reg) _,
            sym = out(reg) sym,
            in_buf = in(reg) input.as_ptr(),
            in_pos = inout(reg) in_pos,
            base = in(reg) probs,
            top = const 1 << 24,
            off = const -2017,
            options(att_syntax, nostack),
        );
        // A symbol reads at most 20 bytes and the fast path keeps FAST_MIN
        // available, so the end of the input is never passed.
        debug_assert!(in_pos <= input.len());
        *pos = in_pos;
        sym as u32
    }
}
