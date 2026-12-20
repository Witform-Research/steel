use std::fmt::Write as _;

use steel_hir::{HirExpressionKind, lower};
use steel_span::{FileId, Interner};

fn diagnostics_snapshot(errors: &[steel_span::Diagnostic]) -> String {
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
fn resolved_ids_match_snapshot() {
    let source = "fn id(x: i32) -> i32 { let y = x + 1; y } fn main() -> i32 { id(id(40)) }";
    let mut interner = Interner::new();
    let ast = steel_parser::parse_source(source, FileId(0), &mut interner).unwrap();
    let hir = lower(&ast, &interner).unwrap();
    let mut actual = String::new();
    for function in hir.functions() {
        let name = interner.resolve(function.name).unwrap_or("<invalid>");
        let _ = writeln!(
            actual,
            "def#{} @{name} params={:?} body={:?} tail={:?}",
            function.def_id.0, function.parameters, function.body, function.tail
        );
    }
    for local in &hir.locals {
        let _ = writeln!(
            actual,
            "local#{} {}",
            local.id.0,
            interner.resolve(local.name).unwrap_or("<invalid>")
        );
    }
    for expression in &hir.expressions {
        let _ = writeln!(actual, "expr#{} {:?}", expression.id.0, expression.kind);
    }
    assert_eq!(actual, include_str!("snapshots/resolved.snap"));
}

#[test]
fn unresolved_name_diagnostic_matches_snapshot() {
    let mut interner = Interner::new();
    let ast = steel_parser::parse_source("fn main() -> i32 { missing }", FileId(0), &mut interner)
        .unwrap();
    let errors = lower(&ast, &interner).unwrap_err();
    assert_eq!(
        diagnostics_snapshot(&errors),
        include_str!("snapshots/unresolved.snap")
    );
}

#[test]
fn names_inside_calls_resolve_to_definitions() {
    let mut interner = Interner::new();
    let ast = steel_parser::parse_source(
        "fn id(x: i32) -> i32 { x } fn main() -> i32 { id(4) }",
        FileId(0),
        &mut interner,
    )
    .unwrap();
    let hir = lower(&ast, &interner).unwrap();
    assert!(hir.expressions.iter().any(|expression| {
        matches!(expression.kind, HirExpressionKind::Function(definition) if definition.0 == 0)
    }));
}
