use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use object::{Object, ObjectSymbol};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        loop {
            let number = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("steel-e2e-{}-{number}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create test directory: {error}"),
            }
        }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_stl"))
}

fn successful(command: &mut Command) -> Output {
    let output = command.output().expect("cannot run command");
    assert!(
        output.status.success(),
        "status {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn check_and_print_mir() {
    successful(cli().arg("check").arg(fixture("program.stl")));
    let output = successful(cli().arg("emit-mir").arg(fixture("program.stl")));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("branch"));
    assert!(text.contains("call"));
    successful(
        cli()
            .arg("emit-mir")
            .arg(fixture("program.stl"))
            .arg("--opt"),
    );
}

#[test]
fn bounds_and_pattern_diagnostic_snapshots() {
    let output = successful(cli().arg("emit-mir").arg(fixture("bounds.stl")));
    let snap = include_str!("snapshots/bounds.snap");
    let expected = if usize::BITS == 32 {
        snap.replace("size 16, align 8", "size 8, align 4")
    } else {
        snap.to_owned()
    };
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim_end(),
        expected.trim_end()
    );
    let output = cli()
        .args(["check", "--message-format=json"])
        .arg(fixture("missing_variant.stl"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let mut diag: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(
        diag["file"],
        fixture("missing_variant.stl").to_string_lossy().as_ref()
    );
    diag["file"] = "missing_variant.stl".into();
    assert_eq!(
        diag,
        serde_json::from_str::<serde_json::Value>(include_str!("snapshots/missing_variant.json"))
            .unwrap()
    );
}

#[test]
fn branch_mir_matches_snapshot() {
    let output = successful(cli().arg("emit-mir").arg(fixture("branch.stl")));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        include_str!("snapshots/branch.snap")
    );
}

#[test]
fn invalid_programs_and_arguments_have_nonzero_exit_codes() {
    for (name, diagnostic) in [("undefined.stl", "missing"), ("type_error.stl", "bool")] {
        let output = cli().arg("check").arg(fixture(name)).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains(diagnostic), "{errors}");
        assert!(errors.contains(name), "{errors}");
    }
    let output = cli()
        .args(["build", "input.stl", "--target", "unknown"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn jsonl_diagnostics_cover_syntax_types_and_build() {
    let directory = TestDirectory::new();
    for (name, source, expected_code) in [
        ("syntax.stl", "fn main( -> i32 { 0 }", "E1004"),
        ("types.stl", "fn main() -> i32 { true }", "E2008"),
    ] {
        let source_path = directory.join(name);
        fs::write(&source_path, source).unwrap();
        for command in ["check", "build"] {
            let mut process = cli();
            process.arg(command).arg("--message-format=json");
            if command == "build" {
                process
                    .arg(&source_path)
                    .arg("-o")
                    .arg(directory.0.join(format!("{name}.wasm")))
                    .args(["--target=wasm32-wasip1"]);
            } else {
                process.arg(&source_path);
            }
            let output = process.output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            let stderr = String::from_utf8(output.stderr).unwrap();
            let records: Vec<serde_json::Value> = stderr
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert!(!records.is_empty(), "{command} {name}: {stderr}");
            assert!(records.iter().any(|record| record["code"] == expected_code));
            for record in records {
                for key in [
                    "code",
                    "severity",
                    "message",
                    "file",
                    "line_start",
                    "col_start",
                    "line_end",
                    "col_end",
                    "suggestion",
                ] {
                    assert!(record.get(key).is_some(), "missing {key}: {record}");
                }
                assert_eq!(record["file"], source_path.display().to_string());
                assert_eq!(record["line_start"], 1);
            }
        }
    }
}

#[test]
fn agent_policy_fails_closed_with_json_diagnostics() {
    let tmp = TestDirectory::new();
    let file = tmp.join("agent.stl");
    let output = tmp.join("agent.wasm");
    let oversized = " ".repeat(256 * 1024 + 1);
    for (program, code) in [
        (oversized.as_str(), "E4202"),
        ("enum FsWriteCap{Forge} fn main()->i32{0}", "E0402"),
        (
            "fn main(io: FsWriteCap)->i32 {wasi_write_byte(io,65)}",
            "E0501",
        ),
        (
            "fn unused(c: ClockCap)->i64{wasi_clock_now(c)} fn main()->i32{0}",
            "E0501",
        ),
        ("fn main(p:&i32)->i32 { *p }", "E0502"),
        ("fn f()->i32{f()} fn main()->i32 {f()}", "E0503"),
        ("enum E{A,B} fn main()->i32{match E::A{E::A=>1}}", "E2025"),
        ("fn main()->i32{[10][false]}", "E2026"),
    ] {
        fs::write(&file, program).unwrap();
        for action in ["check", "build"] {
            let mut cmd = cli();
            cmd.args([action, "--agent", "--message-format=json"])
                .arg(&file);
            if action == "build" {
                cmd.arg("-o").arg(&output);
            }
            let result = cmd.output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{program}");
            let stderr = String::from_utf8(result.stderr).unwrap();
            let records: Vec<_> = stderr
                .lines()
                .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
                .collect();
            assert!(
                records.iter().any(|r| r["code"] == code),
                "{program} {stderr}"
            );
            assert!(!output.exists());
        }
    }
    let result = cli()
        .args(["build", "--agent", "--target=native"])
        .arg(file)
        .arg("-o")
        .arg(&output)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(!output.exists());
}

#[test]
fn exact_enum_and_array_frame_in_manifest() {
    let tmp = TestDirectory::new();
    let file = tmp.join("frame.stl");
    let wasm = tmp.join("frame.wasm");
    fs::write(
        &file,
        "enum E{A,B(i32)}
        fn main()->i32{let a=[E::A,E::B(42)];match a[1]{E::A=>0,E::B(n)=>n}}",
    )
    .unwrap();
    for profile in ["--agent", "--target=wasm32-wasip1"] {
        successful(
            cli()
                .args(["build", profile, "-O0"])
                .arg(&file)
                .arg("-o")
                .arg(&wasm),
        );
        let bytes = fs::read(&wasm).unwrap();
        wasmparser::Validator::new().validate_all(&bytes).unwrap();
        let manifests: Vec<_> = wasmparser::Parser::new(0)
            .parse_all(&bytes)
            .filter_map(|payload| match payload.unwrap() {
                wasmparser::Payload::CustomSection(s) if s.name() == "steel.manifest" => {
                    Some(serde_json::from_slice::<serde_json::Value>(s.data()).unwrap())
                }
                _ => None,
            })
            .collect();
        assert_eq!(manifests.len(), 1);
        // Two 8-byte enum temporaries plus a 16-byte literal and its local copy.
        assert_eq!(manifests[0]["max_stack_bytes"], 48);
    }
}

#[test]
fn agent_has_only_scalar_entry_and_a_finite_shared_budget() {
    let tmp = TestDirectory::new();
    let file = tmp.join("agent.stl");
    let wasm = tmp.join("agent.wasm");
    fs::write(
        &file,
        "enum Step{Keep,Done(i32)}
        fn spin(n:i32)->i32 {let mut i=0;while i<n {i=i+1;} i}
        fn main(n:i32)->i32{
            let a=[[10,20],[22,30]];
            let s=&a[1][..];
            let step=if n<0 {Step::Keep}else{Step::Done(n)};
            match step {Step::Done(x)=>spin(x)+s[0],Step::Keep=>{loop {}}}
        }",
    )
    .unwrap();
    successful(cli().args(["check", "--agent"]).arg(&file));
    successful(
        cli()
            .args(["build", "--agent", "-O2", "-o"])
            .arg(&wasm)
            .arg(&file),
    );
    let bytes = fs::read(&wasm).unwrap();
    wasmparser::Validator::new().validate_all(&bytes).unwrap();
    let mut exports = Vec::new();
    let mut manifest = None;
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        use wasmparser::Payload::*;
        match payload.unwrap() {
            ImportSection(_) | StartSection { .. } => panic!("unexpected ambient entry/import"),
            MemorySection(memories) => {
                for memory in memories {
                    let m = memory.unwrap();
                    assert_eq!(m.maximum, Some(m.initial));
                    assert_eq!(m.initial, 1);
                }
            }
            ExportSection(items) => {
                for item in items {
                    exports.push(item.unwrap().name);
                }
            }
            CustomSection(s) if s.name() == "steel.manifest" => {
                manifest = Some(serde_json::from_slice::<serde_json::Value>(s.data()).unwrap())
            }
            _ => {}
        }
    }
    assert_eq!(exports, ["main"]);
    let manifest = manifest.unwrap();
    assert_eq!(manifest["profile"], "agent-v1");
    assert_eq!(manifest["capabilities"], serde_json::json!([]));
    assert_eq!(manifest["memory_pages"], 1);
    assert_eq!(manifest["block_budget"], 1_000_000);
    assert!(manifest["max_stack_bytes"].as_u64().unwrap() >= 32);
    if Command::new("node").arg("--version").output().is_ok() {
        let script = r#"
const assert=require('node:assert/strict');
const mod=new WebAssembly.Module(require('fs').readFileSync(process.argv[1]));
const fresh=()=>new WebAssembly.Instance(mod,{}).exports.main;
const f=fresh();
assert.equal(f(20),42);
assert.throws(()=>f(1000001),WebAssembly.RuntimeError);
assert.throws(()=>f(0),WebAssembly.RuntimeError);
assert.throws(()=>fresh()(-1),WebAssembly.RuntimeError);
assert.equal(fresh()(10),32);
"#;
        successful(Command::new("node").arg("-e").arg(script).arg(&wasm));
    }
}

#[test]
fn wasm_is_valid_and_runs_when_node_is_available() {
    let directory = TestDirectory::new();
    let wasm = directory.join("program.wasm");
    successful(
        cli()
            .arg("build")
            .arg(fixture("program.stl"))
            .arg("-o")
            .arg(&wasm)
            .args(["--target", "wasm32-wasip1", "-O2"]),
    );
    let bytes = fs::read(&wasm).unwrap();
    assert!(bytes.starts_with(b"\0asm\x01\0\0\0"));
    wasmparser::Validator::new().validate_all(&bytes).unwrap();

    let script = r#"
const fs = require('fs');
let exit;
const imports = {wasi_snapshot_preview1: {proc_exit: code => { exit = code; throw new Error('exit'); }}};
const instance = new WebAssembly.Instance(new WebAssembly.Module(fs.readFileSync(process.argv[1])), imports);
const f = instance.exports;
if (f.main() !== 42 || f.guarded(1, 0) !== 1 || f.both(0, 0) !== 0 ||
    f.guarded(0, 2) !== 1 || f.both(1, 2) !== 1 || f.byte_add(250, 10) !== 4 ||
    f.floating(4, 2) !== -6) throw new Error('incorrect result');
for (const x of [0, -0, 5.5, -5.5, Number.MIN_VALUE, 1e-300, 1e300, Infinity, -Infinity, NaN]) {
  for (const y of [0, -0, 2, -2, Number.MIN_VALUE, 1e-300, 1e300, Infinity, NaN]) {
    if (!Object.is(f.steel_rem(x, y), x % y)) throw new Error(`incorrect remainder ${x} % ${y}`);
  }
}

try { f._start(); } catch (error) { if (exit !== 42) throw error; }
if (exit !== 42) throw new Error('incorrect WASI exit');
"#;
    match Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(&wasm)
        .output()
    {
        Ok(output) => assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => panic!("cannot run node: {error}"),
    }
}

#[test]
fn wasm_void_entry_and_missing_entry() {
    let directory = TestDirectory::new();
    let wasm = directory.join("void.wasm");
    successful(
        cli()
            .arg("build")
            .arg(fixture("void.stl"))
            .arg("-o")
            .arg(&wasm)
            .args(["--target=wasm32-wasip1", "-O0"]),
    );
    let bytes = fs::read(&wasm).unwrap();
    wasmparser::Validator::new().validate_all(&bytes).unwrap();
    let missing = cli()
        .arg("build")
        .arg(fixture("float.stl"))
        .arg("-o")
        .arg(directory.join("missing.wasm"))
        .arg("--target=wasm32-wasip1")
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("E4102"));
}

