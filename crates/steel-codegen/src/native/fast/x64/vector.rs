//! AVX2 reductions over one or two shared i32 slices. Inputs are the first
//! two integer ABI registers. r8 = n, r9 = element index, r10 = end/zero,
//! r11d = scalar temporary. ymm0..3 are independent sums, ymm4..5 scratch.
//! All six vector registers are volatile even under the Windows x64 ABI.
use super::*;

#[derive(Clone, Copy)]
enum Term {
    Read,
    Product(AsmRegister64),
    Pair(Op, AsmRegister64),
    Positive,
    Negative,
}

fn classify(p: &Plan, id: Id) -> Option<(usize, Term)> {
    let read = |id: Id| match p.nodes[id] {
        Node::Read(i) if p.checked.contains(&i) && i < INPUT.len() => Some(i),
        _ => None,
    };
    match p.nodes[id] {
        Node::Read(_) => Some((read(id)?, Term::Read)),
        Node::Binary(Op::Multiply, l, r) => Some((read(l)?, Term::Product(INPUT[read(r)?]))),
        Node::Binary(op @ (Op::Add | Op::Subtract), l, r) if l != r => {
            Some((read(l)?, Term::Pair(op, INPUT[read(r)?])))
        }
        Node::Select(c, t, f) => {
            let Node::Binary(op, l, r) = p.nodes[c] else {
                return None;
            };
            let zero = |id: Id| matches!(p.nodes[id], Node::Const(0));
            let less = match op {
                Op::Less | Op::LessEqual => true,
                Op::Greater | Op::GreaterEqual => false,
                _ => return None,
            };
            // Both choices give zero at equality. Normalize comparisons
            // with zero on either side and either order of the two arms.
            let (v, negative) = if zero(r) {
                (l, less)
            } else if zero(l) {
                (r, !less)
            } else {
                return None;
            };
            let negative = if t == v && zero(f) {
                negative
            } else if f == v && zero(t) {
                !negative
            } else {
                return None;
            };
            Some((
                read(v)?,
                if negative {
                    Term::Negative
                } else {
                    Term::Positive
                },
            ))
        }
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Address {
    Indexed,
    End,
    Fixed(i32),
}

impl Term {
    fn accumulate(
        self,
        a: &mut CodeAssembler,
        base: AsmRegister64,
        disp: Address,
        sum: AsmRegisterYmm,
    ) -> Encoded<()> {
        let address = |base: AsmRegister64| match disp {
            Address::Fixed(d) => ymmword_ptr(base + d),
            Address::Indexed => ymmword_ptr(base + r9 * 4),
            Address::End => ymmword_ptr(base + r8 * 4 - 32),
        };
        let src = address(base);
        match self {
            Self::Read => return a.vpaddd(sum, sum, src),
            Self::Pair(op, other) => {
                // Preserve modular arithmetic, folding both inputs into
                // the accumulator without an intermediate vector.
                a.vpaddd(sum, sum, src)?;
                return if op == Op::Add {
                    a.vpaddd(sum, sum, address(other))
                } else {
                    a.vpsubd(sum, sum, address(other))
                };
            }
            Self::Product(other) => {
                a.vmovdqu(ymm4, src)?;
                if other == base {
                    a.vpmulld(ymm4, ymm4, ymm4)?;
                } else {
                    a.vpmulld(ymm4, ymm4, address(other))?;
                }
            }
            Self::Positive => a.vpmaxsd(ymm4, ymm5, src)?,
            Self::Negative => a.vpminsd(ymm4, ymm5, src)?,
        }
        a.vpaddd(sum, sum, ymm4)
    }
}

// For two checked read-only streams separated by one or two whole
// vectors, the upper input at i becomes the lower input at i+lag.
// Alternate two sets of registers. The prior value is dead after the
// multiply, so it doubles as the product destination. No lookahead.
fn window_batch(a: &mut CodeAssembler, base: AsmRegister64, lag: usize) -> Encoded<()> {
    let mut repeat = a.create_label();
    let regs = [ymm4, ymm5, ymm2, ymm3];
    let sums = [ymm0, ymm1, ymm2, ymm3];
    // For a two-vector lag YMM2 and YMM3 hold inputs across batches.
    let accumulators = if lag == 2 { 2 } else { 4 };
    for (i, &reg) in regs.iter().take(lag).enumerate() {
        a.vmovdqu(reg, ymmword_ptr(base + 32 * i as i32))?;
    }
    // Advance to the start of the upper input, then traverse its full
    // batches. Each load is within that input's own proven range.
    a.add(base, 128 + 32 * lag as i32)?;
    let emit_batch = |a: &mut CodeAssembler| -> Encoded<()> {
        for i in 0..8 {
            let (prev, next) = if lag == 0 {
                (ymm4, ymm4)
            } else {
                (regs[i % (2 * lag)], regs[(i + lag) % (2 * lag)])
            };
            let sum = sums[i % accumulators];
            a.vmovdqu(next, ymmword_ptr(base + 32 * i as i32 - 128))?;
            a.vpmulld(prev, prev, next)?;
            a.vpaddd(sum, sum, prev)?;
        }
        a.add(base, 256)
    };
    // With a one-vector lag each batch returns the live vector to YMM4.
    // Enter the second half directly for odd counts. As in the ordinary
    // dot loop, JA stops on either zero or borrow after subtracting two.
    if lag == 1 {
        let mut half = a.create_label();
        a.test(r10b, 1)?;
        a.jne(half)?;
        a.set_label(&mut repeat)?;
        emit_batch(a)?;
        a.set_label(&mut half)?;
        emit_batch(a)?;
        a.sub(r10, 2)?;
        a.ja(repeat)?;
    } else {
        a.set_label(&mut repeat)?;
        emit_batch(a)?;
        a.dec(r10)?;
        a.jne(repeat)?;
    }
    a.add(base, -128)?;
    if lag == 2 {
        a.vpxor(ymm2, ymm2, ymm2)?;
        a.vpxor(ymm3, ymm3, ymm3)?;
    }
    Ok(())
}

pub(super) fn emit(a: &mut CodeAssembler, p: &Plan, id: Id, weight: i32) -> Encoded<bool> {
    if p.checked.iter().any(|&i| i >= INPUT.len()) {
        return Ok(false);
    }
    let initial = p.initial.and_then(|i| p.nodes.get(i));
    let simple = classify(p, id)
        .zip(initial)
        .and_then(|((i, op), init)| match init {
            Node::Const(n) => Some((INPUT[i], op, *n)),
            _ => None,
        });
    // Capture invariant scalar arguments before reusing ABI registers for
    // the limit and index. Both paths share exactly the same guards.
    let mixed = if simple.is_none() && weight != 0 {
        let Some(kernel) = mixed::Kernel::schedule(p, id) else {
            return Ok(false);
        };
        kernel.setup(a)?;
        match initial {
            Some(Node::Const(n)) => a.mov(r11d, *n)?,
            Some(Node::Arg(i)) if *i < INT.len() => a.mov(r11d, INT[*i])?,
            _ => return Ok(false),
        }
        Some(kernel)
    } else {
        None
    };
    let mut trap = a.create_label();
    let mut guard = false;
    match p.limit {
        Some(Limit::Len(i)) if i < INPUT.len() => a.mov(r8, qword_ptr(INPUT[i] + 8))?,
        Some(Limit::Arg(i)) if i < INPUT.len() => a.mov(r8, INPUT[i])?,
        #[cfg(windows)]
        Some(Limit::Arg(2)) => {}
        #[cfg(not(windows))]
        Some(Limit::Arg(2)) => a.mov(r8, rdx)?,
        Some(Limit::Fixed(n)) => a.mov(r8d, n)?,
        _ => return Ok(false),
    }
    // Prove every input covers [0,n) before replacing its descriptor
    // with a data pointer. This includes checked but unused input reads.
    for &i in &p.checked {
        if p.limit != Some(Limit::Len(i)) {
            a.cmp(r8, qword_ptr(INPUT[i] + 8))?;
            a.ja(trap)?;
            guard = true;
        }
    }
    if weight == 0 {
        // The result cancelled, but an undersized descriptor still traps.
        let Some(Node::Const(n)) = initial else {
            return Ok(false);
        };
        a.mov(eax, *n)?;
        a.ret()?;
        if guard {
            a.set_label(&mut trap)?;
            a.ud2()?;
        }
        return Ok(true);
    }
    for i in p.data_inputs(id) {
        a.mov(INPUT[i], qword_ptr(INPUT[i]))?;
    }

    if let Some(kernel) = mixed {
        kernel.emit(a, weight, p.hot_len)?;
        if guard {
            a.set_label(&mut trap)?;
            a.ud2()?;
        }
        return Ok(true);
    }
    let Some((base, term, initial)) = simple else {
        return Ok(false);
    };
    let mut scalar = a.create_label();
    let mut vectors = a.create_label();
    let mut setup = a.create_label();
    let mut lane_numbers = a.create_label();
    let mut batch = a.create_label();
    let mut window = a.create_label();
    let mut restore = a.create_label();
    let mut group = a.create_label();
    let mut reduce = a.create_label();
    let mut partial = a.create_label();
    let mut finish = a.create_label();

    a.xor(r9d, r9d)?;
    a.xor(eax, eax)?;
    a.cmp(r8, 8)?;
    a.jb(scalar)?;
    a.vpxor(ymm0, ymm0, ymm0)?;
    if matches!(term, Term::Positive | Term::Negative) {
        a.vpxor(ymm5, ymm5, ymm5)?;
    }
    // An observed trip count never establishes safety. All descriptors
    // have already been checked, and this is a full-width equality test.
    if let Some(n) = p.hot_len.filter(|&n| (8..=64).contains(&n) && n % 8 == 0) {
        let mut general = a.create_label();
        a.cmp(r8, n)?;
        a.jne(general)?;
        if n >= 16 {
            a.vpxor(ymm1, ymm1, ymm1)?;
        }
        for i in 0..n / 8 {
            term.accumulate(
                a,
                base,
                Address::Fixed(32 * i),
                if i % 2 == 0 { ymm0 } else { ymm1 },
            )?;
        }
        if n >= 16 {
            a.vpaddd(ymm0, ymm0, ymm1)?;
        }
        a.jmp(reduce)?;
        a.set_label(&mut general)?;
    }
    a.cmp(r8, 64)?;
    a.jb(vectors)?;
    // For large inputs align the first stream without ever rounding an
    // address down. Count only the first k lanes of a valid 8-element load.
    a.cmp(r8, 256)?;
    a.jb(setup)?;
    a.mov(r10, base)?;
    a.neg(r10d)?;
    a.and(r10d, 31)?;
    a.je(setup)?;
    term.accumulate(a, base, Address::Indexed, ymm0)?;
    a.mov(r9d, r10d)?;
    a.shr(r9d, 2)?;
    a.vmovd(xmm4, r9d)?;
    a.vpbroadcastd(ymm4, xmm4)?;
    a.vpcmpgtd(ymm4, ymm4, ymmword_ptr(lane_numbers))?;
    a.vpand(ymm0, ymm0, ymm4)?;
    // Consume only the counted prefix. Move each distinct stream once.
    a.lea(base, ptr(base + r9 * 4))?;
    let second = match term {
        Term::Product(other) | Term::Pair(_, other) if other != base => Some(other),
        _ => None,
    };
    if let Some(other) = second {
        a.lea(other, ptr(other + r9 * 4))?;
    }
    a.sub(r8, r9)?;
    a.xor(r9d, r9d)?;
    a.set_label(&mut setup)?;
    // Each batch consumes 256 bytes from each stream.
    // A cursor at the midpoint keeps all eight displacements in signed
    // byte range. The large path starts with >=64 elements (>=249 after
    // peeling). Only enter it for floor(remaining / 64) full batches.
    a.mov(r10, r8)?;
    a.shr(r10, 6)?;
    a.and(r8d, 63)?;
    for sum in [ymm1, ymm2, ymm3] {
        a.vpxor(sum, sum, sum)?;
    }
    if let Term::Product(other) = term
        && other != base
    {
        // Amortize the address tests and initial loads across at least
        // eight full batches (512 elements after any alignment prefix).
        let mut general = a.create_label();
        a.cmp(r10, 8)?;
        a.jb(general)?;
        a.mov(r11, other)?;
        a.sub(r11, base)?;
        a.test(r11, 31)?;
        a.jne(general)?;
        a.add(r11, 64)?;
        a.cmp(r11, 128)?;
        a.jbe(window)?;
        a.set_label(&mut general)?;
    }
    a.sub(base, -128)?;
    if let Some(other) = second {
        a.sub(other, -128)?;
    }
    let emit_batch = |a: &mut CodeAssembler| -> Encoded<()> {
        // Keep both cursors absolute. Each pair of independent products
        // uses simple base + displacement addressing on both streams.
        let sums = [ymm0, ymm1, ymm2, ymm3];
        if let Term::Product(other) = term
            && other != base
        {
            for j in 0..4 {
                let d = 64 * j - 128;
                a.vmovdqu(ymm4, ymmword_ptr(base + d))?;
                a.vmovdqu(ymm5, ymmword_ptr(base + d + 32))?;
                a.vpmulld(ymm4, ymm4, ymmword_ptr(other + d))?;
                a.vpmulld(ymm5, ymm5, ymmword_ptr(other + d + 32))?;
                let [lo, hi] = if j % 2 == 0 {
                    [ymm0, ymm1]
                } else {
                    [ymm2, ymm3]
                };
                a.vpaddd(lo, lo, ymm4)?;
                a.vpaddd(hi, hi, ymm5)?;
            }
        } else {
            for (j, sum) in sums.into_iter().cycle().take(8).enumerate() {
                term.accumulate(a, base, Address::Fixed(32 * j as i32 - 128), sum)?;
            }
        }
        if let Some(other) = second {
            a.add(other, 256)?;
        }
        a.add(base, 256)
    };
    // Enter the second half directly for an odd count. After SUB 2,
    // JA rejects both zero (last pair) and borrow (last single batch).
    let mut half = a.create_label();
    a.test(r10b, 1)?;
    a.jne(half)?;
    a.set_label(&mut batch)?;
    emit_batch(a)?;
    a.set_label(&mut half)?;
    emit_batch(a)?;
    a.sub(r10, 2)?;
    a.ja(batch)?;
    // Restore absolute pointers at the first unconsumed element.
    a.add(base, -128)?;
    if let Some(other) = second {
        a.add(other, -128)?;
        a.set_label(&mut restore)?;
    }
    a.vpaddd(ymm0, ymm0, ymm1)?;
    a.vpaddd(ymm2, ymm2, ymm3)?;
    a.vpaddd(ymm0, ymm0, ymm2)?;
    // A whole number of batches needs neither the vector remainder
    // loop nor the partial-vector mask.
    a.test(r8d, r8d)?;
    a.je(reduce)?;
    a.set_label(&mut vectors)?;
    a.mov(r10, r8)?;
    a.and(r10, -8)?;
    a.je(partial)?;
    a.set_label(&mut group)?;
    term.accumulate(a, base, Address::Indexed, ymm0)?;
    a.add(r9, 8)?;
    a.cmp(r9, r10)?;
    a.jb(group)?;

    // At least one whole vector was in range on entry. Reload the
    // final in-bounds vector and keep just the lanes not counted yet.
    // r10 = floor(r8 / 8) * 8, even when we skipped the group loop.
    a.set_label(&mut partial)?;
    a.sub(r10d, r8d)?;
    a.je(reduce)?;
    a.add(r10d, 8)?;
    a.vpxor(ymm1, ymm1, ymm1)?;
    term.accumulate(a, base, Address::End, ymm1)?;
    a.vmovd(xmm2, r10d)?;
    a.vpbroadcastd(ymm2, xmm2)?;
    a.vpcmpgtd(ymm2, ymm2, ymmword_ptr(lane_numbers))?;
    a.vpandn(ymm1, ymm2, ymm1)?;
    a.vpaddd(ymm0, ymm0, ymm1)?;
    a.set_label(&mut reduce)?;
    a.vextracti128(xmm1, ymm0, 1)?;
    a.vpaddd(xmm0, xmm0, xmm1)?;
    for order in [0x4e, 0xb1] {
        a.vpshufd(xmm1, xmm0, order)?;
        a.vpaddd(xmm0, xmm0, xmm1)?;
    }
    a.vmovd(eax, xmm0)?;
    a.vzeroupper()?;
    a.jmp(finish)?;

    a.set_label(&mut scalar)?;
    a.test(r8, r8)?;
    a.je(finish)?;
    if matches!(term, Term::Positive | Term::Negative) {
        a.xor(r10d, r10d)?;
    }
    // r8 is now the exact remainder in 1..=7. Unroll these guarded
    // scalar loads to remove a backward branch on very short slices.
    for k in 0..7 {
        let src = dword_ptr(base + r9 * 4 + 4 * k);
        match term {
            Term::Read => a.add(eax, src)?,
            Term::Pair(op, other) => {
                a.add(eax, src)?;
                let rhs = dword_ptr(other + r9 * 4 + 4 * k);
                if op == Op::Add {
                    a.add(eax, rhs)?;
                } else {
                    a.sub(eax, rhs)?;
                }
            }
            Term::Product(other) => {
                a.mov(r11d, src)?;
                if base == other {
                    a.imul_2(r11d, r11d)?;
                } else {
                    a.imul_2(r11d, dword_ptr(other + r9 * 4 + 4 * k))?;
                }
                a.add(eax, r11d)?;
            }
            Term::Positive | Term::Negative => {
                a.mov(r11d, src)?;
                a.test(r11d, r11d)?;
                if matches!(term, Term::Positive) {
                    a.cmovs(r11d, r10d)?;
                } else {
                    a.cmovns(r11d, r10d)?;
                }
                a.add(eax, r11d)?;
            }
        }
        if k != 6 {
            a.dec(r8d)?;
            a.je(finish)?;
        }
    }
    a.set_label(&mut finish)?;
    scale_sum(a, weight)?;
    if initial != 0 {
        a.add(eax, initial)?;
    }
    a.ret()?;
    if guard {
        a.set_label(&mut trap)?;
        a.ud2()?;
    }
    if let Term::Product(other) = term
        && other != base
    {
        // Normalize to the lower pointer and a nonnegative separation.
        // A dot product is commutative even if the lengths differ: both
        // descriptors were checked against the original limit first.
        let mut ordered = a.create_label();
        let mut equal = a.create_label();
        let mut two = a.create_label();
        a.set_label(&mut window)?;
        a.sub(other, base)?;
        a.je(equal)?;
        a.jns(ordered)?;
        a.add(base, other)?;
        a.neg(other)?;
        a.set_label(&mut ordered)?;
        // The tail starts at the upper cursor with a negative delta.
        a.neg(other)?;
        a.cmp(other, -64)?;
        a.je(two)?;
        window_batch(a, base, 1)?;
        a.add(other, base)?;
        a.jmp(restore)?;
        a.set_label(&mut two)?;
        window_batch(a, base, 2)?;
        a.add(other, base)?;
        a.jmp(restore)?;
        a.set_label(&mut equal)?;
        window_batch(a, base, 0)?;
        a.add(other, base)?;
        a.jmp(restore)?;
    }
    a.set_label(&mut lane_numbers)?;
    a.dd(&[0, 1, 2, 3, 4, 5, 6, 7])?;
    Ok(true)
}
