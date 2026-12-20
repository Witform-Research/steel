//! Summarize a counted loop whose only effect is a wrapping integer reduction.
//!
//! For 0 <= i < min(n, p), the residue i occurs 1 + (n - 1 - i) / p times.
//! The subtraction is safe even at usize::MAX and n == 0 executes no body.
//! Multiplying a term by this count in the accumulator's width is equivalent
//! to repeated addition (or subtraction) modulo 2^width.
use super::*;
mod affine;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fact {
    // Independent of the loop state, or periodic with the inferred common period.
    Repeat,
    Counter,
    Acc,
    Scaled(i64),
    NextCounter,
    NextAcc,
}

#[derive(Clone, Copy)]
struct Update {
    block: usize,
    position: usize,
    term: ValueId,
    multiplier: Option<i64>,
    ty: Type,
}

struct Plan {
    header: usize,
    latch: usize,
    initial: ValueId,
    counter_pos: usize,
    counter: ValueId,
    limit: ValueId,
    period: i64,
    update: Update,
    span: Span,
}

fn common_period(a: i64, b: i64) -> Option<i64> {
    if b <= 0 {
        return None;
    }
    let (mut x, mut y) = (a, b);
    while y != 0 {
        (x, y) = (y, x % y);
    }
    (a / x).checked_mul(b).filter(|&p| p <= 65536)
}

pub(super) fn summarize(f: &mut MirFunction) {
    if !f
        .blocks
        .iter()
        .any(|b| b.parameters.len() == 2 && matches!(b.terminator, Terminator::Branch { .. }))
    {
        return;
    }
    let mut preds = vec![Vec::new(); f.blocks.len()];
    let mut constants = HashMap::new();
    let mut cost = f.blocks.len();
    for (b, bb) in f.blocks.iter().enumerate() {
        for dst in terminator_targets(&bb.terminator) {
            let Some(incoming) = preds.get_mut(dst.0 as usize) else {
                return;
            };
            incoming.push(b);
        }
        cost += bb.instructions.len();
        for ins in &bb.instructions {
            if let Instruction::Constant {
                dst,
                value: Constant::Integer(n),
                ..
            } = ins
            {
                constants.insert(*dst, *n);
            }
        }
    }
    // Bound the total cost of checking for escaping uses.
    let mut budget = 4_000_000usize;
    for h in 0..f.blocks.len() {
        if preds[h].len() != 2
            || f.blocks[h].parameters.len() != 2
            || !matches!(f.blocks[h].terminator, Terminator::Branch { .. })
        {
            continue;
        }
        let Some(rest) = budget.checked_sub(cost) else {
            break;
        };
        budget = rest;
        if let Some(plan) = analyze(f, h, &preds, &constants) {
            if let Some(a) = plan.update.multiplier {
                affine::apply(f, plan, a);
            } else {
                apply(f, plan);
            }
        }
    }
}

fn forward(facts: &mut HashMap<ValueId, Fact>, params: &[ValueId], args: &[ValueId]) -> Option<()> {
    if params.len() != args.len() {
        return None;
    }
    for (&param, &arg) in params.iter().zip(args) {
        let fact = facts.get(&arg).copied().unwrap_or(Fact::Repeat);
        facts.insert(param, fact);
    }
    Some(())
}