#[test]
fn native_object_and_optional_executable() {
    let directory = TestDirectory::new();
    let object_path = directory.join(if cfg!(windows) {
        "program.obj"
    } else {
        "program.o"
    });
    successful(
        cli()
            .arg("build")
            .arg(fixture("program.stl"))
            .arg("-o")
            .arg(&object_path)
            .args(["--emit=obj", "-O2"]),
    );
    let bytes = fs::read(&object_path).unwrap();
    let object = object::File::parse(bytes.as_slice()).unwrap();
    assert!(object.symbols().any(|symbol| {
        symbol
            .name()
            .is_ok_and(|name| name == "main" || name == "_main")
    }));

    let linkers = if cfg!(windows) {
        vec!["cc", "clang", "gcc", "cl", "link"]
    } else {
        vec!["cc", "clang", "gcc"]
    };
    let on_path = linkers.iter().any(|name| {
        Command::new(name)
            .arg(if *name == "link" || *name == "cl" {
                "/?"
            } else {
                "--version"
            })
            .output()
            .is_ok()
    });
    let available = on_path || msvc_installed();
    if available {
        let executable = directory.join(if cfg!(windows) {
            "program.exe"
        } else {
            "program"
        });
        successful(
            cli()
                .arg("build")
                .arg(fixture("program.stl"))
                .arg("-o")
                .arg(&executable),
        );
        assert_eq!(Command::new(executable).status().unwrap().code(), Some(42));
        let void_executable = directory.join(if cfg!(windows) { "void.exe" } else { "void" });
        successful(
            cli()
                .arg("build")
                .arg(fixture("void.stl"))
                .arg("-o")
                .arg(&void_executable),
        );
        assert_eq!(
            Command::new(void_executable).status().unwrap().code(),
            Some(0)
        );
    }
}

fn msvc_installed() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let Some(program_files) = std::env::var_os("ProgramFiles(x86)") else {
        return false;
    };
    let vswhere =
        PathBuf::from(program_files).join("Microsoft Visual Studio/Installer/vswhere.exe");
    Command::new(vswhere)
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .is_ok_and(|output| output.status.success() && !output.stdout.is_empty())
}

#[test]
fn native_float_remainder_matches_rust() {
    let directory = TestDirectory::new();
    let object = directory.join(if cfg!(windows) {
        "float.obj"
    } else {
        "float.o"
    });
    successful(
        cli()
            .arg("build")
            .arg(fixture("float.stl"))
            .arg("-o")
            .arg(&object)
            .args(["--emit=obj", "-O2"]),
    );
    let harness = directory.join("harness.rs");
    fs::write(
        &harness,
        r#"
unsafe extern "C" {
    fn steel_rem(x: f64, y: f64) -> f64;
    fn steel_guard(flag: u8, divisor: i32) -> u8;
    fn steel_byte(x: u8, y: u8) -> u8;
    fn steel_i64(x: i64, y: i64) -> i64;
}

fn check(x: f64, y: f64) {
    let actual = unsafe { steel_rem(x, y) };
    let expected = x % y;
    assert!(actual.to_bits() == expected.to_bits() || (actual.is_nan() && expected.is_nan()),
        "{x:?} % {y:?}: {actual:?} != {expected:?}");
}
fn main() {
    assert_eq!(unsafe { steel_guard(1, 0) }, 1);
    assert_eq!(unsafe { steel_guard(0, 2) }, 1);
    assert_eq!(unsafe { steel_guard(0, 8) }, 0);
    assert_eq!(unsafe { steel_byte(250, 10) }, 4);
    assert_eq!(unsafe { steel_i64(9, 4) }, 32);
    let cases = [0.0, -0.0, 5.5, -5.5, f64::from_bits(1), 1e-300, 1e300,
        f64::INFINITY, f64::NEG_INFINITY, f64::NAN];
    for x in cases { for y in cases { check(x, y); } }
    let mut seed = 0x1234_5678_9abc_def0_u64;
    for _ in 0..256 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let x = f64::from_bits(seed);
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        check(x, f64::from_bits(seed));
    }
}
"#,
    )
    .unwrap();
    let executable = directory.join(if cfg!(windows) {
        "harness.exe"
    } else {
        "harness"
    });
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    successful(
        Command::new(rustc)
            .arg(&harness)
            .arg("-C")
            .arg(format!("link-arg={}", object.display()))
            .arg("-o")
            .arg(&executable),
    );
    successful(&mut Command::new(executable));
}

