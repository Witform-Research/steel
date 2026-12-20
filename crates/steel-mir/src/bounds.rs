//! Recheck the guards produced by lowering. Optimized constant indices can
//! discharge the same obligations without a branch.
use super::*;

pub(super) fn verify_bounds(
    function: &MirFunction,
    predecessors: &[Vec<usize>],
    addresses: &HashMap<ValueId, Type>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    use BinaryOperator::{GreaterEqual, Less, LessEqual};
    use Instruction::*;
    let instructions = || function.blocks.iter().flat_map(|b| &b.instructions);
    if !instructions().any(|i| matches!(i, IndexCast { .. } | IndexAddr { .. } | SliceInit { .. }))
    {
        return;
    }
    let defs: HashMap<_, _> = instructions()
        .filter_map(|i| Some((i.result()?, i)))
        .collect();
    let constant = |v: &ValueId| match defs.get(v) {
        Some(Constant {
            value: crate::Constant::Integer(n),
            ..
        }) => Some(*n),
        _ => None,
    };
    let length_of = |base: ValueId, v: ValueId| match addresses
        .get(&base)
        .copied()
        .or_else(|| value_type(function, base))
    {
        Some(Type::Array { len, .. }) => {
            constant(&v).is_some_and(|n| usize::try_from(n) == Ok(len))
        }
        Some(Type::Slice { .. }) => matches!(defs.get(&v),Some(SliceLen{base:b,..}) if *b==base),
        _ => false,
    };
    let array_len = |base: ValueId| match addresses
        .get(&base)
        .copied()
        .or_else(|| value_type(function, base))
    {
        Some(Type::Array { len, .. }) => i64::try_from(len).ok(),
        _ => None,
    };
    // A usize remainder by a nonzero literal is strictly below that
    // literal. Reconstruct this fact independently of the folding pass.
    let bounded_remainder = |index: &ValueId, len: i64| {
        value_type(function, *index) == Some(Type::Usize)
            && matches!(defs.get(index),Some(BinaryOp{operator:BinaryOperator::Remainder,right,..})
                if constant(right).is_some_and(|n|n>0 && n<=len))
    };
    for (block_index, block) in function.blocks.iter().enumerate() {
        for inst in &block.instructions {
            if !matches!(inst, IndexAddr { .. } | IndexCast { .. } | SliceInit { .. }) {
                continue;
            }
            // Only an exclusive success edge can justify the operation.
            // A subrange has at most two successive comparisons.
            let mut guards = Vec::new();
            let mut current = block_index;
            for _ in 0..2 {
                if current == function.entry.0 as usize {
                    break;
                }
                let [pred] = predecessors[current].as_slice() else {
                    break;
                };
                let prev = &function.blocks[*pred];
                let Terminator::Branch {
                    condition,
                    then_block,
                    else_block,
                    ..
                } = &prev.terminator
                else {
                    break;
                };
                if then_block.0 as usize != current
                    || !function
                        .blocks
                        .get(else_block.0 as usize)
                        .is_some_and(|b| matches!(b.terminator, Terminator::Unreachable))
                {
                    break;
                }
                let Some(BinaryOp {
                    operator,
                    left,
                    right,
                    ..
                }) = defs.get(condition)
                else {
                    break;
                };
                guards.push((*operator, *left, *right));
                current = *pred;
            }
            let checked = match inst {
                IndexCast { index, .. } => {
                    constant(index).is_some_and(|i| i >= 0)
                        || guards.iter().any(|&(op, l, r)| {
                            op == GreaterEqual && l == *index && constant(&r) == Some(0)
                        })
                }
                IndexAddr { base, index, .. } => {
                    array_len(*base).is_some_and(|len| bounded_remainder(index, len))
                        || constant(index)
                            .zip(array_len(*base))
                            .is_some_and(|(i, n)| 0 <= i && i < n)
                        || guards
                            .iter()
                            .any(|&(op, l, r)| op == Less && l == *index && length_of(*base, r))
                }
                SliceInit {
                    base, start, end, ..
                } => {
                    let ordered = constant(start)
                        .zip(constant(end))
                        .is_some_and(|(a, b)| 0 <= a && a <= b)
                        || guards.contains(&(LessEqual, *start, *end));
                    let within = length_of(*base, *end)
                        || constant(end)
                            .zip(array_len(*base))
                            .is_some_and(|(b, n)| 0 <= b && b <= n)
                        || guards
                            .iter()
                            .any(|&(op, l, r)| op == LessEqual && l == *end && length_of(*base, r));
                    ordered && within
                }
                _ => true,
            };
            if !checked {
                diagnostics.push(Diagnostic::error(
                    "E3128",
                    "missing bounds proof for index or slice",
                    inst.span(),
                ));
            }
        }
    }
}
