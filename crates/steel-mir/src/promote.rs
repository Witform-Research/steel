//! Promote private scalars to SSA. A load before the first store in a block
//! requires an incoming value, propagated backwards until a store is reached.
//! The resulting block arguments also handle loops and multiple backedges.
use super::*;

pub(super) fn promote_scalars(function: &mut MirFunction) {
    let mut candidates = Vec::new();
    let mut escapes = HashSet::new();
    let mut predecessors = vec![Vec::new(); function.blocks.len()];
    let mut cost = function.blocks.len();
    for (i, block) in function.blocks.iter().enumerate() {
        cost += block.instructions.len();
        for target in terminator_targets(&block.terminator) {
            let Some(preds) = predecessors.get_mut(target.0 as usize) else {
                return;
            };
            preds.push(i);
        }
        escapes.extend(terminator_uses(&block.terminator));
        for inst in &block.instructions {
            match inst {
                Instruction::StackSlot { dst, ty, .. }
                    if matches!(
                        ty,
                        Type::Bool | Type::I32 | Type::I64 | Type::F64 | Type::Usize | Type::U8
                    ) =>
                {
                    candidates.push((*dst, *ty))
                }
                Instruction::Load { .. } => {}
                Instruction::Store { value, .. } => {
                    escapes.insert(*value);
                }
                _ => escapes.extend(inst.uses()),
            }
        }
    }

    // Keep optimization time and extra Wasm locals bounded on very large CFGs.
    let mut remaining_args = 8192;
    let mut remaining_work = 2_000_000usize;
    for (slot, ty) in candidates {
        if escapes.contains(&slot) {
            continue;
        }
        let Some(left) = remaining_work.checked_sub(cost) else {
            break;
        };
        remaining_work = left;
        let mut live = vec![false; function.blocks.len()];
        let mut written = vec![false; function.blocks.len()];
        let mut queue = Vec::new();
        for (i, block) in function.blocks.iter().enumerate() {
            for inst in &block.instructions {
                match inst {
                    Instruction::Store { ptr, .. } if *ptr == slot => written[i] = true,
                    Instruction::Load { ptr, .. } if *ptr == slot && !written[i] && !live[i] => {
                        live[i] = true;
                        queue.push(i);
                    }
                    _ => {}
                }
            }
        }
        while let Some(i) = queue.pop() {
            for &pred in &predecessors[i] {
                if !written[pred] && !live[pred] {
                    live[pred] = true;
                    queue.push(pred);
                }
            }
        }
        let count = live.iter().filter(|&&v| v).count();
        if count > remaining_args
            || live.get(function.entry.0 as usize).copied().unwrap_or(true)
            || function.values.len().saturating_add(count) > u32::MAX as usize
        {
            continue;
        }
        remaining_args -= count;

        for (i, block) in function.blocks.iter_mut().enumerate() {
            let mut current = None;
            if live[i] {
                let param = ValueId(function.values.len() as u32);
                function.values.push(ty);
                block.parameters.push(param);
                current = Some(param);
            }
            block.instructions.retain_mut(|inst| match *inst {
                Instruction::StackSlot { dst, .. } if dst == slot => false,
                Instruction::Store { ptr, value, .. } if ptr == slot => {
                    current = Some(value);
                    false
                }
                Instruction::Load { ptr, dst, span } if ptr == slot => {
                    if let Some(source) = current {
                        *inst = Instruction::Assign { dst, source, span };
                    }
                    true
                }
                _ => true,
            });
            if let Some(value) = current {
                let pass = |target: BlockId, args: &mut Vec<ValueId>| {
                    if live[target.0 as usize] {
                        args.push(value);
                    }
                };
                match &mut block.terminator {
                    Terminator::Goto { target, arguments } => pass(*target, arguments),
                    Terminator::Branch {
                        then_block,
                        then_arguments,
                        else_block,
                        else_arguments,
                        ..
                    } => {
                        pass(*then_block, then_arguments);
                        pass(*else_block, else_arguments);
                    }
                    _ => {}
                }
            }
        }
    }
}