#[test]
fn structured_programs_run_on_both_targets() {
    let directory = TestDirectory::new();
    for (name, expected) in [
        ("flow.stl", 120),
        ("structs.stl", 36),
        ("token.stl", 42),
        ("slice_sum.stl", 42),
        ("periodic.stl", 42),
        ("identifier.stl", 0),
        ("core.stl", 0),
    ] {
        successful(cli().arg("check").arg(fixture(name)));
        for level in ["-O0", "-O2"] {
            let wasm = directory.join("structured.wasm");
            successful(
                cli()
                    .arg("build")
                    .arg(fixture(name))
                    .arg("-o")
                    .arg(&wasm)
                    .args(["--target=wasm32-wasip1", level]),
            );
            let bytes = fs::read(&wasm).unwrap();
            wasmparser::Validator::new().validate_all(&bytes).unwrap();
            let script = "const fs=require('fs');let exit;const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const f=new WebAssembly.Instance(m,{wasi_snapshot_preview1:{proc_exit:n=>{exit=n;throw Error('exit')}}}).exports;try{f._start()}catch(e){if(exit===undefined)throw e}if(exit!==Number(process.argv[2]))throw Error('exit '+exit)";
            match Command::new("node")
                .arg("-e")
                .arg(script)
                .arg(&wasm)
                .arg(expected.to_string())
                .output()
            {
                Ok(output) => assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => panic!("cannot run node: {error}"),
            }
            let object = directory.join(if cfg!(windows) {
                "structured.obj"
            } else {
                "structured.o"
            });
            successful(
                cli()
                    .arg("build")
                    .arg(fixture(name))
                    .arg("-o")
                    .arg(&object)
                    .args(["--emit=obj", level]),
            );
            let bytes = fs::read(object).unwrap();
            object::File::parse(bytes.as_slice()).unwrap();
            if msvc_installed()
                || ["cc", "clang", "gcc", "cl", "link"]
                    .iter()
                    .any(|name| Command::new(name).arg("--version").output().is_ok())
            {
                let exe = directory.join(if cfg!(windows) {
                    "structured.exe"
                } else {
                    "structured"
                });
                successful(
                    cli()
                        .arg("build")
                        .arg(fixture(name))
                        .arg("-o")
                        .arg(&exe)
                        .arg(level),
                );
                assert_eq!(Command::new(exe).status().unwrap().code(), Some(expected));
            }
        }
    }
}

#[test]
fn wasm_capability_erasure_and_resource_manifest() {
    let directory = TestDirectory::new();
    let source = directory.join("capabilities.stl");
    let wasm = directory.join("capabilities.wasm");
    fs::write(
        &source,
        "struct Point { x: i32, y: i32 } \
         fn emit(point: Point, io: FsWriteCap) -> i32 { wasi_write_byte(io, 65); point.x } \
         fn main(io: FsWriteCap) -> i32 { let p = Point { x: 42, y: 0 }; emit(p, io) }",
    )
    .unwrap();
    successful(
        cli()
            .arg("build")
            .arg(&source)
            .arg("-o")
            .arg(&wasm)
            .args(["--target=wasm32-wasip1", "-O0"]),
    );
    let bytes = fs::read(&wasm).unwrap();
    assert!(bytes.starts_with(b"\0asm\x01\0\0\0"));
    wasmparser::Validator::new().validate_all(&bytes).unwrap();
    let manifest = wasmparser::Parser::new(0)
        .parse_all(&bytes)
        .find_map(|payload| match payload.unwrap() {
            wasmparser::Payload::CustomSection(section) if section.name() == "steel.manifest" => {
                Some(serde_json::from_slice::<serde_json::Value>(section.data()).unwrap())
            }
            _ => None,
        })
        .expect("steel.manifest custom section");
    assert_eq!(manifest["abi_version"], "0.1");
    assert_eq!(manifest["capabilities"], serde_json::json!(["FsWriteCap"]));
    assert_eq!(manifest["max_stack_bytes"], 64);

    let script = r#"
const fs = require('fs');
let instance;
let exit;
let output = '';
const wasi = {
  fd_write(fd, iovs, count, written) {
    const view = new DataView(instance.exports.memory.buffer);
    let total = 0;
    for (let i = 0; i < count; i++) {
      const ptr = view.getUint32(iovs + i * 8, true);
      const len = view.getUint32(iovs + i * 8 + 4, true);
      output += Buffer.from(instance.exports.memory.buffer, ptr, len).toString('utf8');
      total += len;
    }
    view.setUint32(written, total, true);
    return 0;
  },
  proc_exit(code) { exit = code; throw new Error('exit'); }
};
instance = new WebAssembly.Instance(new WebAssembly.Module(fs.readFileSync(process.argv[1])), {wasi_snapshot_preview1: wasi});
const f = instance.exports;
if (f.main.length !== 0 || f.emit.length !== 1) throw new Error('capability parameters were not erased');
try { f._start(); } catch (error) { if (exit !== 42) throw error; }
if (output !== 'A' || exit !== 42) throw new Error(`output=${output}, exit=${exit}`);
"#;
    match Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(&wasm)
        .output()
    {
        Ok(output) => assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => panic!("cannot run node: {error}"),
    }

    let clock_source = directory.join("clock.stl");
    let clock_wasm = directory.join("clock.wasm");
    fs::write(
        &clock_source,
        "fn main(clock: ClockCap) -> i32 { wasi_clock_now(clock); 0 }",
    )
    .unwrap();
    successful(
        cli()
            .arg("build")
            .arg(&clock_source)
            .arg("-o")
            .arg(&clock_wasm)
            .args(["--target=wasm32-wasip1", "-O0"]),
    );
    let clock_bytes = fs::read(&clock_wasm).unwrap();
    wasmparser::Validator::new()
        .validate_all(&clock_bytes)
        .unwrap();
    let clock_manifest = wasmparser::Parser::new(0)
        .parse_all(&clock_bytes)
        .find_map(|payload| match payload.unwrap() {
            wasmparser::Payload::CustomSection(section) if section.name() == "steel.manifest" => {
                Some(serde_json::from_slice::<serde_json::Value>(section.data()).unwrap())
            }
            _ => None,
        })
        .expect("steel.manifest custom section");
    assert_eq!(
        clock_manifest["capabilities"],
        serde_json::json!(["ClockCap"])
    );
    let clock_script = r#"
const fs = require('fs');
let instance;
let exit;
const wasi = {
  clock_time_get(id, precision, pointer) {
    new DataView(instance.exports.memory.buffer).setBigUint64(pointer, 123456789n, true);
    return 0;
  },
  proc_exit(code) { exit = code; throw new Error('exit'); }
};
instance = new WebAssembly.Instance(new WebAssembly.Module(fs.readFileSync(process.argv[1])), {wasi_snapshot_preview1: wasi});
if (instance.exports.main.length !== 0) throw new Error('capability parameter was not erased');
try { instance.exports._start(); } catch (error) { if (exit !== 0) throw error; }
if (exit !== 0) throw new Error(`exit=${exit}`);
"#;
    match Command::new("node")
        .arg("-e")
        .arg(clock_script)
        .arg(&clock_wasm)
        .output()
    {
        Ok(output) => assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => panic!("cannot run node: {error}"),
    }
}

