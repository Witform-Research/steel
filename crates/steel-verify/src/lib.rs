//! Independent binary policy for agent-v1. This crate has no compiler dependency.
//! Check the emitted dispatcher and memory limits before instantiation.
use serde::Deserialize;
use wasmparser::{
    BlockType, ExternalKind, FunctionBody, Operator, OperatorsReader, Parser, Payload, ValType,
    Validator,
};

pub const MAX_MODULE_BYTES: usize = 8 * 1024 * 1024;
const BLOCKS: i32 = 1_000_000;
const STACK: u32 = 1 << 20;
type Result<T> = std::result::Result<T, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    abi_version: String,
    profile: String,
    capabilities: Vec<String>,
    block_budget: i32,
    memory_pages: u64,
    max_stack_bytes: u32,
}

#[derive(Debug)]
pub struct Report {
    pub inputs: usize,
    pub memory_pages: u64,
    pub block_budget: i32,
    pub max_stack_bytes: u32,
}

fn invalid(e: wasmparser::BinaryReaderError) -> String {
    format!("invalid WebAssembly ({e})")
}

fn next<'a>(reader: &mut OperatorsReader<'a>) -> Result<Operator<'a>> {
    reader.read().map_err(invalid)
}

struct Body {
    frame: u32,
    calls: Vec<usize>,
}

