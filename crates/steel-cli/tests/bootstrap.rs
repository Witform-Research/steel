use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use steel_parser::Lexer;
use steel_span::FileId;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const STL: &str = env!("CARGO_BIN_EXE_stl");

struct Scratch(PathBuf);
impl Scratch {
    fn new(case: &str) -> Self {
        let path = std::env::temp_dir().join(format!("steel-{case}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn core_imports_are_explicit_closed_and_preserve_call_site_spans() {
    let scratch = Scratch::new("core");
    let file = scratch.0.join("app.stl");
    let oversized = format!("fn main() {{ let text = \"{}\"; }}", "é".repeat(513));
    for (source, code, line) in [
        (oversized.as_str(), "E1008", 1),
        (r#"fn main() {let x = "oops"#, "E0003", 1),
        (r#"fn main() {let x = "\q";}"#, "E0004", 1),
        (r#"fn main() {let mut s = "ab"; s[0] = 1;}"#, "E2021", 1),
        (
            r#"fn main() {let mut s = "ok"; if true {s = "bad";}}"#,
            "E2024",
            1,
        ),
        (r#"fn main() {let s: &[i32] = "bad";}"#, "E2008", 1),
        ("use core::missing;\nfn main() {}", "E1006", 1),
        ("use local::ascii;\nfn main() {}", "E1006", 1),
        ("use core::num;\nuse core::num;\nfn main() {}", "E1007", 2),
        (
            "use core::bytes;\nfn main() -> i32 { absent() }",
            "E1102",
            2,
        ),
        ("fn main() -> i32 { i32_min(1,2) }", "E1102", 1),
        (
            "use core::num;\nfn i32_min(a:i32,b:i32)->i32{a}",
            "E1101",
            2,
        ),
    ] {
        fs::write(&file, source).unwrap();
        let out = Command::new(STL)
            .arg("check")
            .arg(&file)
            .arg("--message-format=json")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{source}");
        let err = String::from_utf8(out.stderr).unwrap();
        let diagnostic: serde_json::Value =
            serde_json::from_str(err.lines().next().unwrap()).unwrap();
        assert_eq!(diagnostic["code"], code, "{err}");
        assert_eq!(diagnostic["line_start"], line, "{err}");
    }
}

#[test]
fn stage_one_matches_stage_zero_token_kinds_diagnostics_and_byte_offsets() {
    let scratch = Scratch::new("bootstrap");
    let lexer = Path::new(ROOT).join("bootstrap/steel/lexer.stl");
    let wasm = scratch.0.join("lexer.wasm");
    let status = Command::new(STL)
        .arg("build")
        .arg(&lexer)
        .args(["--target=wasm32-wasip1", "-O3", "-o"])
        .arg(&wasm)
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = fs::read(&wasm).unwrap();
    wasmparser::Validator::new().validate_all(&bytes).unwrap();
    for part in wasmparser::Parser::new(0).parse_all(&bytes) {
        if let wasmparser::Payload::ImportSection(imports) = part.unwrap() {
            assert_eq!(imports.count(), 0);
        }
    }
    if Command::new("node")
        .arg("--version")
        .output()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return;
    }
    let mut files = vec![
        lexer,
        Path::new(ROOT).join("crates/steel-cli/tests/fixtures/core.stl"),
    ];
    for dir in ["library/core", "examples"] {
        for entry in fs::read_dir(Path::new(ROOT).join(dir)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "stl") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut corpus = String::from(
        "fn let mut return true false if struct enum match else while loop break continue unsafe\n\
         (){}[],:; -> => :: .. + - * / % ! = == != < <= > >= && || & .\n\
         _ fn0 abc_73 0__1_ 09 12foo &| ==! @ ñ 𐍈 😃 // αβ\r\n/* a /* b */ c */ end",
    );
    for code in 0..=0x3000 {
        if let Some(c) = char::from_u32(code).filter(|c| c.is_whitespace()) {
            corpus.push(c);
            corpus.push('z');
        }
    }
    let alphabet = b"_0123if(){}[].=->!<:/*&|%\n ;ZA@\"\\";
    let mut seed = 19u32;
    for _ in 0..8192 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        corpus.push(alphabet[seed as usize % alphabet.len()] as char);
    }
    let deep = format!("{}x{} y", "/*".repeat(4096), "*/".repeat(4096));
    for (name, text) in [
        ("empty", ""),
        ("text", "\"\\\"\\\\\\n\\r\\t\\0ß😃\" \"\" \"/* */\""),
        (
            "malformed",
            "\"\\z\" + \"\\😃\" \"unfinished\r\nhello \"dangling\\",
        ),
        ("lines", "\"bad\\\nnext\n\"ok\""),
        ("operators", corpus.as_str()),
        ("nested", deep.as_str()),
        ("line", "name // EOF without newline"),
        ("invalid", "é /* open /* nested */"),
        ("edge", "/"),
        ("last", "x /*/"),
    ] {
        let file = scratch.0.join(name);
        fs::write(&file, text).unwrap();
        files.push(file);
    }
    let output = Command::new("node")
        .arg(Path::new(ROOT).join("scripts/bootstrap.mjs"))
        .args(["lex", "--stl", STL])
        .args(&files)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut lines = stdout.lines();
    for file in &files {
        let source = fs::read_to_string(file).unwrap();
        for token in Lexer::new(&source, FileId(0)) {
            let (kind, span) = match token {
                Ok(t) => (format!("{:?}", t.kind), t.span),
                Err(e) => (e.code, e.span),
            };
            let line = lines
                .next()
                .unwrap_or_else(|| panic!("missing token in {file:?} at {span:?}"));
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["file"], file.to_str().unwrap());
            assert_eq!(row["kind"], kind, "{line}");
            assert_eq!(row["start"], span.start, "{line}");
            assert_eq!(row["end"], span.end, "{line}");
        }
    }
    assert!(lines.next().is_none());
}
