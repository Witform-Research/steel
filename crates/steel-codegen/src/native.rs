use std::collections::HashMap;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    self, AbiParam, BlockArg, InstBuilder, MemFlagsData, TrapCode, Value, types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};
use cranelift_object::{ObjectBuilder, ObjectModule};
use steel_ast::{BinaryOperator, UnaryOperator};
use steel_mir::{
    BasicBlock, BlockId, Constant, Instruction, MirFunction, MirProgram, Terminator, ValueId,
};
use steel_span::{Diagnostic, Interner, Span};
use steel_types::Type;
use target_lexicon::{PointerWidth, Triple};

use crate::{CodegenOptions, OptimizationLevel, backend_error};

mod fast;
pub(super) use fast::plans;

pub(super) fn emit_object(
    program: &MirProgram,
    interner: &Interner,
    options: &CodegenOptions,
    helper: Option<steel_hir::DefId>,
    plans: &HashMap<steel_hir::DefId, fast::Plan>,
    avx2: bool,
    instrument: bool,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let span = program
        .functions
        .first()
        .map_or(Span::default(), |function| function.span);
    let triple = Triple::host();
    let pointer_width = triple.pointer_width().map_err(|_| {
        vec![backend_error(
            "E4001",
            "cannot determine native pointer width",
            span,
        )]
    })?;
    let mut flags_builder = settings::builder();
    let opt_level = match options.opt_level {
        OptimizationLevel::O0 => "none",
        OptimizationLevel::O1 | OptimizationLevel::O2 => "speed",
        OptimizationLevel::O3 => "speed",
    };
    flags_builder.set("opt_level", opt_level).map_err(|error| {
        vec![backend_error(
            "E4002",
            format!("invalid Cranelift optimization setting: {error}"),
            span,
        )]
    })?;
    let flags = settings::Flags::new(flags_builder);
    let isa_builder = cranelift_codegen::isa::lookup(triple).map_err(|error| {
        vec![backend_error(
            "E4003",
            format!("native ISA is unavailable: {error}"),
            span,
        )]
    })?;
    let isa = isa_builder.finish(flags).map_err(|error| {
        vec![backend_error(
            "E4003",
            format!("cannot configure native ISA: {error}"),
            span,
        )]
    })?;
    let module_name = options
        .output_path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("steel");
    let object_builder =
        ObjectBuilder::new(isa, module_name, default_libcall_names()).map_err(|error| {
            vec![backend_error(
                "E4004",
                format!("cannot initialize native object backend: {error}"),
                span,
            )]
        })?;
    let mut module = ObjectModule::new(object_builder);
    let void_main = program
        .functions
        .iter()
        .find(|function| {
            interner.resolve(function.name) == Some("main")
                && function.parameters.iter().all(|value| {
                    function
                        .values
                        .get(value.0 as usize)
                        .is_some_and(|ty| matches!(ty, Type::Capability(_)))
                })
                && function.return_type == Type::Void
        })
        .map(|function| function.def_id);
    let mut main_body_name = "__steel_main_body".to_owned();
    while program
        .functions
        .iter()
        .any(|function| interner.resolve(function.name) == Some(&main_body_name))
    {
        main_body_name.push('_');
    }
    let signatures = declare_functions(
        program,
        interner,
        &mut module,
        pointer_width,
        helper,
        void_main,
        &main_body_name,
    )?;

    let recorder = if instrument {
        let name = "__steel_profile_v1";
        if program
            .functions
            .iter()
            .any(|f| interner.resolve(f.name) == Some(name))
        {
            return Err(vec![backend_error(
                "E4018",
                "profile recorder symbol is reserved during instrumentation",
                span,
            )]);
        }
        if !plans.values().any(|p| p.probe().is_some()) {
            return Err(vec![backend_error(
                "E4018",
                "no dynamic reductions to instrument",
                span,
            )]);
        }
        let mut sig = module.make_signature();
        sig.params.extend([AbiParam::new(types::I64); 3]);
        Some(
            module
                .declare_function(name, Linkage::Import, &sig)
                .map_err(|e| vec![backend_error("E4018", e.to_string(), span)])?,
        )
    } else {
        None
    };
    for function in &program.functions {
        let Some(func_id) = signatures.get(&function.def_id).copied() else {
            return Err(vec![backend_error(
                "E4005",
                format!("function {} has no native declaration", function.def_id.0),
                function.span,
            )]);
        };
        let plan = plans.get(&function.def_id);
        let probe = recorder.and_then(|recorder| {
            let (index, descriptor) = plan?.probe()?;
            Some(Probe {
                recorder,
                index,
                descriptor,
                name: interner.resolve(function.name)?,
            })
        });
        // Training executes the original calls, including nested reductions.
        let plan = plan.filter(|_| probe.is_none());
        if let Some(plan) = plan
            && let Some(code) = plan.leaf(avx2, function.span)?
        {
            // Avoid padding a one-instruction body to a full vector boundary.
            let alignment = match code.len() {
                0..=8 => 8,
                9..=32 => 16,
                _ => 32,
            };
            module
                .define_function_bytes(func_id, alignment, &code, &[])
                .map_err(|err| {
                    vec![backend_error(
                        "E4006",
                        format!("cannot emit native leaf function: {err}"),
                        function.span,
                    )]
                })?;
            continue;
        }
        let mut context = module.make_context();
        context.func.signature = module
            .declarations()
            .get_function_decl(func_id)
            .signature
            .clone();
        context.func.name = ir::UserFuncName::user(0, func_id.as_u32());
        let mut builder_context = FunctionBuilderContext::new();
        if let Some(plan) = plan {
            plan.emit(
                &mut context,
                &mut builder_context,
                &mut module,
                function.span,
            )
            .map_err(|err| vec![*err])?;
        } else if let Err(diagnostic) = define_function(
            function,
            program,
            &signatures,
            &mut module,
            &mut context,
            &mut builder_context,
            FunctionOptions {
                pointer_width,
                probe,
            },
        ) {
            return Err(vec![diagnostic]);
        }
        module
            .define_function(func_id, &mut context)
            .map_err(|error| {
                vec![backend_error(
                    "E4006",
                    format!("native code generation failed: {error}"),
                    function.span,
                )]
            })?;
        module.clear_context(&mut context);
    }

    if let Some(main_id) = void_main {
        let body = signatures.get(&main_id).copied().ok_or_else(|| {
            vec![backend_error(
                "E4005",
                "missing native main declaration",
                span,
            )]
        })?;
        define_main_wrapper(&mut module, body, span)?;
    }

    module.finish().emit().map_err(|error| {
        vec![backend_error(
            "E4007",
            format!("cannot write native object: {error}"),
            span,
        )]
    })
}

