//! Register-only lowering for small periodic polynomials. The coefficients
//! are the same as in the Cranelift path. Tables are local RIP-relative data
//! after the return, never indexed with an unbounded argument.
use super::super::{emit::digit_table, prefix::Prefixes};
use super::*;

// For d not a power of two, let k = 64 + floor(log2 d). Rounding 2^k/d
// up costs less than 1/d in the quotient for every u64 numerator whenever
// (magic*d - 2^k) <= 2^(k-64). Otherwise leave division to Cranelift.
fn reciprocal(d: usize) -> Option<(u64, u32)> {
    let shift = d.checked_ilog2()?;
    let scale = 1u128.checked_shl(64 + shift)?;
    let divisor = d as u128;
    let magic = scale.div_ceil(divisor);
    if magic * divisor - scale > (1u128 << shift) {
        return None;
    }
    Some((magic.try_into().ok()?, shift))
}

pub(super) fn emit(
    a: &mut CodeAssembler,
    plan: &Plan,
    term: Id,
    subtract: bool,
    multiplier: i32,
) -> Encoded<bool> {
    let Some(Limit::Arg(index)) = plan.limit else {
        return Ok(false);
    };
    let Some(&n) = INPUT.get(index) else {
        return Ok(false);
    };
    let Some(Node::Const(initial)) = plan.initial.and_then(|i| plan.nodes.get(i)) else {
        return Ok(false);
    };
    let Some(p) = Prefixes::build(plan, term, subtract, multiplier) else {
        return Ok(false);
    };
    let Some(arg) = p.arg.filter(|&i| i < INPUT.len()) else {
        return Ok(false);
    };
    let x = INT[arg];
    if x == INT[index] {
        return Ok(false);
    }
    let period = p.rows.len();
    if let Some(hot) = plan.hot_len {
        let mut general = a.create_label();
        a.cmp(n, hot)?;
        a.jne(general)?;
        let [c, b, d] = specialize(&p, *initial, multiplier, hot as usize);
        if d != 0 {
            a.imul_3(eax, x, d)?;
            if b != 0 {
                a.add(eax, b)?;
            }
            a.imul_2(eax, x)?;
        } else if b != 0 {
            a.imul_3(eax, x, b)?;
        } else {
            a.xor(eax, eax)?;
        }
        if c != 0 {
            a.add(eax, c)?;
        }
        a.ret()?;
        a.set_label(&mut general)?;
    }
    if multiplier != 1 {
        if !period.is_power_of_two() || p.rows.iter().chain([&p.full]).any(|v| v[2] != 0) {
            return Ok(false);
        }
        affine(a, &p, n, x, *initial, multiplier)?;
        return Ok(true);
    }
    if period.is_power_of_two() && linear(a, &p, index, x, *initial)? {
        return Ok(true);
    }

    let [constant, linear, leading] = p.full;
    let split = matches!(leading.unsigned_abs(), 1 | 2 | 4 | 8);
    // Only relocate an input if MUL would clobber it.
    let input = if x == edx {
        a.mov(r9d, x)?;
        r9d
    } else {
        x
    };
    let mut partial = a.create_label();
    a.mov(r8, n)?;
    if period.is_power_of_two() {
        a.mov(rdx, n)?;
        a.shr(rdx, period.trailing_zeros())?;
        a.and(r8d, period as i32 - 1)?;
    } else {
        let Some((magic, shift)) = reciprocal(period) else {
            return Ok(false);
        };
        // A partial first period uses row n with quotient zero. Compare
        // the entire usize before using n directly as a table index.
        // With separate polynomials the entire q*P(x) term vanishes.
        // Otherwise just supply a zero quotient for Horner evaluation.
        let zero = if split { r10d } else { edx };
        a.xor(zero, zero)?;
        a.cmp(r8, period as i32)?;
        a.jb(partial)?;
        a.mov(rax, magic)?;
        a.mul(r8)?;
        a.shr(rdx, shift)?;
        if (period + 1).is_power_of_two() {
            // n = q*(2^k-1)+r implies n+q = q*2^k+r. The low k bits
            // hold the exact remainder even when the addition wraps.
            a.add(r8d, edx)?;
            a.and(r8d, period as i32)?;
        } else {
            // The exact remainder is smaller than 16 and fits in the low word.
            // Keep the integer multiplier available for Horner evaluation.
            // A product of two LEA scales also shortens the path to the load.
            let scales = [2, 3, 5, 9];
            if let Some((left, right)) = scales.into_iter().find_map(|l| {
                scales
                    .into_iter()
                    .find(|&r| l * r == period)
                    .map(|r| (l, r))
            }) {
                a.lea(eax, ptr(rdx + rdx * (left as i32 - 1)))?;
                a.lea(eax, ptr(rax + rax * (right as i32 - 1)))?;
            } else if scales.contains(&period) {
                a.lea(eax, ptr(rdx + rdx * (period as i32 - 1)))?;
            } else {
                a.imul_3(eax, edx, period as i32)?;
            }
            a.sub(r8d, eax)?;
        }
    }
    let mut rows = a.create_label();
    // Small signed coefficients fit four to a word. For larger
    // coefficients, use dense columns when evaluating a separate prefix.
    let width = if p.rows.iter().flatten().all(|&c| i8::try_from(c).is_ok()) {
        1
    } else if p.rows.iter().flatten().all(|&c| i16::try_from(c).is_ok()) {
        2
    } else {
        4
    };
    let columns = split && width > 1;
    // Horner evaluation using the low word of the quotient. The original
    // length has been consumed and a spare volatile register is available.
    let tmp = if input == r9d { ecx } else { r9d };
    let load = |a: &mut CodeAssembler, reg: AsmRegister32, k: usize| match width {
        1 => a.movsx(reg, byte_ptr(r11 + r8 * 4 + k as i32)),
        2 => a.movsx(reg, word_ptr(r11 + r8 * 8 + 2 * k as i32)),
        _ => a.mov(reg, dword_ptr(r11 + r8 + 4 * k as i32)),
    };
    // q*P(x) + prefix[r](x). When the leading coefficient is a
    // signed LEA scale, evaluating P separately costs one multiply
    // before scaling by q. The prefix no longer depends on q*P.
    if split {
        let negative = leading < 0;
        let signed = |v: i32| if negative { v.wrapping_neg() } else { v };
        let wide = if x == edx { r9 } else { INPUT[arg] };
        let scale = signed(leading);
        if scale == 2 {
            a.lea(r10d, ptr(wide + wide + signed(linear)))?;
        } else {
            a.lea(r10d, ptr(wide * scale + signed(linear)))?;
        }
        a.imul_2(r10d, input)?;
        if constant != 0 {
            a.add(r10d, signed(constant))?;
        }
        a.imul_2(r10d, edx)?;
    }
    a.set_label(&mut partial)?;
    if !columns && width == 4 {
        a.shl(r8, 4)?;
    }
    a.lea(r11, ptr(rows))?;
    if split {
        if columns {
            // Dense columns allow the prefix coefficients to feed IMUL
            // and ADD directly, without separate sign-extending loads.
            let field = |k: i32| dword_ptr(r11 + r8 * 4 + 4 * period as i32 * k);
            a.mov(eax, input)?;
            a.imul_2(eax, field(2))?;
            a.add(eax, field(1))?;
            a.imul_2(eax, input)?;
            a.mov(tmp, field(0))?;
        } else {
            load(a, eax, 2)?;
            a.imul_2(eax, input)?;
            load(a, tmp, 1)?;
            a.add(eax, tmp)?;
            a.imul_2(eax, input)?;
            load(a, tmp, 0)?;
        }
        if leading < 0 {
            a.sub(tmp, r10d)?;
        } else {
            a.add(tmp, r10d)?;
        }
        a.add(eax, tmp)?;
    } else {
        let mut first = true;
        for k in (0..=2).rev() {
            if first && p.full[k] == 0 && p.rows.iter().all(|r| r[k] == 0) {
                continue;
            }
            let out = if first { eax } else { r10d };
            if !first {
                a.imul_2(eax, input)?;
            }
            match p.full[k] {
                0 => load(a, out, k)?,
                1 => {
                    load(a, out, k)?;
                    a.add(out, edx)?;
                }
                -1 => {
                    load(a, out, k)?;
                    a.sub(out, edx)?;
                }
                -2 => {
                    a.lea(tmp, ptr(rdx + rdx))?;
                    load(a, out, k)?;
                    a.sub(out, tmp)?;
                }
                coefficient => {
                    a.imul_3(out, edx, coefficient)?;
                    load(a, tmp, k)?;
                    a.add(out, tmp)?;
                }
            }
            if !first {
                a.add(eax, r10d)?;
            }
            first = false;
        }
        if first {
            a.xor(eax, eax)?;
        }
    }
    if *initial != 0 {
        a.add(eax, *initial)?;
    }
    a.ret()?;
    a.set_label(&mut rows)?;
    if columns {
        for k in 0..3 {
            let data: Vec<u8> = p.rows.iter().flat_map(|row| row[k].to_le_bytes()).collect();
            a.db(&data)?;
        }
        return Ok(true);
    }
    let mut table = Vec::with_capacity(period * 4 * width);
    for &[c, b, x] in &p.rows {
        for field in [c, b, x, 0] {
            table.extend_from_slice(&field.to_le_bytes()[..width]);
        }
    }
    a.db(&table)?;
    Ok(true)
}

