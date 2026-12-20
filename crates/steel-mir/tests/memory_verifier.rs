use steel_mir::{Instruction, ValueId, lower, verify};
use steel_span::{FileId, Interner, Span};
use steel_types::{Type, TypeId, check};

#[test]
fn field_addresses_preserve_reference_mutability() {
    for (reference, writable) in [("&P", false), ("&mut P", true)] {
        let source = format!("struct P {{ x: i32 }} fn f(p: {reference}) -> i32 {{ p.x }}");
        let mut names = Interner::new();
        let ast = steel_parser::parse_source(&source, FileId(0), &mut names).unwrap();
        let hir = steel_hir::lower(&ast, &names).unwrap();
        let typed = check(hir, &names).unwrap();
        let mut mir = lower(&typed).unwrap();
        let function = &mut mir.functions[0];
        let block = &mut function.blocks[0];
        let (ptr, value) = block
            .instructions
            .iter()
            .find_map(|instruction| match instruction {
                Instruction::Load { dst, ptr, .. } => Some((*ptr, *dst)),
                _ => None,
            })
            .unwrap();
        block.instructions.push(Instruction::Store {
            ptr,
            value,
            span: Span::default(),
        });
        let dst = ValueId(function.values.len() as u32);
        function.values.push(Type::Ref {
            mutable: true,
            inner: TypeId::I32,
        });
        block.instructions.push(Instruction::AddressOf {
            dst,
            ptr,
            span: Span::default(),
        });
        let result = verify(&mir);
        if writable {
            result.unwrap();
        } else {
            let errors = result.unwrap_err();
            assert_eq!(
                errors.iter().filter(|error| error.code == "E3123").count(),
                2
            );
        }
    }
}

#[test]
fn rejects_invalid_and_recursive_layouts() {
    let mut names = Interner::new();
    let ast = steel_parser::parse_source("struct P { x: i32 }", FileId(0), &mut names).unwrap();
    let hir = steel_hir::lower(&ast, &names).unwrap();
    let typed = check(hir, &names).unwrap();
    let mut mir = lower(&typed).unwrap();
    mir.layouts[0].align = 0;
    assert!(
        verify(&mir)
            .unwrap_err()
            .iter()
            .any(|error| error.code == "E3124")
    );

    mir.layouts[0].align = 1;
    mir.layouts[0].size = 0;
    mir.layouts[0].fields[0].ty = Type::Struct(steel_hir::StructId(0));
    assert!(
        verify(&mir)
            .unwrap_err()
            .iter()
            .any(|error| error.code == "E3124")
    );
}