fn define_main_wrapper(
    module: &mut ObjectModule,
    body: FuncId,
    span: Span,
) -> Result<(), Vec<Diagnostic>> {
    let mut signature = module.make_signature();
    signature.returns.push(AbiParam::new(types::I32));
    let wrapper = module
        .declare_function("main", Linkage::Export, &signature)
        .map_err(|error| {
            vec![backend_error(
                "E4005",
                format!("cannot declare native entry point: {error}"),
                span,
            )]
        })?;
    let mut context = module.make_context();
    context.func.signature = signature;
    context.func.name = ir::UserFuncName::user(0, wrapper.as_u32());
    let mut builder_context = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let callee = module.declare_func_in_func(body, builder.func);
    builder.ins().call(callee, &[]);
    let zero = builder.ins().iconst(types::I32, 0);
    builder.ins().return_(&[zero]);
    builder.seal_all_blocks();
    builder.finalize(module.target_config());
    module
        .define_function(wrapper, &mut context)
        .map_err(|error| {
            vec![backend_error(
                "E4006",
                format!("native entry point generation failed: {error}"),
                span,
            )]
        })?;
    module.clear_context(&mut context);
    Ok(())
}

fn declare_functions(
    program: &MirProgram,
    interner: &Interner,
    module: &mut ObjectModule,
    pointer_width: PointerWidth,
    helper: Option<steel_hir::DefId>,
    void_main: Option<steel_hir::DefId>,
    main_body_name: &str,
) -> Result<HashMap<steel_hir::DefId, FuncId>, Vec<Diagnostic>> {
    let mut declarations = HashMap::new();
    for (index, function) in program.functions.iter().enumerate() {
        if function.def_id.0 as usize != index {
            return Err(vec![backend_error(
                "E4005",
                "MIR function IDs must be dense and ordered for native code generation",
                function.span,
            )]);
        }
        let mut signature = module.make_signature();
        if function.return_type.is_aggregate() {
            signature.params.push(AbiParam::new(
                native_type(Type::Address, pointer_width).ok_or_else(|| {
                    vec![backend_error(
                        "E4008",
                        "unsupported pointer width",
                        function.span,
                    )]
                })?,
            ));
        }
        for parameter in &function.parameters {
            let Some(ty) = function.values.get(parameter.0 as usize).copied() else {
                return Err(vec![backend_error(
                    "E4005",
                    format!("parameter value %v{} has no type", parameter.0),
                    function.span,
                )]);
            };
            if let Some(native_ty) = native_type(ty, pointer_width) {
                signature.params.push(AbiParam::new(native_ty));
            } else if !matches!(ty, Type::Capability(_)) {
                return Err(vec![backend_error(
                    "E4008",
                    format!("native target does not support `{ty}`"),
                    function.span,
                )]);
            }
        }
        if function.return_type != Type::Void && !function.return_type.is_aggregate() {
            let result = native_type(function.return_type, pointer_width).ok_or_else(|| {
                vec![backend_error(
                    "E4008",
                    format!("native target does not support `{}`", function.return_type),
                    function.span,
                )]
            })?;
            signature.returns.push(AbiParam::new(result));
        }
        let name = function
            .intrinsic
            .map_or_else(
                || interner.resolve(function.name),
                |intrinsic| Some(intrinsic.name()),
            )
            .ok_or_else(|| {
                vec![backend_error(
                    "E4005",
                    "function name has an invalid interned symbol",
                    function.span,
                )]
            })?;
        let linkage = if helper == Some(function.def_id)
            || void_main == Some(function.def_id)
            || function.intrinsic.is_some()
        {
            Linkage::Local
        } else {
            Linkage::Export
        };
        let native_name = if void_main == Some(function.def_id) {
            main_body_name
        } else {
            name
        };
        let func_id = module
            .declare_function(native_name, linkage, &signature)
            .map_err(|error| {
                vec![backend_error(
                    "E4005",
                    format!("cannot declare native function `{name}`: {error}"),
                    function.span,
                )]
            })?;
        declarations.insert(function.def_id, func_id);
    }
    Ok(declarations)
}