fn analyze(
    f: &MirFunction,
    h: usize,
    preds: &[Vec<usize>],
    constants: &HashMap<ValueId, i64>,
) -> Option<Plan> {
    use BinaryOperator::{Add, Less, Remainder, Subtract};
    use Fact::*;
    use Instruction::*;
    let head = f.blocks.get(h)?;
    let Terminator::Branch {
        condition,
        then_block,
        then_arguments,
        else_block,
        else_arguments,
    } = &head.terminator
    else {
        return None;
    };
    let (test, setup) = head.instructions.split_last()?;
    let BinaryOp {
        dst,
        operator: Less,
        left,
        right: limit,
        span,
    } = *test
    else {
        return None;
    };
    if *condition != dst {
        return None;
    }
    let mut root = left;
    for ins in setup.iter().rev() {
        match ins {
            Assign { dst, source, .. } if *dst == root => root = *source,
            Constant { .. } => {}
            _ => return None,
        }
    }
    let pos = head.parameters.iter().position(|&p| p == root)?;
    let acc = head.parameters[1 - pos];
    let counter_ty = value_type(f, root)?;
    let ty = value_type(f, acc)?;
    if !is_integer_type(ty)
        || !matches!(counter_ty, Type::Usize | Type::I32 | Type::I64)
        || (counter_ty != Type::Usize && counter_ty != ty)
        || [root, acc, left].contains(&limit)
    {
        return None;
    }
    let mut facts = HashMap::from([(root, Counter), (acc, Acc)]);
    // Header copies are allowed only for the induction test.
    for ins in setup {
        if let Assign { dst, .. } = ins {
            if *dst == limit {
                return None;
            }
            facts.insert(*dst, Counter);
        }
    }
    if else_arguments
        .iter()
        .any(|v| facts.get(v) == Some(&Counter))
    {
        return None;
    }
    forward(
        &mut facts,
        &f.blocks.get(then_block.0 as usize)?.parameters,
        then_arguments,
    )?;
    let mut region = vec![h];
    let mut b = then_block.0 as usize;
    let mut period = 1;
    let mut update = None;
    loop {
        if region.len() > 32 || region.contains(&b) || preds.get(b)?.as_slice() != [*region.last()?]
        {
            return None;
        }
        region.push(b);
        let block = f.blocks.get(b)?;
        for (position, ins) in block.instructions.iter().enumerate() {
            let fact = |id: &ValueId| facts.get(id).copied().unwrap_or(Repeat);
            let result = match ins {
                Constant { .. } => Repeat,
                Assign { source, .. } => fact(source),
                BinaryOp {
                    operator,
                    left,
                    right,
                    ..
                } => match (operator, fact(left), fact(right)) {
                    (Remainder, Counter, Repeat) => {
                        period = common_period(period, *constants.get(right)?)?;
                        Repeat
                    }
                    (Add, Counter, Repeat) if constants.get(right) == Some(&1) => NextCounter,
                    (BinaryOperator::Multiply, Acc, Repeat) if ty != Type::Usize => {
                        Scaled(*constants.get(right)?)
                    }
                    (BinaryOperator::Multiply, Repeat, Acc) if ty != Type::Usize => {
                        Scaled(*constants.get(left)?)
                    }
                    (Add | Subtract, kind @ (Acc | Scaled(_)), Repeat) if update.is_none() => {
                        let multiplier = if let Scaled(n) = kind { Some(n) } else { None };
                        update = Some(Update {
                            block: b,
                            position,
                            term: *right,
                            ty,
                            multiplier,
                        });
                        NextAcc
                    }
                    (Add, Repeat, kind @ (Acc | Scaled(_))) if update.is_none() => {
                        let multiplier = if let Scaled(n) = kind { Some(n) } else { None };
                        update = Some(Update {
                            block: b,
                            position,
                            term: *left,
                            ty,
                            multiplier,
                        });
                        NextAcc
                    }
                    (_, Repeat, Repeat) => Repeat,
                    _ => return None,
                },
                // All operands must repeat. Calls, stores and allocating instructions
                // invalidate the proof, including calls whose result is ignored.
                UnaryOp { .. }
                | Load { .. }
                | FieldAddr { .. }
                | IndexAddr { .. }
                | SliceLen { .. }
                    if ins.uses().iter().all(|id| fact(id) == Repeat) =>
                {
                    Repeat
                }
                _ => return None,
            };
            facts.insert(ins.result()?, result);
        }
        let Terminator::Goto { target, arguments } = &block.terminator else {
            return None;
        };
        if target.0 as usize == h {
            if facts.get(arguments.get(pos)?) != Some(&NextCounter)
                || facts.get(arguments.get(1 - pos)?) != Some(&NextAcc)
            {
                return None;
            }
            break;
        }
        b = target.0 as usize;
        forward(&mut facts, &f.blocks.get(b)?.parameters, arguments)?;
    }
    let update = update?;
    if region.contains(&(else_block.0 as usize)) {
        return None;
    }
    let pre = *preds[h].iter().find(|&&v| v != b)?;
    if region.contains(&pre) {
        return None;
    }
    let Terminator::Goto { arguments, .. } = &f.blocks.get(pre)?.terminator else {
        return None;
    };
    if constants.get(arguments.get(pos)?) != Some(&0) {
        return None;
    }

    // The shortened counter and intermediate values must not be observable
    // on exit. Only the final accumulator and invariant values may escape.
    for (index, block) in f.blocks.iter().enumerate() {
        if region.contains(&index) {
            continue;
        }
        if block
            .instructions
            .iter()
            .flat_map(Instruction::uses)
            .chain(terminator_uses(&block.terminator))
            .any(|v| v != acc && facts.contains_key(&v))
        {
            return None;
        }
    }
    Some(Plan {
        header: h,
        latch: b,
        initial: *arguments.get(1 - pos)?,
        counter_pos: pos,
        counter: root,
        limit,
        period,
        update,
        span,
    })
}