// Compose (state -> m * state + polynomial) by squaring. Only the
// observed count is constant. The input remains a runtime variable.
fn specialize(p: &Prefixes, initial: i32, multiplier: i32, n: usize) -> [i32; 3] {
    let period = p.rows.len();
    let mut q = n / period;
    let r = n % period;
    let apply = |m: i32, x: [i32; 3], y: [i32; 3]| {
        std::array::from_fn(|i| m.wrapping_mul(x[i]).wrapping_add(y[i]))
    };
    let mut state = [initial, 0, 0];
    let mut m = multiplier.wrapping_pow(period as u32);
    let mut offset = p.full;
    while q != 0 {
        if q & 1 != 0 {
            state = apply(m, state, offset);
        }
        offset = apply(m, offset, offset);
        m = m.wrapping_mul(m);
        q >>= 1;
    }
    apply(multiplier.wrapping_pow(r as u32), state, p.rows[r])
}

// If each term contributes the same multiple of the input and at most
// one residue has a nonzero constant correction, no table is needed.
fn linear(
    a: &mut CodeAssembler,
    p: &Prefixes,
    index: usize,
    x: AsmRegister32,
    initial: i32,
) -> Encoded<bool> {
    let coefficient = p.rows[1][1];
    if !p
        .rows
        .iter()
        .chain([&p.full])
        .enumerate()
        .all(|(i, v)| v[1] == coefficient.wrapping_mul(i as i32) && v[2] == 0)
    {
        return Ok(false);
    }
    // If the constant part follows floor(n / 2^shift), with an optional
    // unit correction after a residue threshold, fold the quotient and
    // prefix into a single shift. Prove it for every residue and one period.
    let period = p.rows.len();
    if let Ok(full) = usize::try_from(p.full[0])
        && full.is_power_of_two()
        && full <= period
    {
        let shift = (period / full).trailing_zeros();
        let cut = p
            .rows
            .iter()
            .enumerate()
            .position(|(i, v)| v[0] != (i >> shift) as i32)
            .unwrap_or(period);
        if p.rows
            .iter()
            .enumerate()
            .skip(cut)
            .all(|(i, v)| v[0] == ((i >> shift) as i32) - 1)
        {
            let n = INT[index];
            // Bias the dividend before shifting. For shift <= 4, a
            // wrap in u64 changes the quotient by a multiple of 2^32.
            // The carry from CMP then adds back the one before the cut.
            let bias = initial.wrapping_sub(i32::from(cut != period));
            let displacement = i64::from(bias) << shift;
            let folded = i32::try_from(displacement).ok();
            match folded {
                Some(d) if d != 0 => a.lea(rax, ptr(INPUT[index] + d))?,
                _ => a.mov(rax, INPUT[index])?,
            }
            a.imul_2(x, n)?;
            if coefficient != 1 {
                a.imul_3(x, x, coefficient)?;
            }
            if shift != 0 {
                a.shr(rax, shift)?;
            }
            if cut != period {
                a.and(n, period as i32 - 1)?;
                a.cmp(n, cut as i32)?;
                a.adc(eax, x)?;
            } else {
                a.add(eax, x)?;
            }
            if folded.is_none() {
                a.add(eax, bias)?;
            }
            a.ret()?;
            return Ok(true);
        }
    }
    let mut corrections = p.rows.iter().enumerate().filter(|(_, v)| v[0] != 0);
    let first = corrections.next();
    if corrections.next().is_some() {
        return Ok(false);
    }
    let n = INT[index];
    a.mov(r8, INPUT[index])?;
    a.imul_2(x, n)?;
    if coefficient != 1 {
        a.imul_3(x, x, coefficient)?;
    }
    a.xor(eax, eax)?;
    if let Some((i, v)) = first {
        a.and(n, p.rows.len() as i32 - 1)?;
        a.cmp(n, i as i32)?;
        a.sete(al)?;
        if v[0] != 1 {
            a.imul_3(eax, eax, v[0])?;
        }
    }
    if p.full[0] != 0 {
        a.shr(r8, p.rows.len().trailing_zeros())?;
        match p.full[0] {
            scale @ (1 | 2 | 4 | 8) => a.lea(eax, ptr(rax + r8 * scale))?,
            c => {
                a.imul_3(r8d, r8d, c)?;
                a.add(eax, r8d)?;
            }
        }
    }
    a.add(eax, x)?;
    if initial != 0 {
        a.add(eax, initial)?;
    }
    a.ret()?;
    Ok(true)
}

