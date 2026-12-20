//! Static layout and call-graph analysis for the Wasm shadow stack.

use std::collections::{HashMap, VecDeque};

use steel_hir::DefId;
use steel_span::{Diagnostic, Span};

use crate::{Instruction, MirFunction, MirProgram, ValueId, terminator_targets, type_layout};

pub const FRAME_ALIGNMENT: u32 = 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameLayout {
    pub slots: HashMap<ValueId, u32>,
    pub size: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StackUsage {
    Bounded(u64),
    Unbounded,
}

/// Lay out all slots reserved for a function, including struct call results.
/// The backend reserves the complete frame on entry, even for untaken blocks.
pub fn frame_layout(
    function: &MirFunction,
    program: &MirProgram,
) -> Result<FrameLayout, Diagnostic> {
    let error = |message: &str| Diagnostic::error("E3125", message, function.span);
    let mut slots = HashMap::new();
    let mut size = 0_u32;
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        let slot = match instruction {
            Instruction::StackSlot {
                dst, size, align, ..
            } => Some((*dst, *size, *align)),
            Instruction::Call { dst: Some(dst), .. } => match function.values.get(dst.0 as usize) {
                Some(ty) if ty.is_aggregate() => {
                    let (size, align) =
                        type_layout(*ty, program).ok_or_else(|| error("missing struct layout"))?;
                    Some((*dst, size, align))
                }
                Some(_) => None,
                None => return Err(error("invalid call result")),
            },
            _ => None,
        };
        if let Some((dst, bytes, align)) = slot {
            if !align.is_power_of_two() || align > FRAME_ALIGNMENT {
                return Err(error("unsupported stack alignment"));
            }
            size = size
                .checked_add(align - 1)
                .map(|n| n & !(align - 1))
                .ok_or_else(|| error("stack frame overflow"))?;
            if slots.insert(dst, size).is_some() {
                return Err(error("duplicate stack slot"));
            }
            size = size
                .checked_add(bytes.max(1))
                .ok_or_else(|| error("stack frame overflow"))?;
        }
    }
    if function.intrinsic.is_some() {
        size = size.max(FRAME_ALIGNMENT);
    }
    size = size
        .checked_add(FRAME_ALIGNMENT - 1)
        .map(|n| n & !(FRAME_ALIGNMENT - 1))
        .ok_or_else(|| error("stack frame overflow"))?;
    Ok(FrameLayout { slots, size })
}

/// Compute the longest call path from `entry`. A reachable cycle is unbounded.
/// Branches are treated as possible unless removed by MIR optimization.
pub fn analyze(program: &MirProgram, entry: DefId) -> Result<StackUsage, Vec<Diagnostic>> {
    crate::verify(program)?;
    let indices: HashMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .map(|(index, function)| (function.def_id, index))
        .collect();
    let error = |span, message: &str| vec![Diagnostic::error("E3126", message, span)];
    let start = indices
        .get(&entry)
        .copied()
        .ok_or_else(|| error(Span::default(), "missing entry function"))?;
    let count = program.functions.len();
    let mut visited = vec![false; count];
    let mut frames = vec![0_u32; count];
    let mut edges = vec![Vec::new(); count];
    let mut work = VecDeque::from([start]);
    visited[start] = true;
    while let Some(index) = work.pop_front() {
        let function = &program.functions[index];
        frames[index] = frame_layout(function, program)
            .map_err(|diagnostic| vec![diagnostic])?
            .size;
        let mut blocks = VecDeque::from([function.entry]);
        let mut seen = vec![false; function.blocks.len()];
        while let Some(id) = blocks.pop_front() {
            let Some(block) = function.blocks.get(id.0 as usize) else {
                return Err(error(function.span, "missing basic block"));
            };
            if seen[id.0 as usize] {
                continue;
            }
            seen[id.0 as usize] = true;
            for instruction in &block.instructions {
                if let Instruction::Call { callee, span, .. } = instruction {
                    let target = indices
                        .get(callee)
                        .copied()
                        .ok_or_else(|| error(*span, "missing callee"))?;
                    edges[index].push(target);
                    if !visited[target] {
                        visited[target] = true;
                        work.push_back(target);
                    }
                }
            }
            blocks.extend(terminator_targets(&block.terminator));
        }
        edges[index].sort_unstable();
        edges[index].dedup();
    }
    let mut indegree = vec![0_usize; count];
    for targets in &edges {
        for target in targets {
            indegree[*target] += 1;
        }
    }
    let mut ready: VecDeque<_> = (0..count)
        .filter(|i| visited[*i] && indegree[*i] == 0)
        .collect();
    let mut distance = vec![0_u64; count];
    distance[start] = u64::from(frames[start]);
    let mut maximum = distance[start];
    let mut processed = 0;
    while let Some(index) = ready.pop_front() {
        processed += 1;
        maximum = maximum.max(distance[index]);
        for target in &edges[index] {
            let next = distance[index]
                .checked_add(u64::from(frames[*target]))
                .ok_or_else(|| error(program.functions[index].span, "total stack size overflow"))?;
            distance[*target] = distance[*target].max(next);
            indegree[*target] -= 1;
            if indegree[*target] == 0 {
                ready.push_back(*target);
            }
        }
    }
    if processed != visited.iter().filter(|seen| **seen).count() {
        Ok(StackUsage::Unbounded)
    } else {
        Ok(StackUsage::Bounded(maximum))
    }
}