struct FunctionOptions<'a> {
    pointer_width: PointerWidth,
    probe: Option<Probe<'a>>,
}

struct Probe<'a> {
    recorder: FuncId,
    index: usize,
    descriptor: bool,
    name: &'a str,
}

fn record_length(
    module: &mut ObjectModule,
    builder: &mut FunctionBuilder<'_>,
    incoming: &[Value],
    Probe {
        recorder,
        index,
        descriptor,
        name,
    }: Probe<'_>,
) -> Result<(), String> {
    let arg = *incoming.get(index).ok_or("invalid profile argument")?;
    let count = if descriptor {
        builder.ins().load(types::I64, MemFlagsData::new(), arg, 8)
    } else {
        arg
    };
    // The callback sees only a read-only function name and the trip count.
    let data = module
        .declare_anonymous_data(false, false)
        .map_err(|e| e.to_string())?;
    let mut desc = cranelift_module::DataDescription::new();
    desc.define(name.as_bytes().into());
    module.define_data(data, &desc).map_err(|e| e.to_string())?;
    let global = module.declare_data_in_func(data, builder.func);
    let addr = builder.ins().symbol_value(types::I64, global);
    let size = builder.ins().iconst(types::I64, name.len() as i64);
    let callback = module.declare_func_in_func(recorder, builder.func);
    builder.ins().call(callback, &[addr, size, count]);
    Ok(())
}

fn define_function(
    function: &MirFunction,
    program: &MirProgram,
    declarations: &HashMap<steel_hir::DefId, FuncId>,
    module: &mut ObjectModule,
    context: &mut cranelift_codegen::Context,
    builder_context: &mut FunctionBuilderContext,
    FunctionOptions {
        pointer_width,
        probe,
    }: FunctionOptions<'_>,
) -> Result<(), Diagnostic> {
    let mut builder = FunctionBuilder::new(&mut context.func, builder_context);
    let prologue = builder.create_block();
    builder.append_block_params_for_function_params(prologue);
    let clif_blocks: Vec<_> = function
        .blocks
        .iter()
        .map(|_| builder.create_block())
        .collect();
    let mut values = vec![None; function.values.len()];

    for (index, block) in function.blocks.iter().enumerate() {
        let Some(clif_block) = clif_blocks.get(index).copied() else {
            return Err(backend_error(
                "E4010",
                "missing Cranelift block mapping",
                function.span,
            ));
        };
        for parameter in &block.parameters {
            let ty = value_type(function, *parameter)?;
            let Some(clif_type) = native_type(ty, pointer_width) else {
                if matches!(ty, Type::Capability(_)) {
                    continue;
                }
                return Err(backend_error(
                    "E4008",
                    format!("native target does not support `{ty}`"),
                    function.span,
                ));
            };
            builder.append_block_param(clif_block, clif_type);
        }
        let params = builder.block_params(clif_block).to_vec();
        for (value_id, value) in block
            .parameters
            .iter()
            .filter(|id| !matches!(value_type(function, **id), Ok(Type::Capability(_))))
            .zip(params)
        {
            set_value(&mut values, *value_id, value, function.span)?;
        }
    }
    let entry = clif_block(&clif_blocks, function.entry, function.span)?;
    let incoming = builder.block_params(prologue).to_vec();
    let return_ptr = if function.return_type.is_aggregate() {
        incoming.first().copied()
    } else {
        None
    };
    let arguments: Vec<_> = incoming
        .iter()
        .skip(usize::from(return_ptr.is_some()))
        .copied()
        .map(BlockArg::Value)
        .collect();
    builder.switch_to_block(prologue);
    if let Some(probe) = probe {
        record_length(module, &mut builder, &incoming, probe)
            .map_err(|e| backend_error("E4018", e, function.span))?;
    }
    builder.ins().jump(entry, &arguments);

    let order = reverse_postorder(function);
    for block_id in order {
        let Some(index) = clif_blocks.get(block_id.0 as usize).copied() else {
            return Err(backend_error(
                "E4010",
                "MIR block ID has no native block mapping",
                function.span,
            ));
        };
        let Some(block) = function.blocks.get(block_id.0 as usize) else {
            return Err(backend_error(
                "E4010",
                "MIR block ID is out of range",
                function.span,
            ));
        };
        builder.switch_to_block(index);
        for instruction in &block.instructions {
            emit_instruction(
                instruction,
                function,
                program,
                declarations,
                module,
                &mut builder,
                &mut values,
                pointer_width,
            )?;
        }
        emit_terminator(
            block,
            function,
            program,
            return_ptr,
            &clif_blocks,
            &values,
            &mut builder,
            pointer_width,
        )?;
    }
    builder.seal_all_blocks();
    builder.finalize(module.target_config());
    Ok(())
}

