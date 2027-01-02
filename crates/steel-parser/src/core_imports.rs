//! Stage 0 resolves a closed set of imports without consulting the filesystem.
use super::*;

const MODULES: &[(&str, &str)] = &[
    ("ascii", include_str!("../../../library/core/ascii.stl")),
    ("bytes", include_str!("../../../library/core/bytes.stl")),
    ("utf8", include_str!("../../../library/core/utf8.stl")),
    ("num", include_str!("../../../library/core/num.stl")),
];

impl Parser<'_, '_> {
    pub(super) fn expand_core(&mut self) -> Result<(), Vec<Diagnostic>> {
        let mut seen = [false; MODULES.len()];
        let mut library = Vec::new();
        while self.at(TokenKind::Identifier) && self.peek().lexeme == "use" {
            let first = self.advance().span;
            if self.peek().lexeme != "core"
                || !self.consume(TokenKind::Identifier)
                || !self.consume(TokenKind::ColonColon)
            {
                self.error_here(
                    "E1006",
                    "expected an embedded module such as `use core::ascii;`",
                );
                return Err(std::mem::take(&mut self.diagnostics));
            }
            let name = self.peek().lexeme;
            let Some(index) = MODULES.iter().position(|(module, _)| *module == name) else {
                self.error_here(
                    "E1006",
                    "unknown core module (expected ascii, bytes, utf8 or num)",
                );
                return Err(std::mem::take(&mut self.diagnostics));
            };
            if seen[index] {
                self.error_here("E1007", "duplicate core import");
                return Err(std::mem::take(&mut self.diagnostics));
            }
            seen[index] = true;
            self.advance();
            if !self.consume(TokenKind::Semicolon) {
                self.error_here("E1006", "expected `;` after core import");
                return Err(std::mem::take(&mut self.diagnostics));
            }
            // Lexemes borrow embedded source. Internal locations map to the
            // directive instead of unrelated byte positions in the caller.
            let span = Span::new(self.file, first.start, self.previous_span().end);
            for item in Lexer::new(MODULES[index].1, self.file) {
                let token = item.map_err(|mut error| {
                    error.span = span;
                    vec![error]
                })?;
                if token.kind != TokenKind::Eof {
                    library.push(Token { span, ..token });
                }
            }
        }
        // Replace the prefix once. A library file cannot request more files.
        if self.cursor != 0 {
            self.tokens.splice(..self.cursor, library);
            self.cursor = 0;
        }
        Ok(())
    }
}