// The only loop is the dispatcher. Every branch back to it starts at the
// first budget check. Guest instructions cannot access the fuel global.
fn inspect(body: FunctionBody<'_>) -> Result<Body> {
    use Operator::*;
    let mut reader = body.get_operators_reader().map_err(invalid)?;
    let mut first = next(&mut reader)?;
    let mut frame = 0;
    let mut base = None;
    let mut calls = Vec::new();
    if matches!(first, Unreachable) && matches!(next(&mut reader)?, End) && reader.eof() {
        // Unused intrinsic declarations have only a trapping stub.
        return Ok(Body { frame, calls });
    }
    if matches!(first, GlobalGet { global_index: 0 }) {
        let I32Const { value: size } = next(&mut reader)? else {
            return Err("missing frame size".into());
        };
        if size <= 0
            || size % 16 != 0
            || size as u32 > STACK
            || !matches!(next(&mut reader)?, I32LtU)
            || !matches!(
                next(&mut reader)?,
                If {
                    blockty: BlockType::Empty
                }
            )
            || !matches!(next(&mut reader)?, Unreachable)
            || !matches!(next(&mut reader)?, End)
            || !matches!(next(&mut reader)?, GlobalGet { global_index: 0 })
            || !matches!(next(&mut reader)?,I32Const{value} if value==size)
            || !matches!(next(&mut reader)?, I32Sub)
        {
            return Err("invalid checked stack reservation".into());
        }
        let LocalTee { local_index } = next(&mut reader)? else {
            return Err("missing frame base".into());
        };
        if !matches!(next(&mut reader)?, GlobalSet { global_index: 0 }) {
            return Err("missing stack reservation".into());
        }
        base = Some(local_index);
        frame = size as u32;
        first = next(&mut reader)?;
    }
    if !matches!(first, I32Const { value: 0 })
        || !matches!(next(&mut reader)?,LocalSet{local_index} if Some(local_index)!=base)
        || !matches!(
            next(&mut reader)?,
            Block {
                blockty: BlockType::Empty
            }
        )
        || !matches!(
            next(&mut reader)?,
            Loop {
                blockty: BlockType::Empty
            }
        )
        || !matches!(next(&mut reader)?, GlobalGet { global_index: 1 })
        || !matches!(next(&mut reader)?, I32Eqz)
        || !matches!(
            next(&mut reader)?,
            If {
                blockty: BlockType::Empty
            }
        )
        || !matches!(next(&mut reader)?, Unreachable)
        || !matches!(next(&mut reader)?, End)
        || !matches!(next(&mut reader)?, GlobalGet { global_index: 1 })
        || !matches!(next(&mut reader)?, I32Const { value: 1 })
        || !matches!(next(&mut reader)?, I32Sub)
        || !matches!(next(&mut reader)?, GlobalSet { global_index: 1 })
    {
        return Err("missing or invalid dispatcher budget check".into());
    }
    let mut depth = 0u32;
    let mut restore = 0;
    while !reader.eof() {
        let op = next(&mut reader)?;
        // A frame can only be restored from its original immutable base,
        // immediately before returning. No branch may return implicitly.
        let previous = restore;
        restore = match op {
            LocalGet { local_index } if Some(local_index) == base => 1,
            I32Const { value } if previous == 1 && value as u32 == frame => 2,
            I32Add if previous == 2 => 3,
            _ => 0,
        };
        match op {
            Call { function_index } => calls.push(function_index as usize),
            GlobalSet { global_index: 0 } if previous == 3 => {
                let mut ret = next(&mut reader)?;
                if matches!(ret, LocalGet { .. }) {
                    ret = next(&mut reader)?;
                }
                if !matches!(ret, Return) {
                    return Err("frame restoration must precede return".into());
                }
            }
            Return if frame == 0 => {}
            Block {
                blockty: BlockType::Empty,
            }
            | If {
                blockty: BlockType::Empty,
            } => depth += 1,
            End if depth > 0 => depth -= 1,
            End => {
                if !matches!(next(&mut reader)?, End)
                    || !matches!(next(&mut reader)?, Unreachable)
                    || !matches!(next(&mut reader)?, End)
                    || !reader.eof()
                {
                    return Err("expected trapping dispatcher exit".into());
                }
                return Ok(Body { frame, calls });
            }
            Br { relative_depth } if relative_depth == depth => {}
            BrTable { targets } => {
                if targets.default() != depth + 1
                    || targets.targets().any(|t| !matches!(t,Ok(d) if d<depth))
                {
                    return Err("invalid dispatcher branch table".into());
                }
            }
            LocalSet { local_index } if Some(local_index) != base => {}
            Else
            | Unreachable
            | Drop
            | LocalGet { .. }
            | I32Const { .. }
            | I64Const { .. }
            | F64Const { .. }
            | MemoryCopy { .. }
            | I32Load { .. }
            | I64Load { .. }
            | F64Load { .. }
            | I32Load8U { .. }
            | I32Store { .. }
            | I64Store { .. }
            | F64Store { .. }
            | I32Store8 { .. }
            | I32Add
            | I32Sub
            | I32Mul
            | I32DivS
            | I32DivU
            | I32RemS
            | I32RemU
            | I32And
            | I32Or
            | I32Eqz
            | I32Eq
            | I32Ne
            | I32LtS
            | I32GtS
            | I32LeS
            | I32GeS
            | I32LtU
            | I32GtU
            | I32LeU
            | I32GeU
            | I64ExtendI32U
            | I64Add
            | I64Sub
            | I64Mul
            | I64DivS
            | I64RemS
            | I64Eq
            | I64Ne
            | I64LtS
            | I64GtS
            | I64LeS
            | I64GeS
            | F64Add
            | F64Sub
            | F64Mul
            | F64Div
            | F64Neg
            | F64Eq
            | F64Ne
            | F64Lt
            | F64Gt
            | F64Le
            | F64Ge => {}
            _ => return Err("instruction outside agent-v1 policy".into()),
        }
    }
    Err("missing dispatcher exit".into())
}

// Independent iterative DFS. Count all syntactic direct calls, including
// those in untaken branches. A gray edge witnesses reachable recursion.
fn longest_path(bodies: &[Body], entry: usize) -> Result<u32> {
    let mut active = vec![false; bodies.len()];
    let mut sizes = vec![None; bodies.len()];
    let mut work = vec![(entry, false)];
    while let Some((id, exit)) = work.pop() {
        let body = bodies.get(id).ok_or("invalid direct call")?;
        if sizes[id].is_some() {
            continue;
        }
        if exit {
            let mut child = 0;
            for &callee in &body.calls {
                child = child.max(
                    sizes
                        .get(callee)
                        .copied()
                        .flatten()
                        .ok_or("incomplete call graph")?,
                );
            }
            sizes[id] = Some(body.frame.checked_add(child).ok_or("frame sum overflow")?);
            active[id] = false;
        } else {
            if active[id] {
                return Err("reachable recursion".into());
            }
            active[id] = true;
            work.push((id, true));
            work.extend(body.calls.iter().map(|&callee| (callee, false)));
        }
    }
    sizes
        .get(entry)
        .copied()
        .flatten()
        .ok_or_else(|| "missing entry".into())
}

