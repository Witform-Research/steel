//! Small pure scalar calls on verified SSA. Each round only substitutes
//! call-free functions, so neither direct nor mutual recursion expands.
use super::*;

const ROUNDS: usize = 4;
const PER_CALLER: usize = 96;
const PER_PROGRAM: usize = 16_384;

fn scalar(ty: Type) -> bool {
    matches!(
        ty,
        Type::I32 | Type::I64 | Type::U8 | Type::Usize | Type::Bool
    )
}

fn cost(f: &MirFunction) -> Option<usize> {
    if f.intrinsic.is_some()
        || f.entry != BlockId(0)
        || !scalar(f.return_type)
        || f.blocks.len() > 6
        || f.values.len() > 64
        || f.parameters.len() > 6
    {
        return None;
    }
    let mut size = 0;
    for b in &f.blocks {
        // Forward edges give a bounded, acyclic callee. Map the entry
        // directly to the call site, never to a loop back edge.
        if matches!(
            b.terminator,
            Terminator::Unreachable | Terminator::Return(None)
        ) || terminator_targets(&b.terminator)
            .iter()
            .any(|t| t.0 <= b.id.0)
        {
            return None;
        }
        size += 1 + b.instructions.len() + b.parameters.len();
        if size > 24 {
            return None;
        }
        for inst in &b.instructions {
            match inst {
                Instruction::Constant { .. }
                | Instruction::Assign { .. }
                | Instruction::UnaryOp { .. } => {}
                Instruction::BinaryOp { operator, .. }
                    if !matches!(operator, BinaryOperator::Divide | BinaryOperator::Remainder) => {}
                _ => return None,
            }
        }
        if !b
            .parameters
            .iter()
            .copied()
            .chain(b.instructions.iter().filter_map(Instruction::result))
            .all(|v| value_type(f, v).is_some_and(scalar))
        {
            return None;
        }
    }
    Some(size)
}

fn call_target(inst: &Instruction) -> Option<DefId> {
    match inst {
        Instruction::Call {
            dst: Some(_),
            callee,
            ..
        } => Some(*callee),
        _ => None,
    }
}

fn guarded(inst: &Instruction) -> bool {
    matches!(
        inst,
        Instruction::IndexAddr { .. }
            | Instruction::IndexCast { .. }
            | Instruction::SliceInit { .. }
    )
}

/// Input and output both pass MIR verification. Intended for the native
/// profile only. Metered Wasm must retain its original call boundaries.
pub fn inline_small_calls(program: &mut MirProgram) -> Result<usize, Vec<Diagnostic>> {
    verify(program)?;
    let mut budget = vec![PER_CALLER; program.functions.len()];
    let mut remaining = PER_PROGRAM;
    let mut substitutions = 0;
    for _ in 0..ROUNDS {
        let requested: HashSet<_> = program
            .functions
            .iter()
            .flat_map(|f| &f.blocks)
            .flat_map(|b| &b.instructions)
            .filter_map(call_target)
            .collect();
        if requested.is_empty() {
            break;
        }
        let candidates: HashMap<_, _> = program
            .functions
            .iter()
            .filter(|f| requested.contains(&f.def_id))
            .filter_map(|f| Some((f.def_id, (cost(f)?, f.clone()))))
            .collect();
        if candidates.is_empty() {
            break;
        }
        let before = substitutions;
        for (caller, budget) in program.functions.iter_mut().zip(&mut budget) {
            if remaining == 0 {
                break;
            }
            if caller.intrinsic.is_some()
                || *budget == 0
                || caller.blocks.len() > 256
                || caller.values.len() > 4096
            {
                continue;
            }
            let previous = substitutions;
            for start in 0..caller.blocks.len() {
                let b = &caller.blocks[start];
                if !b
                    .instructions
                    .iter()
                    .filter_map(call_target)
                    .any(|callee| candidates.contains_key(&callee))
                {
                    continue;
                }
                // Keep each checked address on its original success edge. A
                // helper may consume the loaded element after the check.
                let last_access = b.instructions.iter().rposition(guarded);
                let can_split = !terminator_targets(&b.terminator).iter().any(|target| {
                    caller.blocks[target.0 as usize].terminator == Terminator::Unreachable
                });
                let mut at = start;
                let instructions = std::mem::take(&mut caller.blocks[start].instructions);
                for (index, inst) in instructions.into_iter().enumerate() {
                    if let Instruction::Call {
                        dst: Some(dst),
                        callee,
                        ref arguments,
                        span,
                    } = inst
                        && let Some((size, body)) = candidates.get(&callee)
                        && *size <= *budget
                        && *size <= remaining
                        && (body.blocks.len() == 1
                            || (can_split && last_access.is_none_or(|last| last < index)))
                    {
                        at = splice(caller, at, body, arguments, dst, span);
                        *budget -= size;
                        remaining -= size;
                        substitutions += 1;
                    } else {
                        caller.blocks[at].instructions.push(inst);
                    }
                }
            }
            if previous != substitutions
                && !caller
                    .blocks
                    .iter()
                    .flat_map(|b| &b.instructions)
                    .any(guarded)
            {
                fold_constants(caller);
                remove_unreachable_blocks(caller);
            }
        }
        if substitutions == before || remaining == 0 {
            break;
        }
    }
    if substitutions != 0 {
        verify(program)?;
    }
    Ok(substitutions)
}

