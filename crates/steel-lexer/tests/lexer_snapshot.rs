use std::fmt::Write as _;
use steel_lexer::Lexer;
use steel_span::FileId;

#[test]
fn function_token_stream_matches_snapshot() {
    let source = "fn main() -> i32 { 1 + 2 * 3 }";
    let mut snapshot = String::new();
    for item in Lexer::new(source, FileId(0)) {
        let token = item.expect("the fixture is valid Steel");
        writeln!(&mut snapshot, "{:?} `{}`", token.kind, token.lexeme)
            .expect("writing to a String cannot fail");
    }
    assert_eq!(snapshot, include_str!("snapshots/function.snap"));
}