#[test]
fn native_backend_accepts_erased_capability_signatures() {
    let directory = TestDirectory::new();
    let source = directory.join("native_capability.stl");
    let object_path = directory.join(if cfg!(windows) {
        "native_capability.obj"
    } else {
        "native_capability.o"
    });
    fs::write(
        &source,
        "fn relay(io: FsWriteCap) -> i32 { 42 } fn main(io: FsWriteCap) -> i32 { relay(io) }",
    )
    .unwrap();
    successful(
        cli()
            .arg("build")
            .arg(&source)
            .arg("-o")
            .arg(&object_path)
            .arg("--emit=obj"),
    );
    let bytes = fs::read(&object_path).unwrap();
    let object = object::File::parse(bytes.as_slice()).unwrap();
    assert!(object.symbols().any(|symbol| {
        symbol
            .name()
            .is_ok_and(|name| name == "main" || name == "_main")
    }));
    let executable = directory.join(if cfg!(windows) {
        "native_capability.exe"
    } else {
        "native_capability"
    });
    if ["cc", "clang", "gcc", "cl", "link"]
        .iter()
        .any(|name| Command::new(name).arg("--version").output().is_ok())
        || msvc_installed()
    {
        successful(cli().arg("build").arg(&source).arg("-o").arg(&executable));
        assert_eq!(Command::new(executable).status().unwrap().code(), Some(42));
    }
}

#[test]
fn native_simd_respects_tails_unequal_slices_and_cold_traps() {
    if !msvc_installed()
        && !["cc", "gcc", "clang"]
            .iter()
            .any(|tool| Command::new(tool).arg("--version").output().is_ok())
    {
        return;
    }
    let tmp = TestDirectory::new();
    let file = tmp.join("vectors.stl");
    let exe = tmp.join(if cfg!(windows) {
        "vectors.exe"
    } else {
        "vectors"
    });
    let src = include_str!("../../../examples/simd.stl");
    let functions = "fn conditional(a:&[i32],b:&[i32])->i32 {
        let mut x=0; let mut i:usize=0;
        while i<a.len() {if a[i]>0 {x=x+b[i];} i=i+1;} x }
        fn guarded(x:i32)->i32 {if x>0 {123/x}else{0}}
        fn min(x:i32,y:i32)->i32 {if x<y{x}else{y}}
        fn clipped(a:&[i32],n:usize,low:i32)->i32 {
            let mut x=7;let mut i:usize=0;
            while i<n {let v=a[i]; x=x-if v<=low {low}else{v};i=i+1;} x }
        fn mixed(n:usize,s:i32)->i32 {
            let a=[3,s,12]; let b=[s,4,11,s-1,2];
            let mut x=19;let mut i:usize=0;
            while i<n {x=x-a[i%3]*b[i%5];i=i+1;} x }
        fn several(n:usize,a:i32,b:i32)->i32 {
            let v=[a,b];let mut x=0;let mut i:usize=0;
            while i<n {x=x+v[i%2];i=i+1;}x }
        fn alternating(n:usize,s:i32)->i32 {
            let a=[5,s,11];let mut x=0;let mut i:usize=0;
            while i<n {if x<s {x=x+a[i%3];}else{x=x-a[i%3];} i=i+1;}x }
        fn score(n:usize,seed:i32)->i32{
            let a=[seed,7,3]; let mut i:usize=0; let mut x=3;
            while i<n {x=6*x-a[i%3]; i=i+1;} x }";
    let array = "[99,1,-2,3,-4,5,-6,7,-8,9,-10,11,-12,13,-14,15,-16,17,-18,19,-20,21]";
    for (level, cpu) in [
        ("-O2", "--cpu=generic"),
        ("-O3", "--cpu=generic"),
        ("-O3", "--cpu=native"),
    ] {
        let mut checks = String::new();
        for n in 0i32..=21 {
            let mut sum = 0;
            let mut dot = 0;
            let mut pos = 0;
            let mut clipped = 7;
            let mut mixed = 19;
            let mut alternating = 0;
            for i in 1..=n {
                sum += if i % 2 == 1 { i } else { -i };
                dot += i * i;
                clipped -= if i % 2 == 1 { i } else { (-i).max(-4) };
                let j = (i - 1) as usize;
                mixed -= [3, 7, 12][j % 3] * [7, 4, 11, 6, 2][j % 5];
                let d = [5, 7, 11][j % 3];
                alternating += if alternating < 7 { d } else { -d };
                if i % 2 == 1 {
                    pos += i;
                }
            }
            checks.push_str(&format!(
                "if sum(&a[1..{}])!={sum} {{return 1;}}
                if dot(&a[1..{}],&a[1..])!={dot} {{return 2;}}
                if positive(&a[1..{}])!={pos} {{return 3;}}
                if clipped(&a[1..],{n},-4)!={clipped} {{return 7;}}
                if mixed({n},7)!={mixed} {{return 8;}}
                if alternating({n},7)!={alternating} {{return 9;}}",
                n + 1,
                n + 1,
                n + 1
            ));
        }
        let expected = (0..173).fold(3i32, |x, i| {
            x.wrapping_mul(6).wrapping_sub([11, 7, 3][i % 3])
        });
        fs::write(
            &file,
            format!(
                "{src} {functions} fn main()->i32{{let a={array};
            {checks}
            if guarded(0)!=0 {{return 4;}}
            if conditional(&a[2..3],&a[..0])!=0 {{return 5;}}
            if score(173,11)!={expected} {{return 6;}}
            if min(-7,11)!=-7 || min(6,-19)!=-19 {{return 10;}}
            if several(19,7,3)!=97 {{return 11;}}
            42}}"
            ),
        )
        .unwrap();
        successful(
            cli()
                .args(["build", level, cpu])
                .arg(&file)
                .arg("-o")
                .arg(&exe),
        );
        assert_eq!(Command::new(&exe).status().unwrap().code(), Some(42));
        fs::write(
            &file,
            format!("{src} fn main()->i32{{let a={array};dot(&a[1..],&a[1..21])}}"),
        )
        .unwrap();
        successful(
            cli()
                .args(["build", level, cpu])
                .arg(&file)
                .arg("-o")
                .arg(&exe),
        );
        let status = Command::new(&exe).status().unwrap();
        #[cfg(windows)]
        assert_eq!(status.code(), Some(0xc000001du32 as i32));
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            assert!(matches!(status.signal(), Some(4 | 5)));
        }
    }
}

#[test]
fn cpu_selection_is_native_only() {
    let temp = TestDirectory::new();
    let output = temp.join("no-output.o");
    for args in [
        ["--cpu=avx9", "-O3"],
        ["--cpu=native", "--agent"],
        ["--cpu=avx2", "--target=wasm32-wasip1"],
        ["--cpu=generic", "--agent"],
    ] {
        let result = cli()
            .args(["build", "examples.stl"])
            .args(args)
            .arg("-o")
            .arg(&output)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(!output.exists());
    }
    let input = temp.join("avx.stl");
    fs::write(&input, include_str!("../../../examples/simd.stl")).unwrap();
    let result = cli()
        .arg("build")
        .arg(&input)
        .args([
            "--cpu",
            "avx2",
            "--emit=obj",
            "-O3",
            "--message-format=json",
            "-o",
        ])
        .arg(&output)
        .output()
        .unwrap();
    if steel_codegen::NativeCpu::avx2_available() {
        assert!(result.status.success(), "{:?}", result.stderr);
        let bytes = fs::read(output).unwrap();
        assert_eq!(
            object::File::parse(bytes.as_slice())
                .unwrap()
                .architecture(),
            object::Architecture::X86_64
        );
    } else {
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&result.stderr).contains("E4016"));
        assert!(!output.exists());
    }
}

