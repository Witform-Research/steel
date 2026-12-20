use std::borrow::Cow;
use steel_verify::verify;
use wasm_encoder::*;

fn module(fault: &str) -> Vec<u8> {
    use Instruction::*;
    let mut m = Module::new();
    let mut types = TypeSection::new();
    types.ty().function(
        [],
        [if fault == "result" {
            ValType::I64
        } else {
            ValType::I32
        }],
    );
    m.section(&types);
    let mut funcs = FunctionSection::new();
    funcs.function(0);
    m.section(&funcs);
    let mut memory = MemorySection::new();
    memory.memory(MemoryType {
        minimum: 0,
        maximum: Some(u64::from(fault == "expandable")),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    m.section(&memory);
    let mut globals = GlobalSection::new();
    for value in [
        0,
        if fault == "fuel" {
            1_000_001
        } else {
            1_000_000
        },
    ] {
        globals.global(
            GlobalType {
                val_type: ValType::I32,
                mutable: true,
                shared: false,
            },
            &ConstExpr::i32_const(value),
        );
    }
    m.section(&globals);
    let mut exports = ExportSection::new();
    exports.export("main", ExportKind::Func, 0);
    if fault == "export" {
        exports.export("memory", ExportKind::Memory, 0);
    }
    m.section(&exports);
    let mut f = Function::new([(1, ValType::I32)]);
    for ins in [
        I32Const(0),
        LocalSet(0),
        Block(BlockType::Empty),
        Loop(BlockType::Empty),
        GlobalGet(1),
        I32Eqz,
        If(BlockType::Empty),
        Unreachable,
        End,
        GlobalGet(1),
        I32Const(if fault == "meter" { 0 } else { 1 }),
        I32Sub,
        GlobalSet(1),
    ] {
        f.instruction(&ins);
    }
    match fault {
        "loop" => {
            f.instruction(&Loop(BlockType::Empty))
                .instruction(&Br(0))
                .instruction(&End);
        }
        "refill" => {
            f.instruction(&I32Const(1)).instruction(&GlobalSet(1));
        }
        "recursive" => {
            f.instruction(&Call(0)).instruction(&Drop);
        }
        "grow" => {
            f.instruction(&I32Const(0))
                .instruction(&MemoryGrow(0))
                .instruction(&Drop);
        }
        _ => {}
    }
    f.instruction(&if fault == "result" {
        I64Const(42)
    } else {
        I32Const(42)
    });
    for ins in [Return, End, End, Unreachable, End] {
        f.instruction(&ins);
    }
    let mut code = CodeSection::new();
    code.function(&f);
    m.section(&code);
    let mut json=r#"{"abi_version":"0.1","profile":"agent-v1","capabilities":[],"block_budget":1000000,"memory_pages":0,"max_stack_bytes":0}"#.to_owned();
    match fault {
        "cap" => json = json.replace("[]", r#"["NetCap"]"#),
        "stack" => json = json.replace("bytes\":0", "bytes\":16"),
        "field" => json = json.replace("{", r#"{"profile":"agent-v1","#),
        _ => {}
    }
    let section = CustomSection {
        name: Cow::Borrowed("steel.manifest"),
        data: Cow::Borrowed(json.as_bytes()),
    };
    if fault != "missing" {
        m.section(&section);
    }
    if fault == "duplicate" {
        m.section(&section);
    }
    m.finish()
}

#[test]
fn accepts_a_metered_scalar_function() {
    let report = verify(&module("")).unwrap();
    assert_eq!(
        (report.inputs, report.memory_pages, report.block_budget),
        (0, 0, 1_000_000)
    );
}

#[test]
fn rejects_valid_wasm_outside_the_profile() {
    for fault in [
        "result",
        "expandable",
        "fuel",
        "export",
        "meter",
        "loop",
        "refill",
        "recursive",
        "grow",
        "cap",
        "stack",
        "field",
        "missing",
        "duplicate",
    ] {
        let bytes = module(fault);
        wasmparser::Validator::new().validate_all(&bytes).unwrap();
        assert!(verify(&bytes).is_err(), "accepted {fault}");
    }
}

#[test]
fn rejects_partial_modules_without_panicking() {
    let bytes = module("");
    for end in 0..bytes.len() {
        assert!(verify(&bytes[..end]).is_err());
    }
}
