//! Zero-copy lexical analysis of Steel source.

use steel_span::{Diagnostic, FileId, Span};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenKind {
    Identifier,
    Integer,
    Fn,
    Let,
    Mut,
    Return,
    True,
    False,
    If,
    Struct,
    Enum,
    Match,
    Else,
    While,
    Loop,
    Break,
    Continue,
    Unsafe,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Semicolon,
    Arrow,
    FatArrow,
    ColonColon,
    DotDot,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Equal,
    EqualEqual,
    BangEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    AndAnd,
    OrOr,
    Ampersand,
    Dot,
    Text,
    Eof,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Token<'src> {
    pub kind: TokenKind,
    /// The exact source slice for this token; no token text is copied or allocated.
    pub lexeme: &'src str,
    pub span: Span,
}

pub struct Lexer<'src> {
    source: &'src str,
    file: FileId,
    cursor: usize,
    emitted_eof: bool,
}

impl<'src> Lexer<'src> {
    pub fn new(source: &'src str, file: FileId) -> Self {
        Self {
            source,
            file,
            cursor: 0,
            emitted_eof: false,
        }
    }

    fn remaining(&self) -> &'src str {
        self.source.get(self.cursor..).unwrap_or("")
    }

    fn peek_char(&self) -> Option<char> {
        self.remaining().chars().next()
    }

    fn peek_second_char(&self) -> Option<char> {
        self.remaining().chars().nth(1)
    }

    fn advance_char(&mut self) -> Option<char> {
        let character = self.peek_char()?;
        self.cursor += character.len_utf8();
        Some(character)
    }

    fn token(&self, kind: TokenKind, start: usize) -> Token<'src> {
        let end = self.cursor;
        Token {
            kind,
            lexeme: self.source.get(start..end).unwrap_or(""),
            span: Span::new(self.file, start as u32, end as u32),
        }
    }

    fn skip_trivia(&mut self) -> Option<Diagnostic> {
        loop {
            while self.peek_char().is_some_and(char::is_whitespace) {
                self.advance_char();
            }
            if self.peek_char() == Some('/') && self.peek_second_char() == Some('/') {
                while let Some(character) = self.advance_char() {
                    if character == '\n' {
                        break;
                    }
                }
                continue;
            }
            if self.peek_char() == Some('/') && self.peek_second_char() == Some('*') {
                let start = self.cursor;
                self.advance_char();
                self.advance_char();
                let mut depth = 1_u32;
                while depth > 0 {
                    match (self.peek_char(), self.peek_second_char()) {
                        (Some('/'), Some('*')) => {
                            self.advance_char();
                            self.advance_char();
                            depth = depth.saturating_add(1);
                        }
                        (Some('*'), Some('/')) => {
                            self.advance_char();
                            self.advance_char();
                            depth = depth.saturating_sub(1);
                        }
                        (Some(_), _) => {
                            self.advance_char();
                        }
                        (None, _) => {
                            return Some(Diagnostic::error(
                                "E0002",
                                "unterminated block comment",
                                Span::new(self.file, start as u32, self.cursor as u32),
                            ));
                        }
                    }
                }
                continue;
            }
            return None;
        }
    }

    fn text(&mut self, start: usize) -> Result<Token<'src>, Diagnostic> {
        let mut escaped = false;
        let mut invalid = false;
        while let Some(ch) = self.peek_char() {
            if matches!(ch, '\r' | '\n') {
                break;
            }
            self.advance_char();
            if escaped {
                invalid |= !matches!(ch, '"' | '\\' | 'n' | 'r' | 't' | '0');
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                let token = self.token(TokenKind::Text, start);
                return if invalid {
                    Err(Diagnostic::error(
                        "E0004",
                        "unknown escape in text literal",
                        token.span,
                    ))
                } else {
                    Ok(token)
                };
            }
        }
        Err(Diagnostic::error(
            "E0003",
            "unterminated text literal",
            self.token(TokenKind::Text, start).span,
        ))
    }

    fn lex_token(&mut self) -> Result<Token<'src>, Diagnostic> {
        if let Some(error) = self.skip_trivia() {
            return Err(error);
        }

        let start = self.cursor;
        let Some(character) = self.advance_char() else {
            self.emitted_eof = true;
            return Ok(Token {
                kind: TokenKind::Eof,
                lexeme: "",
                span: Span::empty(self.file, self.cursor as u32),
            });
        };

        if character == '"' {
            return self.text(start);
        }
        if character.is_ascii_alphabetic() || character == '_' {
            while self
                .peek_char()
                .is_some_and(|next| next.is_ascii_alphanumeric() || next == '_')
            {
                self.advance_char();
            }
            let text = self.source.get(start..self.cursor).unwrap_or("");
            let kind = match text {
                "fn" => TokenKind::Fn,
                "let" => TokenKind::Let,
                "mut" => TokenKind::Mut,
                "return" => TokenKind::Return,
                "true" => TokenKind::True,
                "false" => TokenKind::False,
                "if" => TokenKind::If,
                "struct" => TokenKind::Struct,
                "enum" => TokenKind::Enum,
                "match" => TokenKind::Match,
                "else" => TokenKind::Else,
                "while" => TokenKind::While,
                "loop" => TokenKind::Loop,
                "break" => TokenKind::Break,
                "continue" => TokenKind::Continue,
                "unsafe" => TokenKind::Unsafe,
                _ => TokenKind::Identifier,
            };
            return Ok(self.token(kind, start));
        }

        if character.is_ascii_digit() {
            while self
                .peek_char()
                .is_some_and(|next| next.is_ascii_digit() || next == '_')
            {
                self.advance_char();
            }
            return Ok(self.token(TokenKind::Integer, start));
        }

        let (kind, consumed_second) = match (character, self.peek_char()) {
            ('-', Some('>')) => (TokenKind::Arrow, true),
            ('=', Some('>')) => (TokenKind::FatArrow, true),
            (':', Some(':')) => (TokenKind::ColonColon, true),
            ('.', Some('.')) => (TokenKind::DotDot, true),
            ('=', Some('=')) => (TokenKind::EqualEqual, true),
            ('!', Some('=')) => (TokenKind::BangEqual, true),
            ('<', Some('=')) => (TokenKind::LessEqual, true),
            ('>', Some('=')) => (TokenKind::GreaterEqual, true),
            ('&', Some('&')) => (TokenKind::AndAnd, true),
            ('|', Some('|')) => (TokenKind::OrOr, true),
            ('(', _) => (TokenKind::LParen, false),
            (')', _) => (TokenKind::RParen, false),
            ('{', _) => (TokenKind::LBrace, false),
            ('}', _) => (TokenKind::RBrace, false),
            ('[', _) => (TokenKind::LBracket, false),
            (']', _) => (TokenKind::RBracket, false),
            (',', _) => (TokenKind::Comma, false),
            (':', _) => (TokenKind::Colon, false),
            (';', _) => (TokenKind::Semicolon, false),
            ('+', _) => (TokenKind::Plus, false),
            ('-', _) => (TokenKind::Minus, false),
            ('*', _) => (TokenKind::Star, false),
            ('/', _) => (TokenKind::Slash, false),
            ('%', _) => (TokenKind::Percent, false),
            ('!', _) => (TokenKind::Bang, false),
            ('=', _) => (TokenKind::Equal, false),
            ('<', _) => (TokenKind::Less, false),
            ('>', _) => (TokenKind::Greater, false),
            ('&', _) => (TokenKind::Ampersand, false),
            ('.', _) => (TokenKind::Dot, false),
            _ => {
                return Err(Diagnostic::error(
                    "E0001",
                    format!("unexpected character `{character}`"),
                    Span::new(self.file, start as u32, self.cursor as u32),
                ));
            }
        };
        if consumed_second {
            self.advance_char();
        }
        Ok(self.token(kind, start))
    }
}