fn apply(f: &mut MirFunction, plan: Plan) {
    let Plan {
        header,
        counter,
        limit,
        period,
        update,
        span,
        ..
    } = plan;
    let Some(counter_ty) = value_type(f, counter) else {
        return;
    };
    if f.values.len() > u32::MAX as usize - 12 {
        return;
    }
    let mut fresh = |ty| {
        let id = ValueId(f.values.len() as u32);
        f.values.push(ty);
        id
    };
    let head = &mut f.blocks[header];
    let Terminator::Branch { condition, .. } = &mut head.terminator else {
        return;
    };
    let p = fresh(counter_ty);
    let one = fresh(counter_ty);
    for (dst, n) in [(p, period), (one, 1)] {
        head.instructions.push(Instruction::Constant {
            dst,
            value: Constant::Integer(n),
            span,
        });
    }
    let bin = |dst, operator, left, right| Instruction::BinaryOp {
        dst,
        operator,
        left,
        right,
        span,
    };
    let first_cycle = fresh(Type::Bool);
    let both = fresh(Type::Bool);
    head.instructions
        .push(bin(first_cycle, BinaryOperator::Less, counter, p));
    head.instructions
        .push(bin(both, BinaryOperator::And, *condition, first_cycle));
    *condition = both;

    let mut scale = Vec::new();
    let mut count = limit;
    if period > 1 {
        let last = fresh(counter_ty);
        let diff = fresh(counter_ty);
        let extra = fresh(counter_ty);
        count = fresh(counter_ty);
        scale.push(bin(last, BinaryOperator::Subtract, limit, one));
        scale.push(bin(diff, BinaryOperator::Subtract, last, counter));
        scale.push(bin(extra, BinaryOperator::Divide, diff, p));
        scale.push(bin(count, BinaryOperator::Add, extra, one));
    }
    if update.ty != counter_ty {
        let dst = fresh(update.ty);
        scale.push(Instruction::CountCast { dst, count, span });
        count = dst;
    }
    let weighted = fresh(update.ty);
    scale.push(bin(weighted, BinaryOperator::Multiply, update.term, count));
    let instructions = &mut f.blocks[update.block].instructions;
    if let Instruction::BinaryOp { left, right, .. } = &mut instructions[update.position] {
        if *left == update.term {
            *left = weighted;
        } else {
            *right = weighted;
        }
    }
    instructions.splice(update.position..update.position, scale);
}