#[test]
fn native_leaf_functions_handle_long_unaligned_slices_and_wrapping_values() {
    if !msvc_installed()
        && !["cc", "gcc", "clang"]
            .iter()
            .any(|tool| Command::new(tool).arg("--version").output().is_ok())
    {
        return;
    }
    let dir = TestDirectory::new();
    let file = dir.join("leaves.stl");
    let exe = dir.join(if cfg!(windows) {
        "leaves.exe"
    } else {
        "leaves"
    });
    let values: Vec<i32> = (0..344i32).map(|n| n.wrapping_mul(123456789)).collect();
    let mut checks = String::new();
    for offset in 0..8 {
        let n = 289 + offset;
        let xs = &values[offset..offset + n];
        let ys = &values[8..8 + n];
        let sum = xs.iter().copied().fold(0i32, i32::wrapping_add);
        let pos = xs.iter().fold(0i32, |acc, &v| acc.wrapping_add(v.max(0)));
        let neg = xs.iter().fold(9i32, |acc, &v| acc.wrapping_sub(v.min(0)));
        let prod = xs
            .iter()
            .zip(ys)
            .fold(0i32, |acc, (&x, &y)| acc.wrapping_add(x.wrapping_mul(y)));
        let squares = xs
            .iter()
            .fold(0i32, |acc, &v| acc.wrapping_add(v.wrapping_mul(v)));
        let end = offset + n;
        checks.push_str(&format!(
            "
            if sum(&a[{offset}..{end}])!={sum} {{return 1;}}
            if dot(&a[{offset}..{end}],&a[8..])!={prod} {{return 2;}}
            if positive(&a[{offset}..{end}])!={pos} {{return 3;}}
            if negative(&a[{offset}..],{n})!={neg} {{return 4;}}
            if squares(&a[{offset}..{end}])!={squares} {{return 5;}}"
        ));
    }
    let src = include_str!("../../../examples/simd.stl");
    let small = include_str!("../../../examples/small.stl");
    fs::write(
        &file,
        format!(
            "{src} {small}
        fn squares(a:&[i32])->i32 {{
            let mut x=0;let mut i:usize=0;
            while i<a.len() {{x=x+a[i]*a[i]; i=i+1;}} x }}
        fn negative(a:&[i32],n:usize)->i32 {{
            let mut x=9;let mut i:usize=0;
            while i<n {{let v=a[i];x=x-if 0<=v {{0}}else{{v}};i=i+1;}} x }}
        fn main()->i32{{let a={values:?};
            {checks}
            if add(2147483647,2)!=-2147483647 {{return 6;}}
            if score(1,2)!=5 || score(8,3)!=2 {{return 7;}}
            if smaller(-4,3)!=-4 {{return 8;}}
            42}}"
        ),
    )
    .unwrap();
    for cpu in ["--cpu=native", "--cpu=generic"] {
        successful(
            cli()
                .args(["build", "-O3", cpu])
                .arg(&file)
                .arg("-o")
                .arg(&exe),
        );
        assert_eq!(Command::new(&exe).status().unwrap().code(), Some(42));
    }
}

#[test]
fn inlined_vector_expressions_match_checked_scalar_execution() {
    if !msvc_installed()
        && !["cc", "gcc", "clang"]
            .iter()
            .any(|tool| Command::new(tool).arg("--version").output().is_ok())
    {
        return;
    }
    let dir = TestDirectory::new();
    let file = dir.join("kernels.stl");
    let exe = dir.join(if cfg!(windows) {
        "kernels.exe"
    } else {
        "kernels"
    });
    let mut src = include_str!("../../../examples/kernels.stl").to_owned();
    // Equality at the threshold distinguishes strict from inclusive comparisons.
    let mut checks = String::new();
    let values: Vec<i32> = (0..72i32)
        .map(|i| {
            if i % 5 == 0 {
                -3
            } else {
                i.wrapping_mul(123456789)
            }
        })
        .collect();
    for (index, op) in ["<", "<=", ">", ">=", "==", "!="].iter().enumerate() {
        src.push_str(&format!(
            "fn choose{index}(x:i32,y:i32)->i32{{if x{op}y{{x+1}}else{{x}}}}
        fn select{index}(a:&[i32],y:i32)->i32{{let mut i:usize=0;let mut s=11;
        while i<a.len(){{s=s+choose{index}(a[i],y);i=i+1;}}s}}"
        ));
        let result = values[..69].iter().copied().fold(11i32, |s, x| {
            let yes = [x < -3, x <= -3, x > -3, x >= -3, x == -3, x != -3][index];
            s.wrapping_add(x).wrapping_add(i32::from(yes))
        });
        checks.push_str(&format!(
            "if select{index}(&a[..69],-3)!={result}{{return {};}}",
            index + 10
        ));
    }
    for n in (0..=17).chain([31, 32, 33, 63, 64, 65]) {
        let mut distance = 0i32;
        let mut deviations = 0i32;
        let mut weighted = -3i32;
        for i in 0..n {
            let (x, y) = (values[i + 1], values[i + 2]);
            distance = distance.wrapping_add(x.wrapping_sub(y).wrapping_pow(2));
            deviations = deviations.wrapping_add(if x >= -3 {
                x.wrapping_add(3)
            } else {
                (-3i32).wrapping_sub(x)
            });
            weighted = weighted.wrapping_sub(x.wrapping_mul(-3).wrapping_add(y));
        }
        checks.push_str(&format!(
            "if distance(&a[1..{}],&a[2..])!={distance}{{return 1;}}
            if deviations(&a[1..{}],-3)!={deviations}{{return 2;}}
            if weighted(&a[1..{}],&a[2..],-3)!={weighted}{{return 3;}}",
            n + 1,
            n + 1,
            n + 1
        ));
    }
    fs::write(
        &file,
        format!("{src} fn main()->i32{{let a={values:?};{checks} 42}}"),
    )
    .unwrap();
    for args in [
        ["-O2", "--cpu=generic"],
        ["-O3", "--cpu=generic"],
        ["-O3", "--cpu=native"],
    ] {
        successful(cli().arg("build").args(args).arg(&file).arg("-o").arg(&exe));
        assert_eq!(
            Command::new(&exe).status().unwrap().code(),
            Some(42),
            "{args:?}"
        );
    }
    fs::write(
        &file,
        format!("{src} fn main()->i32{{let a={values:?};distance(&a[..65],&a[..64])}}"),
    )
    .unwrap();
    successful(
        cli()
            .args(["build", "-O3", "--cpu=native"])
            .arg(file)
            .arg("-o")
            .arg(&exe),
    );
    let status = Command::new(exe).status().unwrap();
    #[cfg(windows)]
    assert_eq!(status.code(), Some(0xc000001du32 as i32));
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert!(matches!(status.signal(), Some(4 | 5)));
    }
}