fn emit_instruction(
    instruction: &Instruction,
    function: &MirFunction,
    program: &MirProgram,
    declarations: &HashMap<steel_hir::DefId, FuncId>,
    module: &mut ObjectModule,
    builder: &mut FunctionBuilder<'_>,
    values: &mut [Option<Value>],
    pointer_width: PointerWidth,
) -> Result<(), Diagnostic> {
    match instruction {
        Instruction::StackSlot {
            dst,
            size,
            align,
            span,
            ..
        } => {
            if !align.is_power_of_two() {
                return Err(backend_error("E4013", "invalid stack alignment", *span));
            }
            let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
                ir::StackSlotKind::ExplicitSlot,
                (*size).max(1),
                align.trailing_zeros() as u8,
            ));
            let pointer = native_type(Type::Address, pointer_width)
                .ok_or_else(|| backend_error("E4013", "unsupported pointer width", *span))?;
            let address = builder.ins().stack_addr(pointer, slot, 0);
            set_value(values, *dst, address, *span)?;
        }
        Instruction::CountCast { dst, count, span } => {
            let source = get_value(values, *count, *span)?;
            let ty = native_type(value_type(function, *dst)?, pointer_width)
                .ok_or_else(|| backend_error("E4013", "invalid count type", *span))?;
            let width = builder.func.dfg.value_type(source).bits();
            let v = match ty.bits().cmp(&width) {
                std::cmp::Ordering::Less => builder.ins().ireduce(ty, source),
                std::cmp::Ordering::Greater => builder.ins().uextend(ty, source),
                std::cmp::Ordering::Equal => source,
            };
            set_value(values, *dst, v, *span)?;
        }
        Instruction::IndexCast { dst, index, span } => {
            let value = get_value(values, *index, *span)?;
            let value = if pointer_width == PointerWidth::U64 {
                builder.ins().uextend(types::I64, value)
            } else {
                value
            };
            set_value(values, *dst, value, *span)?;
        }
        Instruction::SliceLen { dst, base, span } => {
            let pointer = native_type(Type::Address, pointer_width)
                .ok_or_else(|| backend_error("E4013", "unsupported pointer width", *span))?;
            let address = get_value(values, *base, *span)?;
            let len = builder.ins().load(
                pointer,
                MemFlagsData::new(),
                address,
                pointer.bytes() as i32,
            );
            set_value(values, *dst, len, *span)?;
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
            let pointer = native_type(Type::Address, pointer_width)
                .ok_or_else(|| backend_error("E4013", "unsupported pointer width", *span))?;
            let address = get_value(values, *base, *span)?;
            let data = if matches!(value_type(function, *base)?, Type::Slice { .. }) {
                builder.ins().load(pointer, MemFlagsData::new(), address, 0)
            } else {
                address
            };
            let index = get_value(values, *index, *span)?;
            let stride = builder.ins().iconst(pointer, i64::from(*elem_size));
            let offset = builder.ins().imul(index, stride);
            let address = builder.ins().iadd(data, offset);
            if let Instruction::SliceInit { end, .. } = instruction {
                let descriptor = get_value(values, *dst, *span)?;
                let length = builder.ins().isub(get_value(values, *end, *span)?, index);
                builder
                    .ins()
                    .store(MemFlagsData::new(), address, descriptor, 0);
                builder.ins().store(
                    MemFlagsData::new(),
                    length,
                    descriptor,
                    pointer.bytes() as i32,
                );
            } else {
                set_value(values, *dst, address, *span)?;
            }
        }
        Instruction::FieldAddr {
            dst,
            base,
            offset,
            span,
            ..
        } => {
            let base = get_value(values, *base, *span)?;
            let address = builder.ins().iadd_imm_u(base, i64::from(*offset));
            set_value(values, *dst, address, *span)?;
        }
        Instruction::AddressOf { dst, ptr, span } => {
            let address = get_value(values, *ptr, *span)?;
            set_value(values, *dst, address, *span)?;
        }
        Instruction::Load { dst, ptr, span } => {
            let address = get_value(values, *ptr, *span)?;
            let ty = value_type(function, *dst)?;
            let value = if ty.is_aggregate() {
                address
            } else {
                let clif_ty = native_type(ty, pointer_width)
                    .ok_or_else(|| backend_error("E4013", "unsupported load type", *span))?;
                builder
                    .ins()
                    .load(clif_ty, MemFlagsData::new().with_aligned(true), address, 0)
            };
            set_value(values, *dst, value, *span)?;
        }
        Instruction::Store { ptr, value, span } => {
            let address = get_value(values, *ptr, *span)?;
            let source = get_value(values, *value, *span)?;
            let ty = value_type(function, *value)?;
            if ty.is_aggregate() {
                copy_aggregate(builder, address, source, ty, program, pointer_width, *span)?;
            } else {
                builder
                    .ins()
                    .store(MemFlagsData::new().with_aligned(true), source, address, 0);
            }
        }
        Instruction::Constant { dst, value, span } => {
            let ty = value_type(function, *dst)?;
            let clif_type = native_type(ty, pointer_width).ok_or_else(|| {
                backend_error(
                    "E4008",
                    format!("native target does not support `{ty}`"),
                    *span,
                )
            })?;
            let value = match value {
                Constant::Integer(value) => builder.ins().iconst(clif_type, *value),
                Constant::Boolean(value) => builder.ins().iconst(clif_type, i64::from(*value)),
                Constant::FloatBits(bits) if ty == Type::F64 => {
                    builder.ins().f64const(f64::from_bits(*bits))
                }
                Constant::FloatBits(_) => {
                    return Err(backend_error(
                        "E4008",
                        "floating constant has a non-f64 MIR type",
                        *span,
                    ));
                }
            };
            set_value(values, *dst, value, *span)?;
        }
        Instruction::Assign { dst, source, span } => {
            let source = get_value(values, *source, *span)?;
            set_value(values, *dst, source, *span)?;
        }
        Instruction::UnaryOp {
            dst,
            operator,
            operand,
            span,
        } => {
            let operand_value = get_value(values, *operand, *span)?;
            let operand_type = value_type(function, *operand)?;
            let result = match (operator, operand_type) {
                (UnaryOperator::Negate, Type::F64) => builder.ins().fneg(operand_value),
                (UnaryOperator::Negate, _) => builder.ins().ineg(operand_value),
                (UnaryOperator::Not, _) => {
                    let zero = builder.ins().iconst(
                        operand_value_type(function, *operand, pointer_width, *span)?,
                        0,
                    );
                    let condition = builder.ins().icmp(IntCC::Equal, operand_value, zero);
                    boolean_value(
                        builder,
                        condition,
                        native_type(Type::Bool, pointer_width).unwrap_or(types::I8),
                    )
                }
            };
            set_value(values, *dst, result, *span)?;
        }
        Instruction::BinaryOp {
            dst,
            operator,
            left,
            right,
            span,
        } => {
            let left_value = get_value(values, *left, *span)?;
            let right_value = get_value(values, *right, *span)?;
            let operand_type = value_type(function, *left)?;
            let result_type = value_type(function, *dst)?;
            let result = emit_binary(
                builder,
                *operator,
                left_value,
                right_value,
                operand_type,
                result_type,
                pointer_width,
                *span,
            )?;
            set_value(values, *dst, result, *span)?;
        }
        Instruction::Call {
            dst,
            callee,
            arguments,
            span,
        } => {
            let callee_func = declarations.get(callee).copied().ok_or_else(|| {
                backend_error(
                    "E4009",
                    format!("call targets missing function {}", callee.0),
                    *span,
                )
            })?;
            let callee_definition = program
                .function(*callee)
                .ok_or_else(|| backend_error("E4009", "missing call target", *span))?;
            let mut arguments = arguments
                .iter()
                .filter(|argument| {
                    !matches!(
                        value_type(callee_definition, **argument),
                        Ok(Type::Capability(_))
                    )
                })
                .map(|argument| get_value(values, *argument, *span))
                .collect::<Result<Vec<_>, _>>()?;
            let result_slot = if let Some(dst) =
                dst.filter(|dst| value_type(function, *dst).is_ok_and(Type::is_aggregate))
            {
                let ty = value_type(function, dst)?;
                let (size, align) = steel_mir::type_layout(ty, program)
                    .ok_or_else(|| backend_error("E4013", "missing aggregate layout", *span))?;
                let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
                    ir::StackSlotKind::ExplicitSlot,
                    size.max(1),
                    align.trailing_zeros() as u8,
                ));
                let pointer = native_type(Type::Address, pointer_width)
                    .ok_or_else(|| backend_error("E4013", "unsupported pointer width", *span))?;
                let address = builder.ins().stack_addr(pointer, slot, 0);
                arguments.insert(0, address);
                Some((dst, address))
            } else {
                None
            };
            let reference = module.declare_func_in_func(callee_func, builder.func);
            let call = builder.ins().call(reference, &arguments);
            if let Some((dst, address)) = result_slot {
                set_value(values, dst, address, *span)?;
            } else if let Some(dst) = dst {
                let result = builder.inst_results(call).first().copied().ok_or_else(|| {
                    backend_error("E4011", "non-void call produced no result", *span)
                })?;
                set_value(values, *dst, result, *span)?;
            }
        }
    }
    Ok(())
}