impl<'src> Iterator for Lexer<'src> {
    type Item = Result<Token<'src>, Diagnostic>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.emitted_eof {
            return None;
        }
        Some(self.lex_token())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn produces_zero_copy_tokens_for_a_function() {
        let source = "fn main() -> i32 { 40 + 2 }";
        let tokens: Vec<_> = Lexer::new(source, FileId(0)).map(Result::unwrap).collect();
        assert_eq!(tokens[0].kind, TokenKind::Fn);
        assert_eq!(tokens[1].lexeme, "main");
        assert_eq!(
            &source[tokens[1].span.start as usize..tokens[1].span.end as usize],
            "main"
        );
        assert_eq!(tokens.last().map(|token| token.kind), Some(TokenKind::Eof));
    }

    #[test]
    fn reports_invalid_characters_and_continues() {
        let tokens: Vec<_> = Lexer::new("@ fn", FileId(0)).collect();
        assert!(tokens[0].as_ref().is_err());
        assert_eq!(
            tokens[1].as_ref().map(|token| token.kind),
            Ok(TokenKind::Fn)
        );
    }

    #[test]
    fn skips_nested_comments_and_reports_unterminated_comment() {
        let tokens: Vec<_> = Lexer::new("/* a /* b */ c */fn", FileId(0)).collect();
        assert_eq!(
            tokens[0].as_ref().map(|token| token.kind),
            Ok(TokenKind::Fn)
        );
        let unterminated: Vec<_> = Lexer::new("/* never", FileId(0)).collect();
        assert_eq!(unterminated[0].as_ref().unwrap_err().code, "E0002");
    }
}
