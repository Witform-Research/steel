use std::fmt::Write as _;

use steel_codegen::{CodegenOptions, Target, compile};
use steel_span::{FileId, Interner};
use steel_types::{PointerWidth, check_with_pointer_width};
use wasmparser::{Parser, Payload, Validator};

#[test]
fn wasm_structure_matches_snapshot() {
    let source = "struct P { x: i32 } fn bump(p: &mut P) { p.x = p.x + 1; } \
                  fn main() -> i32 { let mut p = P { x: 40 }; bump(&mut p); p.x }";
    let mut names = Interner::new();
    let ast = steel_parser::parse_source(source, FileId(0), &mut names).unwrap();
    let hir = steel_hir::lower(&ast, &names).unwrap();
    let typed = check_with_pointer_width(hir, &names, PointerWidth::Bits32).unwrap();
    let mir = steel_mir::lower(&typed).unwrap();
    let options = CodegenOptions {
        target: Target::Wasm32WasiP1,
        ..CodegenOptions::default()
    };
    let bytes = compile(&mir, &names, &options).unwrap();
    Validator::new().validate_all(&bytes).unwrap();
    let mut actual = String::new();
    for payload in Parser::new(0).parse_all(&bytes) {
        match payload.unwrap() {
            Payload::MemorySection(memories) => {
                for memory in memories {
                    let memory = memory.unwrap();
                    writeln!(
                        actual,
                        "memory pages={} memory64={}",
                        memory.initial, memory.memory64
                    )
                    .unwrap();
                }
            }
            Payload::ExportSection(exports) => {
                for export in exports {
                    let export = export.unwrap();
                    writeln!(actual, "export {} {:?}", export.name, export.kind).unwrap();
                }
            }
            _ => {}
        }
    }
    assert_eq!(actual, include_str!("snapshots/wasm-structure.snap"));
}
