use std::fmt::Write as _;

use steel_hir::{HirExpressionKind, lower};
use steel_span::{FileId, Interner};

#[test]
fn resolved_struct_and_reference_match_snapshot() {
    let mut names = Interner::new();
    let ast = steel_parser::parse_source(
        "struct P { x: i32 } fn f(p: &mut P) { p.x = 1; }",
        FileId(0),
        &mut names,
    )
    .unwrap();
    let hir = lower(&ast, &names).unwrap();
    let mut actual = String::new();
    for structure in &hir.structs {
        writeln!(
            actual,
            "struct#{} {} fields={}",
            structure.id.0,
            names.resolve(structure.name).unwrap(),
            structure.fields.len()
        )
        .unwrap();
    }
    for local in &hir.locals {
        writeln!(
            actual,
            "local#{} {} mut={}",
            local.id.0,
            names.resolve(local.name).unwrap(),
            local.mutable
        )
        .unwrap();
    }
    for expr in &hir.expressions {
        let shape = match &expr.kind {
            HirExpressionKind::Local(id) => format!("local#{}", id.0),
            HirExpressionKind::Field { base, field } => {
                format!("field expr#{}.{}", base.0, names.resolve(*field).unwrap())
            }
            HirExpressionKind::Integer(value) => format!("integer {value}"),
            HirExpressionKind::Assign { target, value } => {
                format!("assign expr#{} = expr#{}", target.0, value.0)
            }
            _ => "other".to_owned(),
        };
        writeln!(actual, "expr#{} {shape}", expr.id.0).unwrap();
    }
    assert_eq!(actual, include_str!("snapshots/structured.snap"));
}

#[test]
fn invalid_loop_control_and_duplicate_fields_are_reported() {
    let mut names = Interner::new();
    let ast = steel_parser::parse_source(
        "struct P { x: i32, x: i32 } fn f() { continue; }",
        FileId(0),
        &mut names,
    )
    .unwrap();
    let errors = lower(&ast, &names).unwrap_err();
    let actual = errors
        .iter()
        .map(|e| e.code.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        format!("{actual}\n"),
        include_str!("snapshots/structured-errors.snap")
    );
}
