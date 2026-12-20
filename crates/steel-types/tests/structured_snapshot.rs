use std::fmt::Write as _;

use steel_span::{FileId, Interner};
use steel_types::{PointerWidth, check_with_pointer_width};

#[test]
fn target_layout_and_field_types_match_snapshot() {
    let mut names = Interner::new();
    let ast = steel_parser::parse_source(
        "struct P { flag: bool, value: i64, count: usize } fn f(p: &P) -> usize { p.count }",
        FileId(0),
        &mut names,
    )
    .unwrap();
    let hir = steel_hir::lower(&ast, &names).unwrap();
    let typed = check_with_pointer_width(hir, &names, PointerWidth::Bits32).unwrap();
    let layout = &typed.layouts[0];
    let mut actual = format!("size={} align={}\n", layout.size, layout.align);
    for field in &layout.fields {
        writeln!(
            actual,
            "{}: {} offset={}",
            names.resolve(field.name).unwrap(),
            field.ty,
            field.offset
        )
        .unwrap();
    }
    assert_eq!(actual, include_str!("snapshots/structured-layout.snap"));
}

#[test]
fn invalid_mutation_matches_snapshot() {
    let mut names = Interner::new();
    let ast =
        steel_parser::parse_source("fn f() { let x = 1; x = 2; }", FileId(0), &mut names).unwrap();
    let hir = steel_hir::lower(&ast, &names).unwrap();
    let errors = check_with_pointer_width(hir, &names, PointerWidth::Bits64).unwrap_err();
    let mut actual = String::new();
    for error in errors {
        writeln!(actual, "{}: {}", error.code, error.message).unwrap();
    }
    assert_eq!(actual, include_str!("snapshots/structured-errors.snap"));
}