// For F(s) = factor*s + offset, F^q(initial) = initial + S(q)*delta,
// where delta = F(initial)-initial and S(q) = 1 + ... + factor^(q-1).
// EAX accumulates S(q) from the digit table, R10D holds delta. This
// avoids one multiply per digit and works even when factor-1 is even.
fn affine(
    a: &mut CodeAssembler,
    p: &Prefixes,
    n: AsmRegister64,
    x: AsmRegister32,
    initial: i32,
    multiplier: i32,
) -> Encoded<()> {
    let period = p.rows.len();
    const BITS: u32 = 5;
    const ROW: usize = 8 << BITS;
    let factor = multiplier.wrapping_pow(period as u32);
    let windows = digit_table::<BITS>(factor);
    let mut data = a.create_label();
    let mut finish = a.create_label();
    a.mov(r9d, x)?;
    a.mov(r8, n)?;
    a.mov(rcx, n)?;
    a.and(r8d, period as i32 - 1)?;
    a.shl(r8, 4)?;
    a.lea(r11, ptr(data))?;
    a.imul_3(r10d, r9d, p.full[1])?;
    let correction = p.full[0].wrapping_add(initial.wrapping_mul(factor.wrapping_sub(1)));
    if correction != 0 {
        a.add(r10d, correction)?;
    }
    a.xor(eax, eax)?;
    for j in 0..windows.len() / ROW {
        a.shr(
            rcx,
            if j == 0 {
                period.trailing_zeros()
            } else {
                BITS
            },
        )?;
        a.je(finish)?;
        a.mov(edx, ecx)?;
        a.and(edx, (1i32 << BITS) - 1)?;
        let offset = (ROW * j) as i32;
        let delta = dword_ptr(r11 + rdx * 8 + offset + 4);
        if j == 0 {
            a.mov(eax, delta)?;
        } else {
            a.imul_2(eax, dword_ptr(r11 + rdx * 8 + offset))?;
            a.add(eax, delta)?;
        }
    }
    a.set_label(&mut finish)?;
    a.imul_2(eax, r10d)?;
    if initial != 0 {
        a.add(eax, initial)?;
    }
    let start = windows.len() as i32;
    let mut partial = a.create_label();
    a.test(r8d, r8d)?;
    a.jne(partial)?;
    a.ret()?;
    a.set_label(&mut partial)?;
    a.imul_2(eax, dword_ptr(r11 + r8 + start + 12))?;
    a.imul_2(r9d, dword_ptr(r11 + r8 + start + 4))?;
    a.add(eax, dword_ptr(r11 + r8 + start))?;
    a.add(eax, r9d)?;
    a.ret()?;
    a.set_label(&mut data)?;
    a.db(&windows)?;
    a.db(&p.table(multiplier))
}