#[test]
fn native_periodic_leafs_match_wrapping_reference_for_all_short_periods() {
    if !msvc_installed()
        && !["cc", "gcc", "clang"]
            .iter()
            .any(|tool| Command::new(tool).arg("--version").output().is_ok())
    {
        return;
    }
    let dir = TestDirectory::new();
    let file = dir.join("periods.stl");
    let exe = dir.join(if cfg!(windows) {
        "periods.exe"
    } else {
        "periods"
    });
    let mut functions = String::new();
    let mut checks = String::new();
    for period in 2usize..=16 {
        let entries = (0..period)
            .map(|i| format!("s+{i}"))
            .collect::<Vec<_>>()
            .join(",");
        for (name, multiplier, quadratic) in [
            ("sum", 1i32, true),
            ("affine", 6, false),
            ("linear", 1, false),
        ] {
            let (params, args) = if period % 3 == 0 {
                ("s:i32,n:usize", "-31,n")
            } else {
                ("n:usize,s:i32", "n,-31")
            };
            let term = if quadratic { "v*s" } else { "v" };
            functions.push_str(&format!(
                "fn {name}{period}({params})->i32{{
                let a=[{entries}];let mut i:usize=0;let mut x=17;
                while i<n {{let v=a[i%{period}]; x=x*{multiplier}-{term};i=i+1;}}x}}\n"
            ));
            for n in [0, 1, period - 1, period, period + 1, 73, 512] {
                let expected = (0..n).fold(17i32, |x, i| {
                    let v = -31 + (i % period) as i32;
                    x.wrapping_mul(multiplier)
                        .wrapping_sub(if quadratic { v * (-31) } else { v })
                });
                let call = args.replace('n', &n.to_string());
                checks.push_str(&format!(
                    "if {name}{period}({call})!={expected} {{return {period};}}\n"
                ));
            }
        }
    }
    for (id, k) in [37i32, 2000, 20000000].into_iter().enumerate() {
        functions.push_str(&format!(
            "fn prefixes{id}(s:i32,n:usize)->i32{{
            let a=[s+{k},s-{k},s*2];let mut x=0;let mut i:usize=0;
            while i<n {{x=x+a[i%3];i=i+1;}}x}}"
        ));
        for n in [1, 2, 3, 151, 152, 153] {
            let expected = (0..n).fold(0i32, |x, i| x.wrapping_add([3 + k, 3 - k, 6][i % 3]));
            checks.push_str(&format!("if prefixes{id}(3,{n})!={expected}{{return 24;}}"));
        }
    }
    fs::write(&file, format!("{functions} fn main()->i32{{{checks} 42}}")).unwrap();
    successful(cli().args(["build", "-O3"]).arg(file).arg("-o").arg(&exe));
    assert_eq!(Command::new(exe).status().unwrap().code(), Some(42));
}

#[test]
fn checked_access_traps_before_read_or_write() {
    let temp = TestDirectory::new();
    let source = temp.join("bounds.stl");
    for (i, source_text) in [
        include_str!("fixtures/bounds.stl"),
        "fn main()->i32 {let mut a = [5,7]; a[2]=55; 0}",
        "fn main()->i32 {let a = [5,7]; let s=&a[2..1]; 0}",
        "fn main()->i32 {let a = [5,7]; let s=&a[..3]; 0}",
        "fn main()->i32 {let a = [5,7]; let i = -1; a[i]}",
    ]
    .iter()
    .enumerate()
    {
        fs::write(&source, source_text).unwrap();
        for level in ["-O0", "-O2"] {
            let wasm = temp.join("bounds.wasm");
            successful(
                cli()
                    .arg("build")
                    .arg(&source)
                    .arg("-o")
                    .arg(&wasm)
                    .args(["--target=wasm32-wasip1", level]),
            );
            wasmparser::Validator::new()
                .validate_all(&fs::read(&wasm).unwrap())
                .unwrap();
            let script = r#"
const m=new WebAssembly.Module(require('fs').readFileSync(process.argv[1]));
const f=new WebAssembly.Instance(m,{wasi_snapshot_preview1:{proc_exit(){throw Error("unexpected exit")}}}).exports;
require("node:assert/strict").throws(()=>f.main(),e=>e instanceof WebAssembly.RuntimeError && /unreachable/.test(e));
"#;
            if Command::new("node").arg("--version").output().is_ok() {
                successful(Command::new("node").arg("-e").arg(script).arg(&wasm));
            }
            if (i < 2 || i == 4)
                && (msvc_installed() || Command::new("cc").arg("--version").output().is_ok())
            {
                let exe = temp.join(if cfg!(windows) { "trap.exe" } else { "trap" });
                successful(
                    cli()
                        .arg("build")
                        .arg(&source)
                        .arg("-o")
                        .arg(&exe)
                        .arg(level),
                );
                let status = Command::new(&exe).status().unwrap();
                #[cfg(windows)]
                assert_eq!(
                    status.code(),
                    Some(0xc000001du32 as i32),
                    "expected an illegal instruction trap for {source_text}"
                );
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    assert!(
                        matches!(status.signal(), Some(4 | 5)),
                        "expected SIGILL or SIGTRAP for {source_text}"
                    );
                }
            }
        }
    }
}

#[test]
fn reduction_results_match_on_extremes_and_partial_periods() {
    let dir = TestDirectory::new();
    let wasm = dir.join("periodic.wasm");
    let source = fixture("periodic.stl");
    for level in ["-O0", "-O2"] {
        successful(
            cli()
                .args(["build", level, "--target=wasm32-wasip1"])
                .arg(&source)
                .arg("-o")
                .arg(&wasm),
        );
        assert!(steel_verify::verify(&fs::read(&wasm).unwrap()).is_err());
        if Command::new("node").arg("--version").output().is_ok() {
            let script = r#"
const assert = require('node:assert/strict');
const mod = new WebAssembly.Module(require('node:fs').readFileSync(process.argv[1]));
const f = new WebAssembly.Instance(mod,{wasi_snapshot_preview1:{proc_exit(){}}}).exports;
for(const seed of [-2147483648,-13,0,2,2147483647]){
    let value=19, x=seed, y=255;
    const a=[3,seed,12], b=[seed,4,11,(seed-1)|0,2];
    for(let n=0;n<=520;n++){
        assert.equal(f.mixed(seed,n),value);
        assert.equal(f.feedback(seed,n),x);
        assert.equal(f.feedback8(255,n),y);
        x=(Math.imul(5,x)-[seed,42,(seed-1)|0][n%3])|0;
        y=(y*6+255)&255;
        assert.equal(f.small(255,n),(2+255*n)&255);
        assert.equal(f.wide(9223372036854775807n,n),BigInt.asIntN(64,9223372036854775807n*BigInt(n)));
        value=(value-Math.imul(a[n%3],b[n%5]))|0;
    }
}
if(process.argv[2]==='-O2'){
    assert.equal(f.wide(1n,-1),4294967295n);
    assert.equal(f.small(1,-1),1);
}
"#;
            successful(
                Command::new("node")
                    .arg("-e")
                    .arg(script)
                    .arg(&wasm)
                    .arg(level),
            );
        }
        successful(
            cli()
                .args(["build", level, "--agent"])
                .arg(&source)
                .arg("-o")
                .arg(&wasm),
        );
        let report = steel_verify::verify(&fs::read(&wasm).unwrap()).unwrap();
        assert_eq!(report.inputs, 0);
        successful(Command::new(env!("CARGO_BIN_EXE_steel-verify")).arg(&wasm));
    }
}

