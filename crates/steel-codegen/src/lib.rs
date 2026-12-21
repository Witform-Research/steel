//! Native object and WASI Preview 1 code generation from verified Steel MIR.

mod float_remainder;
mod native;
mod profile;
pub use profile::{PROFILE_LIMIT, Pgo};
mod wasm;

use std::collections::HashSet;
use std::path::PathBuf;

use steel_mir::{MirProgram, verify};
use steel_span::{Diagnostic, Interner, Span};
use steel_types::{PointerWidth, Type};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Native,
    Wasm32WasiP1,
}

/// Native builds are portable by default. Feature selection is explicit,
/// and never changes Wasm or the agent profile.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NativeCpu {
    #[default]
    Generic,
    Native,
    Avx2,
}

impl NativeCpu {
    pub fn avx2_available() -> bool {
        #[cfg(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            any(windows, target_os = "linux")
        ))]
        {
            std::is_x86_feature_detected!("avx2")
        }
        #[cfg(not(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            any(windows, target_os = "linux")
        )))]
        {
            false
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OptimizationLevel {
    O0,
    O1,
    O2,
    O3,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodegenOptions {
    pub target: Target,
    pub opt_level: OptimizationLevel,
    pub output_path: PathBuf,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            target: Target::Native,
            opt_level: OptimizationLevel::O0,
            output_path: PathBuf::from("out.o"),
        }
    }
}

/// Emits a relocatable native object or a WASI Preview 1 WebAssembly module.
pub fn compile(
    program: &MirProgram,
    interner: &Interner,
    options: &CodegenOptions,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    compile_for_cpu(program, interner, options, NativeCpu::Generic)
}

/// Opt in to features supported by the build host. Objects compiled for
/// AVX2 must only be run on machines with OS-enabled AVX2.
pub fn compile_for_cpu(
    program: &MirProgram,
    interner: &Interner,
    options: &CodegenOptions,
    cpu: NativeCpu,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    compile_profiled(program, interner, options, cpu, Pgo::Off)
}

/// Compile with optional native trip-count instrumentation or feedback.
/// Feedback only selects guarded paths. It never proves a MIR precondition.
pub fn compile_profiled(
    program: &MirProgram,
    interner: &Interner,
    options: &CodegenOptions,
    cpu: NativeCpu,
    profile: Pgo<'_>,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    if !matches!(profile, Pgo::Off)
        && (options.target != Target::Native
            || options.opt_level != OptimizationLevel::O3
            || !cfg!(all(
                target_arch = "x86_64",
                target_pointer_width = "64",
                any(windows, target_os = "linux")
            )))
    {
        return Err(vec![backend_error(
            "E4018",
            "profiling requires native x86-64 -O3 on Windows or Linux",
            Span::default(),
        )]);
    }
    if options.target != Target::Native && cpu != NativeCpu::Generic {
        return Err(vec![backend_error(
            "E4016",
            "CPU selection requires a native target",
            Span::default(),
        )]);
    }
    let avx2 = cpu != NativeCpu::Generic && NativeCpu::avx2_available();
    if cpu == NativeCpu::Avx2 && !avx2 {
        return Err(vec![backend_error(
            "E4016",
            "AVX2 is unavailable on this host, use --cpu=generic",
            Span::default(),
        )]);
    }
    compile_with_profile(program, interner, options, false, avx2, profile)
}

/// Compile a closed Wasm computation. Only the host chooses this policy.
pub fn compile_agent(
    program: &MirProgram,
    interner: &Interner,
    options: &CodegenOptions,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    if options.target != Target::Wasm32WasiP1 {
        return Err(vec![backend_error(
            "E0500",
            "agent execution requires WebAssembly",
            Span::default(),
        )]);
    }
    compile_with_profile(program, interner, options, true, false, Pgo::Off)
}