// A comparison against a loop-invariant input chooses between +d and
// -d. LEA preserves the flags from the comparison, so each step needs
// only two candidate sums, a compare and a conditional move.
pub(super) fn stateful(a: &mut CodeAssembler, p: &Plan, root: Id) -> Encoded<bool> {
    let Some(Limit::Arg(n)) = p.limit else {
        return Ok(false);
    };
    let Some(&count) = INPUT.get(n) else {
        return Ok(false);
    };
    let Some(Node::Const(initial)) = p.initial.and_then(|i| p.nodes.get(i)) else {
        return Ok(false);
    };
    let Node::Select(c, t, f) = p.nodes[root] else {
        return Ok(false);
    };
    let Node::Binary(op, acc, bound) = p.nodes[c] else {
        return Ok(false);
    };
    let Node::Arg(index) = p.nodes[bound] else {
        return Ok(false);
    };
    if !matches!(p.nodes[acc], Node::Acc) || index >= INPUT.len() {
        return Ok(false);
    }
    let (Node::Binary(Op::Add, l, d), Node::Binary(Op::Subtract, r, other)) =
        (&p.nodes[t], &p.nodes[f])
    else {
        return Ok(false);
    };
    if *l != acc || *r != acc || d != other {
        return Ok(false);
    }
    let Node::Cycle(ref steps) = p.nodes[*d] else {
        return Ok(false);
    };
    if steps.is_empty()
        || steps.len() != p.period
        || !steps
            .iter()
            .all(|&id| id == bound || matches!(p.nodes[id], Node::Const(_)))
    {
        return Ok(false);
    }
    let update = |a: &mut CodeAssembler, id: Id| -> Encoded<bool> {
        let (plus, minus) = if let Node::Const(v) = p.nodes[id] {
            (ptr(rax + v), ptr(rax + v.wrapping_neg()))
        } else {
            (ptr(rax + r9), ptr(rax + r11))
        };
        a.lea(r10d, plus)?;
        a.cmp(eax, r9d)?;
        a.lea(eax, minus)?;
        match op {
            Op::Less => a.cmovl(eax, r10d)?,
            Op::LessEqual => a.cmovle(eax, r10d)?,
            Op::Greater => a.cmovg(eax, r10d)?,
            Op::GreaterEqual => a.cmovge(eax, r10d)?,
            Op::Equal => a.cmove(eax, r10d)?,
            Op::NotEqual => a.cmovne(eax, r10d)?,
            _ => return Ok(false),
        }
        Ok(true)
    };
    let mut body = a.create_label();
    let mut tail = a.create_label();
    let mut done = a.create_label();
    a.mov(r8, count)?;
    a.mov(r9d, INT[index])?;
    if steps.contains(&bound) {
        a.mov(r11d, r9d)?;
        a.neg(r11d)?;
    }
    if *initial == 0 {
        a.xor(eax, eax)?;
    } else {
        a.mov(eax, *initial)?;
    }
    // At a period boundary only EAX carries state. The phase and invariant
    // operands are identical at the next boundary. Comparing two periods
    // also catches alternating states, without speculating about overflow.
    let period = p.period as i32;
    if period <= 4 {
        let pair = 2 * period;
        let mut pairs = a.create_label();
        let mut residual = a.create_label();
        a.cmp(r8, pair)?;
        a.jb(residual)?;
        a.set_label(&mut pairs)?;
        a.mov(ecx, eax)?;
        for &id in steps.iter().chain(steps) {
            if !update(a, id)? {
                return Ok(false);
            }
        }
        a.sub(r8, pair)?;
        a.cmp(r8, pair)?;
        a.jb(residual)?;
        a.cmp(eax, ecx)?;
        a.jne(pairs)?;
        // The exact state repeated. Skip complete pairs only.
        if (pair as u32).is_power_of_two() {
            a.and(r8d, pair - 1)?;
        } else {
            // The only remaining divisor is six. Compute the quotient
            // with the full count before forming the small remainder.
            let Some((magic, shift)) = reciprocal(pair as usize) else {
                return Ok(false);
            };
            a.mov(rax, magic)?;
            a.mul(r8)?;
            a.shr(rdx, shift)?;
            a.imul_3(edx, edx, pair)?;
            a.sub(r8d, edx)?;
            a.mov(eax, ecx)?;
        }
        a.set_label(&mut residual)?;
    }
    a.cmp(r8, period)?;
    a.jb(tail)?;
    a.set_label(&mut body)?;
    for &id in steps {
        if !update(a, id)? {
            return Ok(false);
        }
    }
    a.sub(r8, period)?;
    if period > 4 {
        a.cmp(r8, period)?;
        a.jae(body)?;
    }
    a.set_label(&mut tail)?;
    for (i, &id) in steps.iter().take(p.period - 1).enumerate() {
        a.cmp(r8, i as i32)?;
        a.je(done)?;
        if !update(a, id)? {
            return Ok(false);
        }
    }
    a.set_label(&mut done)?;
    a.ret()?;
    Ok(true)
}

