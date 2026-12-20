use std::fmt::Write as _;

use steel_hir::lower;
use steel_span::{Diagnostic, FileId, Interner};
use steel_types::{Type, TypedHir, check};

fn compile_types(source: &str) -> Result<(TypedHir, Interner), Vec<Diagnostic>> {
    let mut interner = Interner::new();
    let ast = steel_parser::parse_source(source, FileId(0), &mut interner)?;
    let hir = lower(&ast, &interner)?;
    let typed = check(hir, &interner)?;
    Ok((typed, interner))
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
fn inferred_and_checked_types_match_snapshot() {
    let source = "fn add(a: i32, b: i32) -> i32 { a + b } fn main() -> i32 { let x = add(20, 22); add(x, 1) }";
    let (typed, interner) = compile_types(source).unwrap();
    let mut actual = String::new();
    for function in typed.hir.functions() {
        let name = interner.resolve(function.name).unwrap_or("<invalid>");
        let Some(signature) = typed.function_type(function.def_id) else {
            continue;
        };
        let parameters = signature
            .parameters
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            actual,
            "fn#{} {name}({parameters}) -> {}",
            function.def_id.0, signature.result
        );
    }
    let locals = typed
        .local_types
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let expressions = typed
        .expression_types
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let _ = writeln!(actual, "locals: [{locals}]");
    let _ = writeln!(actual, "expressions: [{expressions}]");
    assert_eq!(actual, include_str!("snapshots/typed.snap"));
    assert!(typed.local_types.iter().all(|ty| *ty == Type::I32));
}

#[test]
fn incompatible_return_matches_diagnostic_snapshot() {
    let errors = compile_types("fn main() -> i32 { true }").unwrap_err();
    assert_eq!(
        diagnostics_snapshot(&errors),
        include_str!("snapshots/return-type.snap")
    );
}
