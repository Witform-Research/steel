use steel_hir::lower;
use steel_span::{Diagnostic, FileId, Interner};
use steel_types::{PointerWidth, TypedHir, check_with_pointer_width};

fn check_source(source: &str, width: PointerWidth) -> Result<TypedHir, Vec<Diagnostic>> {
    let mut interner = Interner::new();
    let ast = steel_parser::parse_source(source, FileId(0), &mut interner)?;
    let hir = lower(&ast, &interner)?;
    check_with_pointer_width(hir, &interner, width)
}

#[test]
fn layouts_follow_target_alignment() {
    let source = "struct Record { flag: bool, wide: i64, count: usize, byte: u8 }";
    for (width, offsets, size) in [
        (PointerWidth::Bits32, vec![0, 8, 16, 20], 24),
        (PointerWidth::Bits64, vec![0, 8, 16, 24], 32),
    ] {
        let typed = check_source(source, width).unwrap();
        let layout = &typed.layouts[0];
        assert_eq!((layout.size, layout.align), (size, 8));
        assert_eq!(
            layout
                .fields
                .iter()
                .map(|field| field.offset)
                .collect::<Vec<_>>(),
            offsets
        );
    }
}

#[test]
fn rejects_invalid_control_flow_and_mutation() {
    let cases = [
        ("fn main() { break; }", "E2014"),
        ("fn main() { continue; }", "E2014"),
        ("fn main() { let x = 1; x = 2; }", "E2021"),
        ("fn main() { let x = 1; let r = &mut x; }", "E2021"),
        ("fn f(r: &i32) { *r = 2; }", "E2021"),
        ("fn main() { while 1 {} }", "E2008"),
        ("fn main() -> i32 { if true { 1 } else { false } }", "E2008"),
        ("fn main() -> i32 { if true { return 1; } }", "E2010"),
        ("struct P { x: i32 } fn f(p: P) -> i32 { p.y }", "E1106"),
        ("struct P { x: i32, x: i32 }", "E1104"),
        ("struct P { x: i32 } fn f() -> P { P {} }", "E1107"),
        ("struct P { next: P }", "E2019"),
        ("fn f(x: i32) -> &i32 { &x }", "E2018"),
        ("fn main() { while true { break 1; } }", "E2020"),
        ("fn main() { let r = { let x = 1; &x }; }", "E2024"),
        (
            "fn main() { let x = 1; let mut r = &x; { let y = 2; r = &y; } }",
            "E2024",
        ),
        ("fn main() -> i32 { return 1; let b: bool = 2; }", "E2008"),
        ("struct i32 { x: bool }", "E2018"),
    ];
    for (source, expected) in cases {
        let errors = check_source(source, PointerWidth::Bits64).unwrap_err();
        assert!(
            errors.iter().any(|error| error.code == expected),
            "{source}: {errors:?}"
        );
    }
}

#[test]
fn accepts_divergence_and_loop_values() {
    let source = "fn f(b: bool) -> i32 { if b { return 1; } else { return 2; } } \
                  fn g() -> i32 { loop { break 42; } } \
                  fn never() -> i32 { loop { continue; break 5; } }";
    check_source(source, PointerWidth::Bits64).unwrap();
}