#[test]
fn reciprocal_is_exact_at_quotient_boundaries() {
    for d in 2..=16 {
        let Some((magic, shift)) = reciprocal(d) else {
            continue;
        };
        for q in [0, 1, 12345, u32::MAX as u64, u64::MAX / d as u64] {
            for delta in -1..=1 {
                let n = q.wrapping_mul(d as u64).wrapping_add_signed(delta);
                let quotient = ((n as u128 * magic as u128) >> (64 + shift)) as u64;
                assert_eq!(quotient, n / d as u64);
                if (d + 1).is_power_of_two() {
                    let remainder = (n as u32).wrapping_add(quotient as u32) & d as u32;
                    assert_eq!(u64::from(remainder), n % d as u64);
                }
            }
        }
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn guarded_coefficients_preserve_partial_periods_and_overflow() {
        for multiplier in [1i32, 0, 3, -7, i32::MAX] {
            let mut full = [0i32; 3];
            let mut rows = vec![];
            let terms = [[1, 2, 3], [i32::MAX, -2, 8], [9, 0, -77]];
            for term in terms {
                rows.push(full);
                full =
                    std::array::from_fn(|i| full[i].wrapping_mul(multiplier).wrapping_add(term[i]));
            }
            let p = Prefixes {
                arg: Some(0),
                full,
                rows,
            };
            let mut expected = [-15, 0, 0];
            for n in 0..=1024 {
                assert_eq!(specialize(&p, -15, multiplier, n), expected);
                expected = std::array::from_fn(|i| {
                    expected[i]
                        .wrapping_mul(multiplier)
                        .wrapping_add(terms[n % 3][i])
                });
            }
        }
    }
}
