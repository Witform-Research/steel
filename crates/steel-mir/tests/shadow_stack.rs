use steel_hir::lower as lower_hir;
use steel_mir::shadow_stack::{StackUsage, analyze, frame_layout};
use steel_span::{FileId, Interner};

fn compile(source: &str) -> steel_mir::MirProgram {
    let mut names = Interner::new();
    let ast = steel_parser::parse_source(source, FileId(0), &mut names).unwrap();
    let hir = lower_hir(&ast, &names).unwrap();
    let typed =
        steel_types::check_with_pointer_width(hir, &names, steel_types::PointerWidth::Bits32)
            .unwrap();
    steel_mir::lower(&typed).unwrap()
}

#[test]
fn nested_calls_include_each_aligned_frame() {
    let mir = compile(
        "struct P { x: i32, y: i32 } \
         fn leaf(p: P) -> i32 { p.x } \
         fn mid() -> i32 { let p = P { x: 1, y: 2 }; leaf(p) } \
         fn main() -> i32 { mid() }",
    );
    let frames: Vec<_> = mir
        .functions
        .iter()
        .map(|f| frame_layout(f, &mir).unwrap().size)
        .collect();
    assert_eq!(frames, [16, 32, 0]);
    assert_eq!(
        analyze(&mir, mir.functions[2].def_id).unwrap(),
        StackUsage::Bounded(48)
    );
}

#[test]
fn only_reachable_recursion_is_unbounded() {
    let mir = compile(
        "fn recurse(n: i32) -> i32 { if n == 0 { 0 } else { recurse(n - 1) } } \
         fn main() -> i32 { 7 }",
    );
    assert_eq!(
        analyze(&mir, mir.functions[0].def_id).unwrap(),
        StackUsage::Unbounded
    );
    assert_eq!(
        analyze(&mir, mir.functions[1].def_id).unwrap(),
        StackUsage::Bounded(0)
    );
}

#[test]
fn uses_the_largest_call_path() {
    let mir = compile(
        "struct P { x: i32 } \
         fn leaf() -> i32 { let p = P { x: 1 }; p.x } \
         fn mid() -> i32 { let p = P { x: 2 }; leaf() + p.x } \
         fn main(b: bool) -> i32 { if b { leaf() } else { mid() } }",
    );
    assert_eq!(
        analyze(&mir, mir.functions[2].def_id).unwrap(),
        StackUsage::Bounded(32)
    );
}