fn emit_binary(
    builder: &mut FunctionBuilder<'_>,
    operator: BinaryOperator,
    left: Value,
    right: Value,
    operand_type: Type,
    result_type: Type,
    pointer_width: PointerWidth,
    span: Span,
) -> Result<Value, Diagnostic> {
    let unsigned = matches!(operand_type, Type::U8 | Type::Usize);
    let value = match operator {
        BinaryOperator::Add if operand_type == Type::F64 => builder.ins().fadd(left, right),
        BinaryOperator::Subtract if operand_type == Type::F64 => builder.ins().fsub(left, right),
        BinaryOperator::Multiply if operand_type == Type::F64 => builder.ins().fmul(left, right),
        BinaryOperator::Add => builder.ins().iadd(left, right),
        BinaryOperator::Subtract => builder.ins().isub(left, right),
        BinaryOperator::Multiply => builder.ins().imul(left, right),
        BinaryOperator::Divide if operand_type == Type::F64 => builder.ins().fdiv(left, right),
        BinaryOperator::Remainder if operand_type == Type::F64 => {
            return Err(backend_error(
                "E4012",
                "native f64 remainder is not supported",
                span,
            ));
        }
        BinaryOperator::Divide if unsigned => builder.ins().udiv(left, right),
        BinaryOperator::Remainder if unsigned => builder.ins().urem(left, right),
        BinaryOperator::Divide => builder.ins().sdiv(left, right),
        BinaryOperator::Remainder => builder.ins().srem(left, right),
        BinaryOperator::And => builder.ins().band(left, right),
        BinaryOperator::Or => builder.ins().bor(left, right),
        BinaryOperator::Equal
        | BinaryOperator::NotEqual
        | BinaryOperator::Less
        | BinaryOperator::LessEqual
        | BinaryOperator::Greater
        | BinaryOperator::GreaterEqual => {
            let condition = if operand_type == Type::F64 {
                let code = match operator {
                    BinaryOperator::Equal => FloatCC::Equal,
                    BinaryOperator::NotEqual => FloatCC::NotEqual,
                    BinaryOperator::Less => FloatCC::LessThan,
                    BinaryOperator::LessEqual => FloatCC::LessThanOrEqual,
                    BinaryOperator::Greater => FloatCC::GreaterThan,
                    BinaryOperator::GreaterEqual => FloatCC::GreaterThanOrEqual,
                    _ => return Err(backend_error("E4012", "invalid float comparison", span)),
                };
                builder.ins().fcmp(code, left, right)
            } else {
                let code = match operator {
                    BinaryOperator::Equal => IntCC::Equal,
                    BinaryOperator::NotEqual => IntCC::NotEqual,
                    BinaryOperator::Less if unsigned => IntCC::UnsignedLessThan,
                    BinaryOperator::Less => IntCC::SignedLessThan,
                    BinaryOperator::LessEqual if unsigned => IntCC::UnsignedLessThanOrEqual,
                    BinaryOperator::LessEqual => IntCC::SignedLessThanOrEqual,
                    BinaryOperator::Greater if unsigned => IntCC::UnsignedGreaterThan,
                    BinaryOperator::Greater => IntCC::SignedGreaterThan,
                    BinaryOperator::GreaterEqual if unsigned => IntCC::UnsignedGreaterThanOrEqual,
                    BinaryOperator::GreaterEqual => IntCC::SignedGreaterThanOrEqual,
                    _ => return Err(backend_error("E4012", "invalid integer comparison", span)),
                };
                builder.ins().icmp(code, left, right)
            };
            boolean_value(
                builder,
                condition,
                native_type(result_type, pointer_width).ok_or_else(|| {
                    backend_error(
                        "E4008",
                        format!("native target does not support `{result_type}`"),
                        span,
                    )
                })?,
            )
        }
    };
    Ok(value)
}