fn compile_with_profile(
    program: &MirProgram,
    interner: &Interner,
    options: &CodegenOptions,
    agent: bool,
    avx2: bool,
    profile: Pgo<'_>,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    verify(program)?;
    let target_width = match options.target {
        Target::Wasm32WasiP1 => PointerWidth::Bits32,
        Target::Native if usize::BITS == 32 => PointerWidth::Bits32,
        Target::Native => PointerWidth::Bits64,
    };
    let uses_layout = !program.layouts.is_empty()
        || !program.enum_layouts.is_empty()
        || program.functions.iter().any(|function| {
            function
                .values
                .iter()
                .copied()
                .chain([function.return_type])
                .any(|ty| {
                    matches!(ty, Type::Usize | Type::Ref { .. } | Type::Address)
                        || ty.is_aggregate()
                })
        });
    if uses_layout && program.pointer_width != target_width {
        return Err(vec![backend_error(
            "E4008",
            "MIR pointer width does not match the selected target",
            program
                .functions
                .first()
                .map_or(Span::default(), |function| function.span),
        )]);
    }
    let mut names = HashSet::new();
    for function in &program.functions {
        let name = interner.resolve(function.name).ok_or_else(|| {
            vec![backend_error(
                "E4005",
                "function name has an invalid interned symbol",
                function.span,
            )]
        })?;
        if agent && function.intrinsic.is_none() {
            if let Some(Type::Capability(kind)) = function
                .values
                .iter()
                .find(|ty| matches!(ty, Type::Capability(_)))
            {
                return Err(vec![backend_error(
                    "E0501",
                    format!("agent modules cannot request {}", kind.name()),
                    function.span,
                )]);
            }
            if name == "main"
                && (function.return_type != Type::I32
                    || function
                        .parameters
                        .iter()
                        .any(|v| function.values.get(v.0 as usize) != Some(&Type::I32)))
            {
                return Err(vec![backend_error(
                    "E0502",
                    "agent main requires i32 inputs and an i32 result",
                    function.span,
                )]);
            }
        }
        if !names.insert(name) {
            return Err(vec![backend_error(
                "E4005",
                format!("duplicate backend function name `{name}`"),
                function.span,
            )]);
        }
    }
    if options.target == Target::Native {
        let intrinsics: HashSet<_> = program
            .functions
            .iter()
            .filter(|function| function.intrinsic.is_some())
            .map(|function| function.def_id)
            .collect();
        for function in &program.functions {
            for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
                if let steel_mir::Instruction::Call { callee, span, .. } = instruction {
                    if intrinsics.contains(callee) {
                        return Err(vec![backend_error(
                            "E4014",
                            "WASI intrinsics require the wasm32-wasip1 target",
                            *span,
                        )]);
                    }
                }
            }
        }
    }
    if agent {
        if let Some(main) = program
            .functions
            .iter()
            .find(|f| interner.resolve(f.name) == Some("main"))
        {
            if steel_mir::shadow_stack::analyze(program, main.def_id)?
                == steel_mir::shadow_stack::StackUsage::Unbounded
            {
                return Err(vec![backend_error(
                    "E0503",
                    "agent modules require a bounded call graph",
                    main.span,
                )]);
            }
        }
    }
    let mut plans = std::collections::HashMap::new();
    let optimized = if options.opt_level != OptimizationLevel::O0 {
        let mut optimized = program.clone();
        steel_mir::simplify(&mut optimized);
        if options.target == Target::Native && options.opt_level == OptimizationLevel::O3 {
            // Plans consume verified, canonical SSA before the portable reduction
            // pass adds its own loop counters and control flow.
            steel_mir::inline_small_calls(&mut optimized)?;
            plans = native::plans(&optimized);
            if let Pgo::Use(data) = profile {
                let mut counts = profile::parse(data)
                    .map_err(|e| vec![backend_error("E4018", e, Span::default())])?;
                for f in &optimized.functions {
                    if let Some(name) = interner.resolve(f.name)
                        && let Some(count) = counts.remove(name)
                        && let Some(plan) = plans.get_mut(&f.def_id)
                    {
                        plan.specialize(count);
                    }
                }
                if let Some(name) = counts.keys().min() {
                    return Err(vec![backend_error(
                        "E4018",
                        format!("unknown function in profile: {name}"),
                        Span::default(),
                    )]);
                }
            }
        }
        steel_mir::summarize_reductions(&mut optimized);
        verify(&optimized)?;
        Some(optimized)
    } else {
        None
    };
    let program = optimized.as_ref().unwrap_or(program);
    let lowered = float_remainder::lower(program, interner)?;
    let (program, interner, helper) = match &lowered {
        Some((program, interner, helper)) => (program, interner, Some(*helper)),
        None => (program, interner, None),
    };
    match options.target {
        Target::Native => native::emit_object(
            program,
            interner,
            options,
            helper,
            &plans,
            avx2,
            matches!(profile, Pgo::Generate),
        ),
        Target::Wasm32WasiP1 => wasm::emit_module(program, interner, agent, helper),
    }
}

