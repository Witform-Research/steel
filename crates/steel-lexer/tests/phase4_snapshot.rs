use std::fmt::Write as _;

use steel_lexer::Lexer;
use steel_span::FileId;

#[test]
fn structured_tokens_match_snapshot() {
    let source = "struct P { x: i32 } fn f(p: &mut P) { p.x = 1; }";
    let mut actual = String::new();
    for token in Lexer::new(source, FileId(0)) {
        let token = token.unwrap();
        writeln!(actual, "{:?} `{}`", token.kind, token.lexeme).unwrap();
    }
    assert_eq!(actual, include_str!("snapshots/structured.snap"));
    assert!(Lexer::new("@", FileId(0)).next().unwrap().is_err());
}