// Parameters reuse evaluated arguments. Every local definition gets a
// fresh ID, including join parameters. A multi-exit helper supplies its
// result to the old destination on the newly created continuation.
fn splice(
    caller: &mut MirFunction,
    at: usize,
    body: &MirFunction,
    args: &[ValueId],
    dst: ValueId,
    span: Span,
) -> usize {
    let mut ids = vec![ValueId(0); body.values.len()];
    for (v, arg) in body.parameters.iter().zip(args) {
        ids[v.0 as usize] = *arg;
    }
    for b in &body.blocks {
        let params = b.parameters.iter().copied().filter(|_| b.id != body.entry);
        for v in params.chain(b.instructions.iter().filter_map(Instruction::result)) {
            ids[v.0 as usize] = ValueId(caller.values.len() as u32);
            caller.values.push(body.values[v.0 as usize]);
        }
    }
    let remap = |v: ValueId| ids[v.0 as usize];
    let first = caller.blocks.len();
    let continuation = first + body.blocks.len() - 1;
    let edge = |id: BlockId| BlockId((first - 1 + id.0 as usize) as u32);
    let mut continuation_term = Terminator::Unreachable;
    for block in &body.blocks {
        let mut instructions: Vec<_> = block
            .instructions
            .iter()
            .map(|inst| {
                let mut copy = inst.clone();
                match &mut copy {
                    Instruction::Assign { dst, source, .. } => {
                        *dst = remap(*dst);
                        *source = remap(*source);
                    }
                    Instruction::Constant { dst, .. } => *dst = remap(*dst),
                    Instruction::UnaryOp { dst, operand, .. } => {
                        *dst = remap(*dst);
                        *operand = remap(*operand);
                    }
                    Instruction::BinaryOp {
                        dst, left, right, ..
                    } => {
                        *dst = remap(*dst);
                        *left = remap(*left);
                        *right = remap(*right);
                    }
                    _ => {} // Excluded by cost().
                }
                copy
            })
            .collect();
        if block.id == body.entry {
            caller.blocks[at].instructions.append(&mut instructions);
        }
        let mut term = block.terminator.clone();
        match &mut term {
            Terminator::Return(Some(value)) if body.blocks.len() == 1 => {
                caller.blocks[at].instructions.push(Instruction::Assign {
                    dst,
                    source: remap(*value),
                    span,
                });
                return at;
            }
            Terminator::Return(Some(value)) => {
                term = Terminator::Goto {
                    target: BlockId(continuation as u32),
                    arguments: vec![remap(*value)],
                }
            }
            Terminator::Goto { target, arguments } => {
                *target = edge(*target);
                for v in arguments {
                    *v = remap(*v);
                }
            }
            Terminator::Branch {
                condition,
                then_block,
                else_block,
                then_arguments,
                else_arguments,
            } => {
                *condition = remap(*condition);
                *then_block = edge(*then_block);
                *else_block = edge(*else_block);
                for v in then_arguments.iter_mut().chain(else_arguments) {
                    *v = remap(*v);
                }
            }
            _ => {}
        }
        if block.id == body.entry {
            continuation_term = std::mem::replace(&mut caller.blocks[at].terminator, term);
        } else {
            caller.blocks.push(BasicBlock {
                id: edge(block.id),
                parameters: block.parameters.iter().copied().map(remap).collect(),
                instructions,
                terminator: term,
            });
        }
    }
    caller.blocks.push(BasicBlock {
        id: BlockId(continuation as u32),
        parameters: vec![dst],
        instructions: vec![],
        terminator: continuation_term,
    });
    continuation
}
