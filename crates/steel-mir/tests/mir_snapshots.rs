use std::fmt::Write as _;

use steel_hir::DefId;
use steel_hir::lower as lower_hir;
use steel_mir::{
    BasicBlock, BlockId, MirFunction, MirProgram, PrettyPrinter, Terminator, lower, optimize,
    verify,
};
use steel_span::{Diagnostic, FileId, Interner, Span, Symbol};
use steel_types::{Type, check};

fn compile_mir(source: &str) -> (MirProgram, Interner) {
    let mut interner = Interner::new();
    let ast = steel_parser::parse_source(source, FileId(0), &mut interner).unwrap();
    let hir = lower_hir(&ast, &interner).unwrap();
    let typed = check(hir, &interner).unwrap();
    (lower(&typed).unwrap(), interner)
}

fn diagnostics_snapshot(errors: &[Diagnostic]) -> String {
    let mut output = String::new();
    for error in errors {
        let _ = writeln!(
            output,
            "{}@{}..{}: {}",
            error.code, error.span.start, error.span.end, error.message
        );
    }
    output
}

#[test]
fn optimized_mir_matches_snapshot() {
    let source = "fn twice(x: i32) -> i32 { x * 2 } fn main() -> i32 { twice(10 + 11) }";
    let (mut mir, interner) = compile_mir(source);
    optimize(&mut mir);
    assert_eq!(
        PrettyPrinter::print(&mir, &interner),
        include_str!("snapshots/optimized.snap")
    );
    verify(&mir).unwrap();
}

#[test]
fn invalid_cfg_matches_diagnostic_snapshot() {
    let program = MirProgram {
        functions: vec![MirFunction {
            def_id: DefId(0),
            name: Symbol(0),
            parameters: Vec::new(),
            return_type: Type::Void,
            values: Vec::new(),
            blocks: vec![BasicBlock {
                id: BlockId(0),
                parameters: Vec::new(),
                instructions: Vec::new(),
                terminator: Terminator::Goto {
                    target: BlockId(77),
                    arguments: Vec::new(),
                },
            }],
            entry: BlockId(0),
            span: Span::default(),
            intrinsic: None,
        }],
        ..MirProgram::default()
    };
    let errors = verify(&program).unwrap_err();
    assert_eq!(
        diagnostics_snapshot(&errors),
        include_str!("snapshots/invalid-cfg.snap")
    );
}
