use steel_hir::lower;
use steel_span::{Diagnostic, FileId, Interner};
use steel_types::{Type, check};

fn checked(source: &str) -> Result<steel_types::TypedHir, Vec<Diagnostic>> {
    let mut interner = Interner::new();
    let ast = steel_parser::parse_source(source, FileId(0), &mut interner)?;
    let hir = lower(&ast, &interner)?;
    check(hir, &interner)
}

#[test]
fn capabilities_are_function_parameters_and_forward_to_intrinsics() {
    let typed = checked(
        "fn write(io: FsWriteCap) -> i32 { wasi_write_byte(io, 65) } \
         fn main(io: FsWriteCap) -> i32 { write(io) }",
    )
    .unwrap();
    assert!(
        typed.function_signatures[0]
            .parameters
            .contains(&Type::Capability(steel_hir::CapabilityKind::FsWrite))
    );
    assert!(
        typed
            .intrinsics
            .iter()
            .any(|item| *item == Some(steel_hir::Intrinsic::WasiWriteByte))
    );
}

#[test]
fn clock_intrinsic_accepts_only_its_capability() {
    let typed = checked("fn main(clock: ClockCap) -> i64 { wasi_clock_now(clock) }").unwrap();
    assert_eq!(typed.function_signatures[0].result, Type::I64);
}

#[test]
fn rejects_unauthorized_construction_storage_and_mutability() {
    for (source, code) in [
        ("fn main() -> i32 { wasi_write_byte(io, 65) }", "E0401"),
        ("fn main() { let io = FsWriteCap; }", "E0402"),
        ("fn main(io: FsWriteCap) { let copy = io; }", "E0402"),
        ("fn main(mut io: FsWriteCap) {}", "E0402"),
        ("fn main() -> i32 { wasi_write_byte(1, 65) }", "E0401"),
    ] {
        let errors = checked(source).unwrap_err();
        assert!(
            errors.iter().any(|error| error.code == code),
            "{source}: {errors:?}"
        );
    }
}
