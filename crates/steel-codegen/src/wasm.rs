use std::borrow::Cow;
use std::collections::HashMap;

use steel_ast::{BinaryOperator, UnaryOperator};
use steel_mir::{BlockId, Constant, Instruction, MirFunction, MirProgram, Terminator, ValueId};
use steel_span::{Diagnostic, Interner, Span};
use steel_types::Type;
use wasm_encoder::{
    BlockType, CodeSection, ConstExpr, CustomSection, EntityType, ExportKind, ExportSection,
    Function, FunctionSection, GlobalSection, GlobalType, ImportSection, Instruction as Wasm,
    MemArg, MemorySection, MemoryType, Module, TypeSection, ValType,
};

use crate::backend_error;

pub(super) fn emit_module(
    program: &MirProgram,
    interner: &Interner,
    agent: bool,
    helper: Option<steel_hir::DefId>,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let span = program
        .functions
        .first()
        .map_or(Span::default(), |function| function.span);
    let mut main = None;
    for (index, function) in program.functions.iter().enumerate() {
        if function.def_id.0 as usize != index {
            return Err(vec![backend_error(
                "E4101",
                "MIR function IDs must be dense and ordered for WebAssembly",
                function.span,
            )]);
        }
        let name = interner.resolve(function.name).ok_or_else(|| {
            vec![backend_error(
                "E4101",
                "function name has an invalid interned symbol",
                function.span,
            )]
        })?;
        if helper == Some(function.def_id) {
            continue;
        }
        if name == "main" {
            main = Some(function);
        }
        if name == "_start" || name == "memory" {
            return Err(vec![backend_error(
                "E4101",
                "the names _start and memory are reserved for WASI exports",
                function.span,
            )]);
        }
    }
    let main = main.ok_or_else(|| {
        vec![backend_error(
            "E4102",
            "WASI output requires a main function",
            span,
        )]
    })?;
    if !agent
        && (!main.parameters.iter().all(|parameter| {
            matches!(
                main.values.get(parameter.0 as usize),
                Some(Type::Capability(_))
            )
        }) || !matches!(main.return_type, Type::Void | Type::I32))
    {
        return Err(vec![backend_error(
            "E4102",
            "WASI main accepts only capabilities and returns i32 or void",
            main.span,
        )]);
    }
    let stack_usage = steel_mir::shadow_stack::analyze(program, main.def_id)?;
    if matches!(
        stack_usage,
        steel_mir::shadow_stack::StackUsage::Bounded(bytes) if bytes > u64::from(STACK_SIZE)
    ) {
        return Err(vec![backend_error(
            "E4104",
            "maximum call-path stack exceeds the 1 MiB WASI shadow stack",
            main.span,
        )]);
    }
    let active_intrinsics: std::collections::HashSet<_> = program
        .functions
        .iter()
        .flat_map(|function| function.blocks.iter().flat_map(|block| &block.instructions))
        .filter_map(|instruction| match instruction {
            Instruction::Call { callee, .. }
                if program
                    .function(*callee)
                    .is_some_and(|target| target.intrinsic.is_some()) =>
            {
                Some(*callee)
            }
            _ => None,
        })
        .collect();
    let needs_write = active_intrinsics.iter().any(|id| {
        program
            .function(*id)
            .is_some_and(|f| f.intrinsic == Some(steel_hir::Intrinsic::WasiWriteByte))
    });
    let needs_clock = active_intrinsics.iter().any(|id| {
        program
            .function(*id)
            .is_some_and(|f| f.intrinsic == Some(steel_hir::Intrinsic::WasiClockNow))
    });
    if agent && !active_intrinsics.is_empty() {
        return Err(vec![backend_error(
            "E0501",
            "agent modules cannot import WASI operations",
            main.span,
        )]);
    }
    let needs_exit = !agent && main.return_type == Type::I32;
    let write_import = needs_write.then_some(0_u32);
    let clock_import = needs_clock.then_some(u32::from(needs_write));
    let exit_import = needs_exit.then_some(u32::from(needs_write) + u32::from(needs_clock));
    let import_count = u32::from(needs_write) + u32::from(needs_clock) + u32::from(needs_exit);
    let mut types = TypeSection::new();
    let mut next_type = 0_u32;
    let write_type = if needs_write {
        types.ty().function([ValType::I32; 4], [ValType::I32]);
        let id = next_type;
        next_type += 1;
        Some(id)
    } else {
        None
    };
    let clock_type = if needs_clock {
        types
            .ty()
            .function([ValType::I32, ValType::I64, ValType::I32], [ValType::I32]);
        let id = next_type;
        next_type += 1;
        Some(id)
    } else {
        None
    };
    let exit_type = if needs_exit {
        types.ty().function([ValType::I32], []);
        let id = next_type;
        next_type += 1;
        Some(id)
    } else {
        None
    };
    let mut functions = FunctionSection::new();
    for function in &program.functions {
        let mut parameters = function
            .parameters
            .iter()
            .filter_map(
                |value| match function.values.get(value.0 as usize).copied() {
                    Some(Type::Capability(_)) => None,
                    _ => Some(wasm_value_type(function, *value)),
                },
            )
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| vec![error])?;
        if function.return_type.is_aggregate() {
            parameters.insert(0, ValType::I32);
        }
        let results =
            wasm_result_types(function.return_type, function.span).map_err(|error| vec![error])?;
        types.ty().function(parameters, results);
        functions.function(next_type);
        next_type = next_type.checked_add(1).ok_or_else(|| {
            vec![backend_error(
                "E4101",
                "too many WebAssembly function types",
                span,
            )]
        })?;
    }
    if !agent {
        types.ty().function([], []);
        functions.function(next_type);
    }
    let mut imports = ImportSection::new();
    if let (Some(_index), Some(ty)) = (write_import, write_type) {
        imports.import(
            "wasi_snapshot_preview1",
            "fd_write",
            EntityType::Function(ty),
        );
    }
    if let (Some(_index), Some(ty)) = (clock_import, clock_type) {
        imports.import(
            "wasi_snapshot_preview1",
            "clock_time_get",
            EntityType::Function(ty),
        );
    }
    if needs_exit {
        imports.import(
            "wasi_snapshot_preview1",
            "proc_exit",
            EntityType::Function(exit_type.unwrap_or(0)),
        );
    }
    let mut exports = ExportSection::new();
    for function in &program.functions {
        if helper == Some(function.def_id)
            || function.intrinsic.is_some()
            || (agent && function.def_id != main.def_id)
        {
            continue;
        }
        let name = function
            .intrinsic
            .map_or_else(
                || interner.resolve(function.name),
                |intrinsic| Some(intrinsic.name()),
            )
            .unwrap_or("<invalid>");
        exports.export(name, ExportKind::Func, import_count + function.def_id.0);
    }
    let start_index = u32::try_from(program.functions.len())
        .ok()
        .and_then(|count| import_count.checked_add(count))
        .ok_or_else(|| {
            vec![backend_error(
                "E4101",
                "too many WebAssembly functions",
                span,
            )]
        })?;
    if !agent {
        exports.export("_start", ExportKind::Func, start_index);
        exports.export("memory", ExportKind::Memory, 0);
    }
    let mut code = CodeSection::new();
    for function in &program.functions {
        let body = if function.intrinsic.is_some() && !active_intrinsics.contains(&function.def_id)
        {
            // The interner may have seen an intrinsic name in a field or local.
            let mut unused = Function::new([]);
            unused.instruction(&Wasm::Unreachable);
            unused.instruction(&Wasm::End);
            unused
        } else {
            emit_function(
                function,
                program,
                import_count,
                write_import,
                clock_import,
                agent,
            )
            .map_err(|error| vec![error])?
        };
        code.function(&body);
    }
    if !agent {
        let mut start = Function::new([]);
        start.instruction(&Wasm::Call(import_count + main.def_id.0));
        if needs_exit {
            start.instruction(&Wasm::Call(exit_import.unwrap_or(0)));
            start.instruction(&Wasm::Unreachable);
        }
        start.instruction(&Wasm::End);
        code.function(&start);
    }
    let stack_top = match (agent, stack_usage) {
        (true, steel_mir::shadow_stack::StackUsage::Bounded(n)) => n as u32,
        (true, _) => {
            return Err(vec![backend_error(
                "E0503",
                "unbounded agent stack",
                main.span,
            )]);
        }
        _ => STACK_SIZE,
    };
    let pages = u64::from(stack_top).div_ceil(65536);
    let mut module = Module::new();
    module.section(&types);
    if import_count > 0 {
        module.section(&imports);
    }
    module.section(&functions);
    let mut memory = MemorySection::new();
    memory.memory(MemoryType {
        minimum: pages,
        maximum: agent.then_some(pages),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&memory);
    let mut globals = GlobalSection::new();
    globals.global(
        GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i32_const(stack_top as i32),
    );
    if agent {
        globals.global(
            GlobalType {
                val_type: ValType::I32,
                mutable: true,
                shared: false,
            },
            &ConstExpr::i32_const(AGENT_BLOCK_BUDGET),
        );
    }
    module.section(&globals);
    module.section(&exports);
    module.section(&code);
    let stack = match stack_usage {
        steel_mir::shadow_stack::StackUsage::Bounded(bytes) => bytes.to_string(),
        steel_mir::shadow_stack::StackUsage::Unbounded => "\"unbounded\"".to_owned(),
    };
    let capabilities = main
        .parameters
        .iter()
        .filter_map(|value| match main.values.get(value.0 as usize) {
            Some(Type::Capability(capability)) => Some(capability.name()),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    let capabilities = capabilities
        .into_iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(",");
    let profile = if agent {
        format!(
            r#","profile":"agent-v1","block_budget":{AGENT_BLOCK_BUDGET},"memory_pages":{pages}"#
        )
    } else {
        String::new()
    };
    let manifest = format!(
        "{{\"abi_version\":\"0.1\",\"capabilities\":[{capabilities}],\"max_stack_bytes\":{stack}{profile}}}"
    );
    module.section(&CustomSection {
        name: Cow::Borrowed("steel.manifest"),
        data: Cow::Owned(manifest.into_bytes()),
    });
    Ok(module.finish())
}

const AGENT_BLOCK_BUDGET: i32 = 1_000_000;
const STACK_SIZE: u32 = 1_048_576;

fn emit_function(
    function: &MirFunction,
    program: &MirProgram,
    import_count: u32,
    write_import: Option<u32>,
    clock_import: Option<u32>,
    agent: bool,
) -> Result<Function, Diagnostic> {
    if let Some(intrinsic) = function.intrinsic {
        return emit_intrinsic(function, intrinsic, write_import, clock_import);
    }
    let mut locals = vec![None; function.values.len()];
    let mut local_types = Vec::new();
    let hidden_result = u32::from(function.return_type.is_aggregate());
    let mut physical_parameters = hidden_result;
    for parameter in &function.parameters {
        if matches!(
            function.values.get(parameter.0 as usize),
            Some(Type::Capability(_))
        ) {
            continue;
        }
        set_local(&mut locals, *parameter, physical_parameters, function.span)?;
        physical_parameters = physical_parameters.checked_add(1).ok_or_else(|| {
            backend_error("E4103", "too many WebAssembly parameters", function.span)
        })?;
    }
    let mut next_local = physical_parameters;
    for (index, ty) in function.values.iter().copied().enumerate() {
        if matches!(ty, Type::Capability(_)) {
            continue;
        }
        if locals.get(index).copied().flatten().is_none() {
            let wasm_type = wasm_type(ty).ok_or_else(|| {
                backend_error(
                    "E4104",
                    format!("WebAssembly does not support value type {ty}"),
                    function.span,
                )
            })?;
            let id = ValueId(
                u32::try_from(index)
                    .map_err(|_| backend_error("E4103", "too many MIR values", function.span))?,
            );
            set_local(&mut locals, id, next_local, function.span)?;
            local_types.push(wasm_type);
            next_local = next_local.checked_add(1).ok_or_else(|| {
                backend_error("E4103", "too many WebAssembly locals", function.span)
            })?;
        }
    }
    let pc = next_local;
    local_types.push(ValType::I32);
    next_local = next_local
        .checked_add(1)
        .ok_or_else(|| backend_error("E4103", "too many WebAssembly locals", function.span))?;
    let mut scratch = HashMap::new();
    for block in &function.blocks {
        for parameter in &block.parameters {
            if matches!(
                value_type(function, *parameter, function.span)?,
                Type::Capability(_)
            ) {
                continue;
            }
            let ty = wasm_value_type(function, *parameter)?;
            scratch.insert(*parameter, next_local);
            local_types.push(ty);
            next_local = next_local.checked_add(1).ok_or_else(|| {
                backend_error("E4103", "too many WebAssembly locals", function.span)
            })?;
        }
    }
    let (slots, frame_size) = frame_layout(function, program)?;
    let frame_base = next_local;
    if frame_size > 0 {
        local_types.push(ValType::I32);
    }
    let mut body = Function::new(group_local_types(&local_types));
    if frame_size > 0 {
        body.instruction(&Wasm::GlobalGet(0));
        body.instruction(&Wasm::I32Const(frame_size as i32));
        body.instruction(&Wasm::I32LtU);
        body.instruction(&Wasm::If(BlockType::Empty));
        body.instruction(&Wasm::Unreachable);
        body.instruction(&Wasm::End);
        body.instruction(&Wasm::GlobalGet(0));
        body.instruction(&Wasm::I32Const(frame_size as i32));
        body.instruction(&Wasm::I32Sub);
        body.instruction(&Wasm::LocalTee(frame_base));
        body.instruction(&Wasm::GlobalSet(0));
    }
    body.instruction(&Wasm::I32Const(function.entry.0 as i32));
    body.instruction(&Wasm::LocalSet(pc));
    body.instruction(&Wasm::Block(BlockType::Empty));
    body.instruction(&Wasm::Loop(BlockType::Empty));
    if agent {
        // Every edge, including a loop backedge, returns to this dispatcher.
        // A private global shares the same budget across nested calls.
        body.instruction(&Wasm::GlobalGet(1));
        body.instruction(&Wasm::I32Eqz);
        body.instruction(&Wasm::If(BlockType::Empty));
        body.instruction(&Wasm::Unreachable);
        body.instruction(&Wasm::End);
        body.instruction(&Wasm::GlobalGet(1));
        body.instruction(&Wasm::I32Const(1));
        body.instruction(&Wasm::I32Sub);
        body.instruction(&Wasm::GlobalSet(1));
    }
    for _ in &function.blocks {
        body.instruction(&Wasm::Block(BlockType::Empty));
    }
    let block_count = u32::try_from(function.blocks.len())
        .map_err(|_| backend_error("E4103", "too many WebAssembly blocks", function.span))?;
    let depths: Vec<_> = (0..block_count)
        .map(|index| block_count - index - 1)
        .collect();
    body.instruction(&Wasm::LocalGet(pc));
    body.instruction(&Wasm::BrTable(Cow::Owned(depths), block_count + 1));
    for (index, block) in function.blocks.iter().enumerate().rev() {
        body.instruction(&Wasm::End);
        for instruction in &block.instructions {
            emit_instruction(
                &mut body,
                instruction,
                function,
                program,
                &locals,
                import_count,
                &slots,
                frame_base,
            )?;
        }
        let depth = u32::try_from(index)
            .map_err(|_| backend_error("E4103", "too many WebAssembly blocks", function.span))?;
        match &block.terminator {
            Terminator::Return(value) => {
                if function.return_type.is_aggregate() {
                    let value = value.ok_or_else(|| {
                        backend_error("E4103", "missing struct return value", function.span)
                    })?;
                    let (size, _) = steel_mir::type_layout(function.return_type, program)
                        .ok_or_else(|| {
                            backend_error("E4104", "missing aggregate layout", function.span)
                        })?;
                    body.instruction(&Wasm::LocalGet(0));
                    body.instruction(&Wasm::LocalGet(local_for(&locals, value, function.span)?));
                    body.instruction(&Wasm::I32Const(size as i32));
                    body.instruction(&Wasm::MemoryCopy {
                        src_mem: 0,
                        dst_mem: 0,
                    });
                }
                if frame_size > 0 {
                    body.instruction(&Wasm::LocalGet(frame_base));
                    body.instruction(&Wasm::I32Const(frame_size as i32));
                    body.instruction(&Wasm::I32Add);
                    body.instruction(&Wasm::GlobalSet(0));
                }
                if let Some(value) = value.filter(|_| !function.return_type.is_aggregate()) {
                    body.instruction(&Wasm::LocalGet(local_for(&locals, value, function.span)?));
                }
                body.instruction(&Wasm::Return);
            }
            Terminator::Goto { target, arguments } => {
                emit_edge(
                    &mut body, function, &locals, &scratch, pc, *target, arguments, depth,
                )?;
            }
            Terminator::Branch {
                condition,
                then_block,
                then_arguments,
                else_block,
                else_arguments,
            } => {
                body.instruction(&Wasm::LocalGet(local_for(
                    &locals,
                    *condition,
                    function.span,
                )?));
                body.instruction(&Wasm::If(BlockType::Empty));
                emit_edge(
                    &mut body,
                    function,
                    &locals,
                    &scratch,
                    pc,
                    *then_block,
                    then_arguments,
                    depth + 1,
                )?;
                body.instruction(&Wasm::Else);
                emit_edge(
                    &mut body,
                    function,
                    &locals,
                    &scratch,
                    pc,
                    *else_block,
                    else_arguments,
                    depth + 1,
                )?;
                body.instruction(&Wasm::End);
            }
            Terminator::Unreachable => {
                body.instruction(&Wasm::Unreachable);
            }
        }
    }
    body.instruction(&Wasm::End);
    body.instruction(&Wasm::End);
    body.instruction(&Wasm::Unreachable);
    body.instruction(&Wasm::End);
    Ok(body)
}

fn emit_instruction(
    body: &mut Function,
    instruction: &Instruction,
    function: &MirFunction,
    program: &MirProgram,
    locals: &[Option<u32>],
    import_count: u32,
    slots: &HashMap<ValueId, u32>,
    frame_base: u32,
) -> Result<(), Diagnostic> {
    match instruction {
        Instruction::StackSlot { dst, span, .. } => {
            emit_slot_address(body, slots, *dst, frame_base, *span)?;
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::CountCast { dst, count, span } => {
            body.instruction(&Wasm::LocalGet(local_for(locals, *count, *span)?));
            match value_type(function, *dst, *span)? {
                Type::U8 => {
                    body.instruction(&Wasm::I32Const(255));
                    body.instruction(&Wasm::I32And);
                }
                Type::I64 => {
                    body.instruction(&Wasm::I64ExtendI32U);
                }
                Type::I32 | Type::Usize => {}
                _ => return Err(backend_error("E4104", "invalid count type", *span)),
            }
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::IndexCast { dst, index, span } => {
            body.instruction(&Wasm::LocalGet(local_for(locals, *index, *span)?));
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::SliceLen { dst, base, span } => {
            body.instruction(&Wasm::LocalGet(local_for(locals, *base, *span)?));
            body.instruction(&Wasm::I32Load(mem_arg_offset(2, 4)));
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::IndexAddr {
            dst,
            base,
            index,
            elem_size,
            span,
            ..
        }
        | Instruction::SliceInit {
            ptr: dst,
            base,
            start: index,
            elem_size,
            span,
            ..
        } => {
            let dst = local_for(locals, *dst, *span)?;
            let index = local_for(locals, *index, *span)?;
            if matches!(instruction, Instruction::SliceInit { .. }) {
                body.instruction(&Wasm::LocalGet(dst));
            }
            body.instruction(&Wasm::LocalGet(local_for(locals, *base, *span)?));
            if matches!(value_type(function, *base, *span)?, Type::Slice { .. }) {
                body.instruction(&Wasm::I32Load(mem_arg(2)));
            }
            body.instruction(&Wasm::LocalGet(index));
            body.instruction(&Wasm::I32Const(*elem_size as i32));
            body.instruction(&Wasm::I32Mul);
            body.instruction(&Wasm::I32Add);
            if let Instruction::SliceInit { end, .. } = instruction {
                body.instruction(&Wasm::I32Store(mem_arg(2)));
                body.instruction(&Wasm::LocalGet(dst));
                body.instruction(&Wasm::LocalGet(local_for(locals, *end, *span)?));
                body.instruction(&Wasm::LocalGet(index));
                body.instruction(&Wasm::I32Sub);
                body.instruction(&Wasm::I32Store(mem_arg_offset(2, 4)));
            } else {
                body.instruction(&Wasm::LocalSet(dst));
            }
        }
        Instruction::FieldAddr {
            dst,
            base,
            offset,
            span,
            ..
        } => {
            body.instruction(&Wasm::LocalGet(local_for(locals, *base, *span)?));
            body.instruction(&Wasm::I32Const(*offset as i32));
            body.instruction(&Wasm::I32Add);
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::AddressOf { dst, ptr, span } => {
            body.instruction(&Wasm::LocalGet(local_for(locals, *ptr, *span)?));
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::Load { dst, ptr, span } => {
            body.instruction(&Wasm::LocalGet(local_for(locals, *ptr, *span)?));
            let ty = value_type(function, *dst, *span)?;
            if !ty.is_aggregate() {
                body.instruction(&memory_load(ty, *span)?);
            }
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::Store { ptr, value, span } => {
            body.instruction(&Wasm::LocalGet(local_for(locals, *ptr, *span)?));
            body.instruction(&Wasm::LocalGet(local_for(locals, *value, *span)?));
            let ty = value_type(function, *value, *span)?;
            if ty.is_aggregate() {
                emit_copy(body, ty, program, *span)?;
            } else {
                body.instruction(&memory_store(ty, *span)?);
            }
        }
        Instruction::Constant { dst, value, span } => {
            let ty = value_type(function, *dst, *span)?;
            let encoded = match (value, ty) {
                (Constant::Integer(value), Type::I64) => Wasm::I64Const(*value),
                (Constant::Integer(value), Type::I32 | Type::U8 | Type::Usize) => {
                    Wasm::I32Const(*value as i32)
                }
                (Constant::Boolean(value), Type::Bool) => Wasm::I32Const(i32::from(*value)),
                (Constant::FloatBits(bits), Type::F64) => {
                    Wasm::F64Const(f64::from_bits(*bits).into())
                }
                _ => {
                    return Err(backend_error(
                        "E4104",
                        "constant does not match its WebAssembly type",
                        *span,
                    ));
                }
            };
            body.instruction(&encoded);
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::Assign { dst, source, span } => {
            body.instruction(&Wasm::LocalGet(local_for(locals, *source, *span)?));
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::UnaryOp {
            dst,
            operator,
            operand,
            span,
        } => {
            let ty = value_type(function, *operand, *span)?;
            match (operator, ty) {
                (UnaryOperator::Negate, Type::I32) => {
                    body.instruction(&Wasm::I32Const(0));
                    body.instruction(&Wasm::LocalGet(local_for(locals, *operand, *span)?));
                    body.instruction(&Wasm::I32Sub);
                }
                (UnaryOperator::Negate, Type::I64) => {
                    body.instruction(&Wasm::I64Const(0));
                    body.instruction(&Wasm::LocalGet(local_for(locals, *operand, *span)?));
                    body.instruction(&Wasm::I64Sub);
                }
                (UnaryOperator::Negate, Type::F64) => {
                    body.instruction(&Wasm::LocalGet(local_for(locals, *operand, *span)?));
                    body.instruction(&Wasm::F64Neg);
                }
                (UnaryOperator::Not, Type::Bool) => {
                    body.instruction(&Wasm::LocalGet(local_for(locals, *operand, *span)?));
                    body.instruction(&Wasm::I32Eqz);
                }
                _ => {
                    return Err(backend_error(
                        "E4104",
                        format!("unsupported unary operation on {ty}"),
                        *span,
                    ));
                }
            }
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::BinaryOp {
            dst,
            operator,
            left,
            right,
            span,
        } => {
            let ty = value_type(function, *left, *span)?;
            body.instruction(&Wasm::LocalGet(local_for(locals, *left, *span)?));
            body.instruction(&Wasm::LocalGet(local_for(locals, *right, *span)?));
            let operation = binary_instruction(*operator, ty).ok_or_else(|| {
                backend_error(
                    "E4104",
                    format!("unsupported binary operation on {ty}"),
                    *span,
                )
            })?;
            body.instruction(&operation);
            if ty == Type::U8
                && matches!(
                    operator,
                    BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply
                )
            {
                body.instruction(&Wasm::I32Const(255));
                body.instruction(&Wasm::I32And);
            }
            body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
        }
        Instruction::Call {
            dst,
            callee,
            arguments,
            span,
        } => {
            let struct_result =
                dst.filter(|dst| value_type(function, *dst, *span).is_ok_and(Type::is_aggregate));
            if let Some(dst) = struct_result {
                emit_slot_address(body, slots, dst, frame_base, *span)?;
            }
            let callee_function = program
                .function(*callee)
                .ok_or_else(|| backend_error("E4103", "missing call target", *span))?;
            for (argument_index, argument) in arguments.iter().enumerate() {
                if matches!(
                    callee_function
                        .parameters
                        .get(argument_index)
                        .and_then(|value| callee_function.values.get(value.0 as usize)),
                    Some(Type::Capability(_))
                ) {
                    continue;
                }
                body.instruction(&Wasm::LocalGet(local_for(locals, *argument, *span)?));
            }
            let index = import_count.checked_add(callee.0).ok_or_else(|| {
                backend_error("E4103", "WebAssembly function index overflow", *span)
            })?;
            body.instruction(&Wasm::Call(index));
            if let Some(dst) = struct_result {
                emit_slot_address(body, slots, dst, frame_base, *span)?;
                body.instruction(&Wasm::LocalSet(local_for(locals, dst, *span)?));
            } else if let Some(dst) = dst {
                body.instruction(&Wasm::LocalSet(local_for(locals, *dst, *span)?));
            }
        }
    }
    Ok(())
}

fn frame_layout(
    function: &MirFunction,
    program: &MirProgram,
) -> Result<(HashMap<ValueId, u32>, u32), Diagnostic> {
    let layout = steel_mir::shadow_stack::frame_layout(function, program)?;
    if layout.size > STACK_SIZE {
        return Err(backend_error(
            "E4104",
            "stack frame exceeds the WASI shadow stack",
            function.span,
        ));
    }
    Ok((layout.slots, layout.size))
}

fn emit_intrinsic(
    function: &MirFunction,
    intrinsic: steel_hir::Intrinsic,
    write_import: Option<u32>,
    clock_import: Option<u32>,
) -> Result<Function, Diagnostic> {
    let span = function.span;
    let physical_parameters = match intrinsic {
        steel_hir::Intrinsic::WasiWriteByte => 1,
        steel_hir::Intrinsic::WasiClockNow => 0,
    };
    let frame_local = physical_parameters;
    let mut body = Function::new([(1, ValType::I32)]);
    body.instruction(&Wasm::GlobalGet(0));
    body.instruction(&Wasm::I32Const(16));
    body.instruction(&Wasm::I32LtU);
    body.instruction(&Wasm::If(BlockType::Empty));
    body.instruction(&Wasm::Unreachable);
    body.instruction(&Wasm::End);
    body.instruction(&Wasm::GlobalGet(0));
    body.instruction(&Wasm::I32Const(16));
    body.instruction(&Wasm::I32Sub);
    body.instruction(&Wasm::LocalTee(frame_local));
    body.instruction(&Wasm::GlobalSet(0));
    match intrinsic {
        steel_hir::Intrinsic::WasiWriteByte => {
            let import = write_import
                .ok_or_else(|| backend_error("E4104", "missing fd_write import", span))?;
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::I32Const(8));
            body.instruction(&Wasm::I32Add);
            body.instruction(&Wasm::I32Store(mem_arg(2)));
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::I32Const(1));
            body.instruction(&Wasm::I32Store(mem_arg_offset(2, 4)));
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::I32Const(8));
            body.instruction(&Wasm::I32Add);
            body.instruction(&Wasm::LocalGet(0));
            body.instruction(&Wasm::I32Store8(mem_arg(0)));
            body.instruction(&Wasm::I32Const(1));
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::I32Const(1));
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::I32Const(12));
            body.instruction(&Wasm::I32Add);
            body.instruction(&Wasm::Call(import));
        }
        steel_hir::Intrinsic::WasiClockNow => {
            let import = clock_import
                .ok_or_else(|| backend_error("E4104", "missing clock_time_get import", span))?;
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::I64Const(0));
            body.instruction(&Wasm::I64Store(mem_arg(3)));
            body.instruction(&Wasm::I32Const(0));
            body.instruction(&Wasm::I64Const(1));
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::Call(import));
            body.instruction(&Wasm::Drop);
            body.instruction(&Wasm::LocalGet(frame_local));
            body.instruction(&Wasm::I64Load(mem_arg(3)));
        }
    }
    body.instruction(&Wasm::LocalGet(frame_local));
    body.instruction(&Wasm::I32Const(16));
    body.instruction(&Wasm::I32Add);
    body.instruction(&Wasm::GlobalSet(0));
    body.instruction(&Wasm::End);
    Ok(body)
}

fn emit_slot_address(
    body: &mut Function,
    slots: &HashMap<ValueId, u32>,
    dst: ValueId,
    frame_base: u32,
    span: Span,
) -> Result<(), Diagnostic> {
    let offset = slots
        .get(&dst)
        .copied()
        .ok_or_else(|| backend_error("E4104", "missing shadow stack slot", span))?;
    body.instruction(&Wasm::LocalGet(frame_base));
    body.instruction(&Wasm::I32Const(offset as i32));
    body.instruction(&Wasm::I32Add);
    Ok(())
}

fn mem_arg(align: u32) -> MemArg {
    MemArg {
        offset: 0,
        align,
        target: wasm_encoder::MemArgTarget::Memory(0),
        ordering: None,
    }
}

fn mem_arg_offset(align: u32, offset: u64) -> MemArg {
    MemArg {
        offset,
        ..mem_arg(align)
    }
}
fn memory_load(ty: Type, span: Span) -> Result<Wasm<'static>, Diagnostic> {
    Ok(match ty {
        Type::Bool | Type::U8 => Wasm::I32Load8U(mem_arg(0)),
        Type::I32 | Type::Usize | Type::Ref { .. } => Wasm::I32Load(mem_arg(2)),
        Type::I64 => Wasm::I64Load(mem_arg(3)),
        Type::F64 => Wasm::F64Load(mem_arg(3)),
        _ => {
            return Err(backend_error(
                "E4104",
                format!("unsupported memory load {ty}"),
                span,
            ));
        }
    })
}
fn memory_store(ty: Type, span: Span) -> Result<Wasm<'static>, Diagnostic> {
    Ok(match ty {
        Type::Bool | Type::U8 => Wasm::I32Store8(mem_arg(0)),
        Type::I32 | Type::Usize | Type::Ref { .. } => Wasm::I32Store(mem_arg(2)),
        Type::I64 => Wasm::I64Store(mem_arg(3)),
        Type::F64 => Wasm::F64Store(mem_arg(3)),
        _ => {
            return Err(backend_error(
                "E4104",
                format!("unsupported memory store {ty}"),
                span,
            ));
        }
    })
}
fn emit_copy(
    body: &mut Function,
    ty: Type,
    program: &MirProgram,
    span: Span,
) -> Result<(), Diagnostic> {
    let (size, _) = steel_mir::type_layout(ty, program)
        .ok_or_else(|| backend_error("E4104", "missing aggregate layout", span))?;
    body.instruction(&Wasm::I32Const(size as i32));
    body.instruction(&Wasm::MemoryCopy {
        src_mem: 0,
        dst_mem: 0,
    });
    Ok(())
}

fn emit_edge(
    body: &mut Function,
    function: &MirFunction,
    locals: &[Option<u32>],
    scratch: &HashMap<ValueId, u32>,
    pc: u32,
    target: BlockId,
    arguments: &[ValueId],
    depth: u32,
) -> Result<(), Diagnostic> {
    let block = function.blocks.get(target.0 as usize).ok_or_else(|| {
        backend_error(
            "E4103",
            format!("missing WebAssembly target bb{}", target.0),
            function.span,
        )
    })?;
    if block.parameters.len() != arguments.len() {
        return Err(backend_error(
            "E4103",
            "WebAssembly edge argument count mismatch",
            function.span,
        ));
    }
    for (argument, parameter) in arguments.iter().zip(&block.parameters) {
        let temporary = scratch.get(parameter).copied().ok_or_else(|| {
            backend_error("E4103", "missing WebAssembly edge temporary", function.span)
        })?;
        body.instruction(&Wasm::LocalGet(local_for(
            locals,
            *argument,
            function.span,
        )?));
        body.instruction(&Wasm::LocalSet(temporary));
    }
    for parameter in &block.parameters {
        let temporary = scratch.get(parameter).copied().ok_or_else(|| {
            backend_error("E4103", "missing WebAssembly edge temporary", function.span)
        })?;
        body.instruction(&Wasm::LocalGet(temporary));
        body.instruction(&Wasm::LocalSet(local_for(
            locals,
            *parameter,
            function.span,
        )?));
    }
    body.instruction(&Wasm::I32Const(target.0 as i32));
    body.instruction(&Wasm::LocalSet(pc));
    body.instruction(&Wasm::Br(depth));
    Ok(())
}

fn binary_instruction(operator: BinaryOperator, ty: Type) -> Option<Wasm<'static>> {
    use BinaryOperator as B;
    let instruction = match ty {
        Type::I32 => match operator {
            B::Add => Wasm::I32Add,
            B::Subtract => Wasm::I32Sub,
            B::Multiply => Wasm::I32Mul,
            B::Divide => Wasm::I32DivS,
            B::Remainder => Wasm::I32RemS,
            B::Equal => Wasm::I32Eq,
            B::NotEqual => Wasm::I32Ne,
            B::Less => Wasm::I32LtS,
            B::LessEqual => Wasm::I32LeS,
            B::Greater => Wasm::I32GtS,
            B::GreaterEqual => Wasm::I32GeS,
            _ => return None,
        },
        Type::U8 | Type::Usize | Type::Bool => match operator {
            B::Add => Wasm::I32Add,
            B::Subtract => Wasm::I32Sub,
            B::Multiply => Wasm::I32Mul,
            B::Divide => Wasm::I32DivU,
            B::Remainder => Wasm::I32RemU,
            B::Equal => Wasm::I32Eq,
            B::NotEqual => Wasm::I32Ne,
            B::Less => Wasm::I32LtU,
            B::LessEqual => Wasm::I32LeU,
            B::Greater => Wasm::I32GtU,
            B::GreaterEqual => Wasm::I32GeU,
            B::And => Wasm::I32And,
            B::Or => Wasm::I32Or,
        },
        Type::I64 => match operator {
            B::Add => Wasm::I64Add,
            B::Subtract => Wasm::I64Sub,
            B::Multiply => Wasm::I64Mul,
            B::Divide => Wasm::I64DivS,
            B::Remainder => Wasm::I64RemS,
            B::Equal => Wasm::I64Eq,
            B::NotEqual => Wasm::I64Ne,
            B::Less => Wasm::I64LtS,
            B::LessEqual => Wasm::I64LeS,
            B::Greater => Wasm::I64GtS,
            B::GreaterEqual => Wasm::I64GeS,
            _ => return None,
        },
        Type::F64 => match operator {
            B::Add => Wasm::F64Add,
            B::Subtract => Wasm::F64Sub,
            B::Multiply => Wasm::F64Mul,
            B::Divide => Wasm::F64Div,
            B::Remainder => return None,
            B::Equal => Wasm::F64Eq,
            B::NotEqual => Wasm::F64Ne,
            B::Less => Wasm::F64Lt,
            B::LessEqual => Wasm::F64Le,
            B::Greater => Wasm::F64Gt,
            B::GreaterEqual => Wasm::F64Ge,
            _ => return None,
        },
        _ => return None,
    };
    Some(instruction)
}

fn wasm_type(ty: Type) -> Option<ValType> {
    match ty {
        Type::I32
        | Type::U8
        | Type::Usize
        | Type::Bool
        | Type::Struct(_)
        | Type::Enum(_)
        | Type::Array { .. }
        | Type::Slice { .. }
        | Type::Ref { .. }
        | Type::Address => Some(ValType::I32),
        Type::I64 => Some(ValType::I64),
        Type::F64 => Some(ValType::F64),
        Type::Void | Type::Capability(_) | Type::Function(_) | Type::Error | Type::Never => None,
    }
}

fn wasm_result_types(ty: Type, span: Span) -> Result<Vec<ValType>, Diagnostic> {
    if ty == Type::Void || ty.is_aggregate() {
        Ok(Vec::new())
    } else {
        wasm_type(ty).map(|ty| vec![ty]).ok_or_else(|| {
            backend_error(
                "E4104",
                format!("WebAssembly does not support return type {ty}"),
                span,
            )
        })
    }
}

fn wasm_value_type(function: &MirFunction, value: ValueId) -> Result<ValType, Diagnostic> {
    let ty = value_type(function, value, function.span)?;
    wasm_type(ty).ok_or_else(|| {
        backend_error(
            "E4104",
            format!("WebAssembly does not support value type {ty}"),
            function.span,
        )
    })
}

fn value_type(function: &MirFunction, value: ValueId, span: Span) -> Result<Type, Diagnostic> {
    function
        .values
        .get(value.0 as usize)
        .copied()
        .ok_or_else(|| {
            backend_error(
                "E4103",
                format!("MIR value %v{} has no type", value.0),
                span,
            )
        })
}

fn local_for(locals: &[Option<u32>], value: ValueId, span: Span) -> Result<u32, Diagnostic> {
    locals
        .get(value.0 as usize)
        .copied()
        .flatten()
        .ok_or_else(|| {
            backend_error(
                "E4103",
                format!("MIR value %v{} has no WebAssembly local", value.0),
                span,
            )
        })
}

fn set_local(
    locals: &mut [Option<u32>],
    value: ValueId,
    local: u32,
    span: Span,
) -> Result<(), Diagnostic> {
    let slot = locals.get_mut(value.0 as usize).ok_or_else(|| {
        backend_error(
            "E4103",
            format!("MIR value %v{} is out of range", value.0),
            span,
        )
    })?;
    *slot = Some(local);
    Ok(())
}

fn group_local_types(types: &[ValType]) -> Vec<(u32, ValType)> {
    let mut groups: Vec<(u32, ValType)> = Vec::new();
    for ty in types {
        if let Some((count, previous)) = groups.last_mut() {
            if previous == ty {
                *count = count.saturating_add(1);
                continue;
            }
        }
        groups.push((1, *ty));
    }
    groups
}