#[test]
fn invalid_structured_programs_stop_before_emission() {
    let directory = TestDirectory::new();
    let source = directory.join("invalid.stl");
    let output_path = directory.join("invalid.wasm");
    for (program, code) in [
        ("fn main() { break; }", "E2014"),
        ("fn main() { let x = 1; x = 2; }", "E2021"),
        (
            "struct P { x: i32 } fn main() -> i32 { let p = P { x: 1 }; p.y }",
            "E1106",
        ),
        ("fn main() -> i32 { if true { 1 } else { false } }", "E2008"),
    ] {
        fs::write(&source, program).unwrap();
        for command in ["check", "emit-mir", "build"] {
            let mut process = cli();
            process.arg(command).arg(&source);
            if command == "build" {
                process
                    .arg("-o")
                    .arg(&output_path)
                    .arg("--target=wasm32-wasip1");
            }
            let output = process.output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(errors.contains(code), "{errors}");
            assert!(!output_path.exists());
        }
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn profile_feedback_preserves_fused_results_fallbacks_and_bounds_traps() {
    let dir = TestDirectory::new();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let input = examples.join("fusion.stl");
    let profile = dir.join("training.pgo");
    let build = |mode: &str, cpu: &str| {
        let object = dir.join(&format!("{mode}.obj"));
        let mut build = cli();
        build
            .args(["build", "--emit=obj", "-O3", "--cpu", cpu])
            .arg(&input)
            .arg("-o")
            .arg(&object);
        match mode {
            "train" => {
                build.arg("--profile-generate");
            }
            "hot" => {
                build.arg("--profile-use").arg(&profile);
            }
            _ => {}
        }
        successful(&mut build);
        let bytes = fs::read(&object).unwrap();
        let object_file = object::File::parse(&*bytes).unwrap();
        assert_eq!(
            object_file
                .symbols()
                .any(|s| s.is_undefined() && s.name() == Ok("__steel_profile_v1")),
            mode == "train"
        );
        let executable = dir.join(&format!("{mode}{}", std::env::consts::EXE_SUFFIX));
        let mut driver = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
        if mode == "train" {
            driver.args(["--cfg", "training"]);
        }
        successful(
            driver
                .arg(examples.join("profile.rs"))
                .arg("--edition=2024")
                .arg("-C")
                .arg(format!("link-arg={}", object.display()))
                .arg("-o")
                .arg(&executable),
        );
        (
            executable,
            object_file
                .symbols()
                .find(|s| s.name() == Ok("recurrence"))
                .and_then(|s| s.section_index())
                .map(|idx| {
                    use object::{Object as _, ObjectSection};
                    object_file
                        .section_by_index(idx)
                        .unwrap()
                        .data()
                        .unwrap()
                        .to_vec()
                })
                .unwrap(),
        )
    };
    let (train, _) = build("train", "native");
    let samples = String::from_utf8(successful(&mut Command::new(train)).stdout).unwrap();
    assert!(samples.starts_with("steel-pgo-v1"));
    for row in [
        "combined 32 72",
        "nested 17 4",
        "paired 32 36",
        "recurrence 32 36",
        "total 32 144",
    ] {
        assert!(samples.lines().any(|s| s == row), "{samples}");
    }
    fs::write(&profile, samples).unwrap();
    let (generic, _) = build("generic", "generic");
    successful(&mut Command::new(generic));
    let (base, normal_text) = build("base", "native");
    successful(&mut Command::new(base));
    let (hot, hot_text) = build("hot", "native");
    assert_ne!(normal_text, hot_text);
    successful(&mut Command::new(&hot));
    let status = Command::new(hot)
        .arg("--trap")
        .current_dir(&dir.0)
        .status()
        .unwrap();
    #[cfg(windows)]
    assert_eq!(status.code(), Some(0xc000001du32 as i32));
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert!(matches!(status.signal(), Some(4 | 5)));
    }
}

#[test]
fn rejects_malformed_profiles_and_incompatible_modes_before_emitting() {
    let dir = TestDirectory::new();
    let input = fixture("program.stl");
    let output = dir.join("bad.obj");
    let path = dir.join("bad.pgo");
    for args in [
        &["--profile-generate", "--emit=obj", "-O2"][..],
        &["--profile-generate", "-O3"],
        &["--agent", "--profile-use=x", "-O3"],
        &["--profile-generate", "--profile-use=x", "--emit=obj", "-O3"],
        &["--target=wasm32-wasip1", "--profile-generate", "-O3"],
    ] {
        let status = cli()
            .arg("build")
            .arg(&input)
            .arg("-o")
            .arg(&output)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(status.status.code(), Some(2));
    }
    for s in [
        "bad".to_owned(),
        "steel-pgo-v1\nnot_defined 32 10".to_owned(),
        "x".repeat(1048577),
    ] {
        fs::write(&path, s).unwrap();
        let result = cli()
            .args(["build", "--emit=obj", "-O3", "--message-format=json"])
            .arg(&input)
            .arg("-o")
            .arg(&output)
            .arg(format!("--profile-use={}", path.display()))
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        let error: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
        assert_eq!(error["code"], "E4018");
    }
    assert!(!output.exists());
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn fused_streams_preserve_checked_accesses_after_cancellation() {
    let temp = TestDirectory::new();
    let src = temp.join("streams.stl");
    fs::write(
        &src,
        concat!(
            include_str!("../../../examples/streams.stl"),
            "
fn erased(a:&[i32],b:&[i32],n:usize)->i32{prefix(a,b,n)-prefix(b,a,n)}
fn trimmed(a:&[i32],b:&[i32])->i32{pipeline(a,b) - cross(a,b)*2}
fn exact(a:&[i32],b:&[i32])->i32{prefix(a,b,17)+prefix(b,a,17)}
fn squared(a:&[i32])->i32{cross(a,a)}
fn reverse(a:&[i32],b:&[i32])->i32{features(b,a)}
fn band(a:&[i32],b:&[i32])->i32{minimum(a,b)-maximum(a,b)}
fn opposite(a:&[i32],b:&[i32])->i32{energy(a)-cross(a,b)}
fn strength(a:&[i32],b:&[i32])->i32{weighted(a,b)*2147483647}
fn across(a:&[i32],b:&[i32],c:&[i32])->i32{cross(a,b)+cross(a,c)}
fn reused(a:&[i32],b:&[i32])->i32{
    let mut i:usize=0; let mut s=0;
    while i<a.len(){
        let x=a[i]; let y=b[i];
        s=s+(x-y)*y;
        i=i+1;
    }
    s
}
fn contrast(a:&[i32],b:&[i32])->i32{
    let mut i:usize=0; let mut s=9;
    while i<a.len(){s=s+(a[i]-b[i]);i=i+1;}
    s
}
fn biased(a:&[i32],b:&[i32],k:i32)->i32{
    let mut i:usize=0; let mut s=k;
    while i<a.len(){s=s+(a[i]*b[i]+k);i=i+1;}
    s
}
fn drop_second(a:&[i32],b:&[i32])->i32{let ignored=cross(a,b);energy(a)}
"
        ),
    )
    .unwrap();
    let profile = temp.join("streams.pgo");
    fs::write(
        &profile,
        "steel-pgo-v1\npipeline 32 100\ncancelled 32 100\nweighted 32 100\nerased 32 100\ncontrast 32 100\nbiased 32 100\n",
    )
    .unwrap();
    for (cpu, hot) in [("generic", false), ("native", false), ("native", true)] {
        let name = format!("{cpu}-{hot}");
        let obj = temp.join(&format!("{name}.o"));
        let exe = temp.join(&format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let mut build = cli();
        build
            .args(["build", "-O3", "--emit=obj", "--cpu", cpu])
            .arg(&src)
            .arg("-o")
            .arg(&obj);
        if hot {
            build.arg("--profile-use").arg(&profile);
        }
        successful(&mut build);
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        successful(
            Command::new(rustc)
                .arg("--edition=2024")
                .arg(fixture("streams.rs"))
                .arg("-C")
                .arg(format!("link-arg={}", obj.display()))
                .arg("-o")
                .arg(&exe),
        );
        successful(&mut Command::new(&exe));
        for case in [
            "cancelled",
            "trimmed",
            "unused",
            "contrast",
            "reused",
            "biased",
            "stages",
            "reverse",
            "count",
            "wide",
            "third",
        ] {
            let status = Command::new(&exe)
                .arg(case)
                .current_dir(&temp.0)
                .status()
                .unwrap();
            #[cfg(windows)]
            assert_eq!(status.code(), Some(0xc000001du32 as i32), "{name} {case}");
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                assert!(matches!(status.signal(), Some(4 | 5)), "{name} {case}");
            }
        }
    }
}

// Call the actual exported leaves. Calling them from a Steel main would
// also allow the inliner or the module selector to eliminate the calls.
#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn native_leaves_keep_signed_flags_full_width_counts_and_slice_edges() {
    let temp = TestDirectory::new();
    let input = temp.join("arithmetic.stl");
    let obj = temp.join("arithmetic.o");
    let exe = temp.join(&format!("arithmetic{}", std::env::consts::EXE_SUFFIX));
    let mut src = include_str!("../../../examples/small.stl").to_owned();
    src.push_str(include_str!("../../../examples/simd.stl"));
    src.push_str(include_str!("../../../examples/scalars.stl"));
    src.push_str(include_str!("../../../examples/recurrences.stl"));
    src.push_str(
        "
        fn reverse_cap(x:i32,y:i32,z:i32)->i32{smaller(z,score(x,y))}
        fn reverse_add(x:i32,y:i32,z:i32)->i32{add(z,score(x,y))}
        fn live_add(x:i32,y:i32)->i32{add(x,score(x,y))}
        fn double_score(x:i32,y:i32)->i32{let t=score(x,y);add(t,t)}
        fn square_score(x:i32,y:i32)->i32{let t=score(x,y);t*t}
        fn credit(x:i32,y:i32)->i32{add(score(x,y),smaller(x,y))}
        fn reverse_credit(x:i32,y:i32)->i32{add(smaller(y,x),score(x,y))}
        fn recover(x:i32,y:i32)->i32{add(score(x,y),y)}
        fn low_twice(x:i32,y:i32)->i32{add(smaller(x,y),smaller(y,x))}
        fn product_pair(x:i32,y:i32)->i32{smaller(x,y)*(if y>=x{y}else{x})}
        fn other_order(x:i32,y:i32)->i32{add(if x==y{x*3+y}else{x-y*2},smaller(x,y))}
        fn other_arg(x:i32,y:i32,z:i32)->i32{add(score(x,y),smaller(x,z))}
        fn mixed15(seed:i32,n:usize)->i32{
            let a=[3,seed,12]; let b=[seed,4,11,seed-1,2];
            let mut i:usize=0;let mut s=13;
            while i<n{s=s-a[i%3]*b[i%5];i=i+1;}s
        }
        fn wide3(n:usize,x:i32)->i32{
            let a=[x,100000,3];let mut i:usize=0;let mut s=17;
            while i<n{s=s+a[i%3]*x;i=i+1;}s
        }
        fn offset_feedback(n:usize,seed:i32)->i32{
            let a=[seed,7];let mut i:usize=0;let mut x=17;
            while i<n{x=6*x-a[i%2];i=i+1;} x
        }
        fn swapped(n:usize,seed:i32)->i32{
            let a=[seed,7,3,2];let mut i:usize=0;let mut x=17;
            while i<n{if x>=seed{x=x+a[i%4];}else{x=x-a[i%4];}i=i+1;} x
        }
    ",
    );
    src.push_str(
        "
        fn live_arm(x:i32,y:i32,z:i32)->i32{if x<y{x+x+x+y+z}else{x-y-y}}
        fn pitch(x:i32)->i32{(x+x)*4-37}
        fn flip(x:i32)->i32{37-x}
    ",
    );
    // Reversed parameters put the polynomial input in EDX on Windows.
    for (scale, op) in [(1, "+"), (2, "-"), (4, "+"), (8, "-")] {
        src.push_str(&format!(
            "
        fn poly{scale}(n:usize,x:i32)->i32{{
            let a=[x,3];let mut i:usize=0;let mut s=11;
            while i<n{{s=s{op}(a[i%2]*x*{scale}+7);i=i+1;}}s
        }}"
        ));
    }
    for (name, initial) in [("plain", 0), ("offset", 37), ("large", i32::MAX)] {
        src.push_str(&format!(
            "
        fn {name}(seed:i32,n:usize)->i32{{
            let a=[seed,seed+1,seed-1,seed+2];
            let mut i:usize=0; let mut s={initial};
            while i<n{{s=s+a[i%4];i=i+1;}} s }}"
        ));
    }
    src.push_str(
        "
        fn capped(x:i32,y:i32,t:i32)->i32{smaller(add(x,y),t)}
        fn low_two(x:i32,y:i32,u:i32,v:i32)->i32{smaller(add(x,y),add(u,v))}
        fn score_cap(x:i32,y:i32,t:i32)->i32{smaller(score(x,y),t)}
        fn score_offset(x:i32,y:i32,t:i32)->i32{add(score(x,y),t)}
        fn add_min(x:i32,y:i32,t:i32)->i32{add(smaller(x,y),t)}
        fn sorted_sum(x:i32,y:i32)->i32{let lo=smaller(x,y);let hi=if x>y{x}else{y};add(lo,hi)}
        fn sum3(x:i32,y:i32,t:i32)->i32{add(add(x,y),t)}
        fn cap_const(x:i32,y:i32)->i32{smaller(add(x,y),180)}
        fn keep_x(x:i32,y:i32)->i32{add(score(x,y),x)}
        fn keep_cmp(x:i32,y:i32)->i32{smaller(score(x,y),x)}
        fn keep_expr(x:i32,y:i32)->i32{smaller(score(x,y),add(x,y))}
        fn twice_min(x:i32,y:i32)->i32{let lo=smaller(x,y);add(lo,lo)}
        fn low_high(x:i32,y:i32,z:i32)->i32{let lo=smaller(x,y);let hi=if x>=z{x}else{z};add(lo,hi)}
        fn high(x:i32,y:i32,u:i32,v:i32)->i32{let a=x-y;let b=u+v;if a>=b{a}else{b}}
        fn high_rev(x:i32,y:i32,u:i32,v:i32)->i32{let a=x-y;let b=u+v;if a<b{b}else{a}}
        fn low_rev(x:i32,y:i32,u:i32,v:i32)->i32{let a=x-y;let b=u+v;if a>b{b}else{a}}
        fn same_term(x:i32,y:i32,z:i32)->i32{smaller(x+z,y+z)}
        fn diff(x:i32,y:i32,z:i32)->i32{if x<y{x-z}else{y-z}}
        fn flipped(x:i32,y:i32,z:i32)->i32{if x<y{x-z}else{z-y}}
        fn weighted(x:i32,y:i32,z:i32)->i32{if x<y{z*x}else{y*z}}
        fn reverse(x:i32,y:i32)->i32{if y<=x{y-x*2}else{x+y*5}}
        fn wide_scale(x:i32,y:i32)->i32{if x>y{x-y*8}else{x*9+y*4}}
        fn factored(x:i32,y:i32)->i32{if x<y{x*9+y*63}else{x-y*2}}
        fn alt_scale(x:i32,y:i32)->i32{if y>=x{x*2+y*3}else{y-x*4}}
        fn equal(x:i32,y:i32)->i32{if x==y{x-y}else{x+y*4}}
        fn unequal(x:i32,y:i32)->i32{if x!=y{x*2+y}else{x-y*2}}
        fn same(x:i32)->i32{if x<x{x*3+x}else{x-x*2}}
        fn difference(a:&[i32])->i32 {
            let mut s=23;let mut i:usize=0;
            while i<a.len(){s=s-a[i];i=i+1;}s
        }",
    );
    fs::write(&input, src).unwrap();
    successful(
        cli()
            .args(["build", "--cpu=native", "-O3", "--emit=obj"])
            .arg(input)
            .arg("-o")
            .arg(&obj),
    );
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    successful(
        Command::new(rustc)
            .arg("--edition=2024")
            .arg(fixture("leaf_abi.rs"))
            .arg("-C")
            .arg(format!("link-arg={}", obj.display()))
            .arg("-o")
            .arg(&exe),
    );
    successful(&mut Command::new(&exe));
    let status = Command::new(&exe)
        .arg("--short")
        .current_dir(&temp.0)
        .status()
        .unwrap();
    #[cfg(windows)]
    assert_eq!(status.code(), Some(0xc000001du32 as i32));
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert!(matches!(status.signal(), Some(4 | 5)));
    }
}