pub(crate) fn backend_error(code: &str, message: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error(code, message, span)
}

#[cfg(test)]
mod tests {
    use steel_hir::DefId;
    use steel_mir::{BasicBlock, BlockId, MirFunction, Terminator, ValueId};
    use steel_types::Type;

    use super::*;

    fn function(name: steel_span::Symbol) -> MirFunction {
        MirFunction {
            def_id: DefId(0),
            name,
            parameters: Vec::new(),
            return_type: Type::Void,
            values: Vec::new(),
            blocks: vec![BasicBlock {
                id: BlockId(0),
                parameters: Vec::new(),
                instructions: Vec::new(),
                terminator: Terminator::Return(None),
            }],
            entry: BlockId(0),
            span: Span::default(),
            intrinsic: None,
        }
    }

    #[test]
    fn invalid_mir_and_names_return_diagnostics() {
        let mut interner = Interner::new();
        let name = interner.intern("main");
        let mut invalid = function(name);
        invalid.values.push(Type::I32);
        invalid.parameters.push(ValueId(0));
        let program = MirProgram {
            functions: vec![invalid],
            ..MirProgram::default()
        };
        for target in [Target::Native, Target::Wasm32WasiP1] {
            let options = CodegenOptions {
                target,
                ..CodegenOptions::default()
            };
            let errors = compile(&program, &interner, &options).unwrap_err();
            assert!(errors.iter().any(|error| error.code == "E3103"));
        }

        let mut duplicate = function(name);
        duplicate.def_id = DefId(1);
        let program = MirProgram {
            functions: vec![function(name), duplicate],
            ..MirProgram::default()
        };
        let errors = compile(&program, &interner, &CodegenOptions::default()).unwrap_err();
        assert_eq!(errors[0].code, "E4005");
    }

    #[test]
    fn struct_layout_must_match_the_target() {
        let mut interner = Interner::new();
        let name = interner.intern("main");
        let mut program = MirProgram {
            functions: vec![function(name)],
            layouts: vec![steel_types::StructLayout {
                size: 0,
                align: 1,
                fields: Vec::new(),
            }],
            pointer_width: PointerWidth::Bits64,
            ..MirProgram::default()
        };
        let options = CodegenOptions {
            target: Target::Wasm32WasiP1,
            ..CodegenOptions::default()
        };
        let errors = compile(&program, &interner, &options).unwrap_err();
        assert_eq!(errors[0].code, "E4008");
        program.pointer_width = PointerWidth::Bits32;
        let bytes = compile(&program, &interner, &options).unwrap();
        assert!(bytes.starts_with(b"\0asm\x01\0\0\0"));
    }

    #[test]
    fn wasi_requires_an_entry_point() {
        let mut interner = Interner::new();
        let name = interner.intern("helper");
        let program = MirProgram {
            functions: vec![function(name)],
            ..MirProgram::default()
        };
        let options = CodegenOptions {
            target: Target::Wasm32WasiP1,
            ..CodegenOptions::default()
        };
        let errors = compile(&program, &interner, &options).unwrap_err();
        assert_eq!(errors[0].code, "E4102");
    }

    #[test]
    fn entry_block_can_be_a_loop_header() {
        let mut interner = Interner::new();
        let name = interner.intern("main");
        let mut loop_function = function(name);
        loop_function.blocks[0].terminator = Terminator::Goto {
            target: BlockId(0),
            arguments: Vec::new(),
        };
        let program = MirProgram {
            functions: vec![loop_function],
            ..MirProgram::default()
        };
        for target in [Target::Native, Target::Wasm32WasiP1] {
            let options = CodegenOptions {
                target,
                ..CodegenOptions::default()
            };
            assert!(compile(&program, &interner, &options).is_ok());
        }
    }
}