fn emit_terminator(
    block: &BasicBlock,
    function: &MirFunction,
    program: &MirProgram,
    return_ptr: Option<Value>,
    clif_blocks: &[ir::Block],
    values: &[Option<Value>],
    builder: &mut FunctionBuilder<'_>,
    pointer_width: PointerWidth,
) -> Result<(), Diagnostic> {
    match &block.terminator {
        Terminator::Return(Some(value)) => {
            let value = get_value(values, *value, function.span)?;
            if let Some(destination) = return_ptr {
                copy_aggregate(
                    builder,
                    destination,
                    value,
                    function.return_type,
                    program,
                    pointer_width,
                    function.span,
                )?;
                builder.ins().return_(&[]);
            } else {
                builder.ins().return_(&[value]);
            }
        }
        Terminator::Return(None) => {
            builder.ins().return_(&[]);
        }
        Terminator::Goto { target, arguments } => {
            let target = clif_block(clif_blocks, *target, function.span)?;
            let arguments = arguments
                .iter()
                .map(|argument| get_value(values, *argument, function.span).map(BlockArg::Value))
                .collect::<Result<Vec<_>, _>>()?;
            builder.ins().jump(target, &arguments);
        }
        Terminator::Branch {
            condition,
            then_block,
            then_arguments,
            else_block,
            else_arguments,
        } => {
            let condition_id = *condition;
            let condition = get_value(values, condition_id, function.span)?;
            let zero = builder.ins().iconst(
                operand_value_type(function, condition_id, pointer_width, function.span)?,
                0,
            );
            let condition = builder.ins().icmp(IntCC::NotEqual, condition, zero);
            let then_block = clif_block(clif_blocks, *then_block, function.span)?;
            let else_block = clif_block(clif_blocks, *else_block, function.span)?;
            let then_arguments = then_arguments
                .iter()
                .map(|argument| get_value(values, *argument, function.span).map(BlockArg::Value))
                .collect::<Result<Vec<_>, _>>()?;
            let else_arguments = else_arguments
                .iter()
                .map(|argument| get_value(values, *argument, function.span).map(BlockArg::Value))
                .collect::<Result<Vec<_>, _>>()?;
            builder.ins().brif(
                condition,
                then_block,
                &then_arguments,
                else_block,
                &else_arguments,
            );
        }
        Terminator::Unreachable => {
            builder
                .ins()
                .trap(TrapCode::user(1).unwrap_or(TrapCode::INTEGER_OVERFLOW));
        }
    }
    Ok(())
}

