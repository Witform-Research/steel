use steel_hir::lower as lower_hir;
use steel_mir::{PrettyPrinter, lower, optimize, verify};
use steel_span::{FileId, Interner};

#[test]
fn loop_and_memory_operations_match_snapshot() {
    let source = include_str!("fixtures/structured.stl");
    let mut interner = Interner::new();
    let ast = steel_parser::parse_source(source, FileId(0), &mut interner).unwrap();
    let hir = lower_hir(&ast, &interner).unwrap();
    let typed = steel_types::check(hir, &interner).unwrap();
    let mut mir = lower(&typed).unwrap();
    assert_eq!(
        PrettyPrinter::print(&mir, &interner),
        include_str!("snapshots/structured.snap")
    );
    optimize(&mut mir);
    verify(&mir).unwrap();
}