pub fn verify(bytes: &[u8]) -> Result<Report> {
    if bytes.len() > MAX_MODULE_BYTES {
        return Err("agent module exceeds 8 MiB".into());
    }
    Validator::new().validate_all(bytes).map_err(invalid)?;
    let mut signatures = Vec::new();
    let mut functions = Vec::new();
    let mut bodies = Vec::new();
    let mut globals = Vec::new();
    let mut main = None;
    let mut pages = None;
    let mut manifest = None;
    for item in Parser::new(0).parse_all(bytes) {
        match item.map_err(invalid)? {
            Payload::Version {
                encoding: wasmparser::Encoding::Module,
                ..
            }
            | Payload::End(_)
            | Payload::CodeSectionStart { .. } => {}
            Payload::TypeSection(types) => {
                for ty in types.into_iter_err_on_gc_types() {
                    let ty = ty.map_err(invalid)?;
                    if ty
                        .params()
                        .iter()
                        .chain(ty.results())
                        .any(|t| !matches!(t, ValType::I32 | ValType::I64 | ValType::F64))
                    {
                        return Err("non-numeric function type".into());
                    }
                    signatures.push(ty);
                }
            }
            Payload::FunctionSection(ids) => {
                for id in ids {
                    functions.push(id.map_err(invalid)? as usize);
                }
            }
            Payload::CodeSectionEntry(body) => bodies.push(inspect(body)?),
            Payload::ExportSection(exports) => {
                for item in exports {
                    let export = item.map_err(invalid)?;
                    if export.kind != ExternalKind::Func
                        || export.name != "main"
                        || main.replace(export.index as usize).is_some()
                    {
                        return Err("only main may be exported".into());
                    }
                }
            }
            Payload::MemorySection(memories) => {
                for item in memories {
                    let m = item.map_err(invalid)?;
                    if m.memory64
                        || m.shared
                        || m.page_size_log2.is_some()
                        || m.initial > 16
                        || m.maximum != Some(m.initial)
                        || pages.replace(m.initial).is_some()
                    {
                        return Err("expected one fixed private memory of at most 16 pages".into());
                    }
                }
            }
            Payload::GlobalSection(items) => {
                for item in items {
                    let g = item.map_err(invalid)?;
                    let mut init = g.init_expr.get_operators_reader();
                    let Operator::I32Const { value } = next(&mut init)? else {
                        return Err("non-constant global".into());
                    };
                    if !g.ty.mutable
                        || g.ty.shared
                        || g.ty.content_type != ValType::I32
                        || !matches!(next(&mut init)?, Operator::End)
                        || globals.len() >= 2
                    {
                        return Err("invalid agent globals".into());
                    }
                    globals.push(value);
                }
            }
            Payload::CustomSection(section)
                if section.name() == "steel.manifest" && manifest.is_none() =>
            {
                manifest = Some(
                    serde_json::from_slice::<Manifest>(section.data())
                        .map_err(|e| format!("invalid manifest ({e})"))?,
                );
            }
            _ => return Err("unexpected or duplicate module section".into()),
        }
    }
    let m = manifest.ok_or("missing steel.manifest")?;
    let entry = main.ok_or("missing main")?;
    let ty = functions
        .get(entry)
        .and_then(|&i| signatures.get(i))
        .ok_or("invalid entry type")?;
    if ty.params().iter().any(|&p| p != ValType::I32) || ty.results() != [ValType::I32] {
        return Err("main requires i32 inputs and output".into());
    }
    if m.profile != "agent-v1"
        || m.abi_version != "0.1"
        || !m.capabilities.is_empty()
        || m.block_budget != BLOCKS
        || m.max_stack_bytes > STACK
        || globals != [m.max_stack_bytes as i32, BLOCKS]
        || pages != Some(m.memory_pages)
        || m.memory_pages != u64::from(m.max_stack_bytes).div_ceil(65536)
        || longest_path(&bodies, entry)? != m.max_stack_bytes
    {
        return Err("manifest does not match policy or binary resources".into());
    }
    Ok(Report {
        inputs: ty.params().len(),
        block_budget: BLOCKS,
        memory_pages: m.memory_pages,
        max_stack_bytes: m.max_stack_bytes,
    })
}