fn copy_aggregate(
    builder: &mut FunctionBuilder<'_>,
    destination: Value,
    source: Value,
    ty: Type,
    program: &MirProgram,
    pointer_width: PointerWidth,
    span: Span,
) -> Result<(), Diagnostic> {
    let (size, _) = steel_mir::type_layout(ty, program)
        .ok_or_else(|| backend_error("E4013", "missing aggregate layout", span))?;
    if size == 0 {
        return Ok(());
    }
    let pointer = native_type(Type::Address, pointer_width)
        .ok_or_else(|| backend_error("E4013", "unsupported pointer width", span))?;
    // Small aggregate copies use fixed-width loads, with no generated byte loop.
    if size <= 64 {
        let mut offset = 0;
        for chunk in [types::I64, types::I32, types::I16, types::I8] {
            while offset + chunk.bytes() <= size {
                let value = builder
                    .ins()
                    .load(chunk, MemFlagsData::new(), source, offset as i32);
                builder
                    .ins()
                    .store(MemFlagsData::new(), value, destination, offset as i32);
                offset += chunk.bytes();
            }
        }
        return Ok(());
    }
    let header = builder.create_block();
    let body = builder.create_block();
    let exit = builder.create_block();
    let index = builder.append_block_param(header, pointer);
    let zero = builder.ins().iconst(pointer, 0);
    builder.ins().jump(header, &[BlockArg::Value(zero)]);
    builder.switch_to_block(header);
    let more = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedLessThan, index, i64::from(size));
    builder.ins().brif(more, body, &[], exit, &[]);
    builder.switch_to_block(body);
    let from = builder.ins().iadd(source, index);
    let to = builder.ins().iadd(destination, index);
    let byte = builder.ins().load(types::I8, MemFlagsData::new(), from, 0);
    builder.ins().store(MemFlagsData::new(), byte, to, 0);
    let next = builder.ins().iadd_imm_u(index, 1);
    builder.ins().jump(header, &[BlockArg::Value(next)]);
    builder.switch_to_block(exit);
    Ok(())
}

fn boolean_value(builder: &mut FunctionBuilder<'_>, condition: Value, ty: ir::Type) -> Value {
    let one = builder.ins().iconst(ty, 1);
    let zero = builder.ins().iconst(ty, 0);
    builder.ins().select(condition, one, zero)
}

fn native_type(ty: Type, pointer_width: PointerWidth) -> Option<ir::Type> {
    match ty {
        Type::I32 => Some(types::I32),
        Type::I64 => Some(types::I64),
        Type::U8 | Type::Bool => Some(types::I8),
        Type::Usize
        | Type::Address
        | Type::Ref { .. }
        | Type::Struct(_)
        | Type::Array { .. }
        | Type::Slice { .. }
        | Type::Enum(_) => match pointer_width {
            PointerWidth::U16 => None,
            PointerWidth::U32 => Some(types::I32),
            PointerWidth::U64 => Some(types::I64),
        },
        Type::F64 => Some(types::F64),
        Type::Capability(_) => None,
        Type::Void => None,
        Type::Function(_) | Type::Error | Type::Never => None,
    }
}

fn operand_value_type(
    function: &MirFunction,
    value: ValueId,
    pointer_width: PointerWidth,
    span: Span,
) -> Result<ir::Type, Diagnostic> {
    let ty = value_type(function, value)?;
    native_type(ty, pointer_width).ok_or_else(|| {
        backend_error(
            "E4008",
            format!("native target does not support `{ty}`"),
            span,
        )
    })
}

fn value_type(function: &MirFunction, value: ValueId) -> Result<Type, Diagnostic> {
    function
        .values
        .get(value.0 as usize)
        .copied()
        .ok_or_else(|| {
            backend_error(
                "E4010",
                format!("MIR value %v{} has no type", value.0),
                function.span,
            )
        })
}

fn get_value(values: &[Option<Value>], id: ValueId, span: Span) -> Result<Value, Diagnostic> {
    values.get(id.0 as usize).copied().flatten().ok_or_else(|| {
        backend_error(
            "E4010",
            format!("MIR value %v{} is unavailable during native lowering", id.0),
            span,
        )
    })
}

fn set_value(
    values: &mut [Option<Value>],
    id: ValueId,
    value: Value,
    span: Span,
) -> Result<(), Diagnostic> {
    let Some(slot) = values.get_mut(id.0 as usize) else {
        return Err(backend_error(
            "E4010",
            format!("MIR value %v{} is out of range", id.0),
            span,
        ));
    };
    *slot = Some(value);
    Ok(())
}

fn clif_block(blocks: &[ir::Block], id: BlockId, span: Span) -> Result<ir::Block, Diagnostic> {
    blocks.get(id.0 as usize).copied().ok_or_else(|| {
        backend_error(
            "E4010",
            format!("MIR block bb{} is out of range", id.0),
            span,
        )
    })
}

fn reverse_postorder(function: &MirFunction) -> Vec<BlockId> {
    let mut visited = vec![false; function.blocks.len()];
    let mut order = Vec::new();
    for root in std::iter::once(function.entry.0 as usize).chain(0..function.blocks.len()) {
        if visited.get(root).copied().unwrap_or(true) {
            continue;
        }
        let begin = order.len();
        let mut work = vec![(root, false)];
        while let Some((i, exit)) = work.pop() {
            let Some(block) = function.blocks.get(i) else {
                continue;
            };
            if exit {
                order.push(block.id);
                continue;
            }
            if visited[i] {
                continue;
            }
            visited[i] = true;
            work.push((i, true));
            match &block.terminator {
                Terminator::Goto { target, .. } => work.push((target.0 as usize, false)),
                Terminator::Branch {
                    then_block,
                    else_block,
                    ..
                } => {
                    work.push((then_block.0.max(else_block.0) as usize, false));
                    work.push((then_block.0.min(else_block.0) as usize, false));
                }
                _ => {}
            }
        }
        order[begin..].reverse();
    }
    order
}
