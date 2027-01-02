//! Recovering recursive-descent parser with Pratt expression parsing.

use steel_ast::{
    BinaryOperator, Block, EnumDef, EnumVariant, Expression, ExpressionKind, FieldDef, Function,
    MatchArm, Parameter, Pattern, PatternKind, Program, Statement, StatementKind, StructDef, Type,
    TypeKind, UnaryOperator,
};
pub use steel_lexer::{Lexer, Token, TokenKind};
mod core_imports;
use steel_span::{Diagnostic, FileId, Interner, Span};

/// Parses a source file. All lexical and syntax errors from the pass are returned together.
pub fn parse_source(
    source: &str,
    file: FileId,
    interner: &mut Interner,
) -> Result<Program, Vec<Diagnostic>> {
    let mut parser = Parser::new(source, file, interner);
    parser.expand_core()?;
    parser.parse_program()
}

struct Parser<'src, 'interner> {
    tokens: Vec<Token<'src>>,
    cursor: usize,
    depth: usize,
    expression_height: usize,
    file: FileId,
    interner: &'interner mut Interner,
    diagnostics: Vec<Diagnostic>,
}

impl<'src, 'interner> Parser<'src, 'interner> {
    fn new(source: &'src str, file: FileId, interner: &'interner mut Interner) -> Self {
        let mut diagnostics = Vec::new();
        let mut tokens = Vec::new();
        for item in Lexer::new(source, file) {
            match item {
                Ok(token) => tokens.push(token),
                Err(diagnostic) => diagnostics.push(diagnostic),
            }
        }
        if !tokens
            .last()
            .is_some_and(|token| token.kind == TokenKind::Eof)
        {
            let offset = source.len().min(u32::MAX as usize) as u32;
            tokens.push(Token {
                kind: TokenKind::Eof,
                lexeme: "",
                span: Span::empty(file, offset),
            });
        }
        Self {
            tokens,
            cursor: 0,
            depth: 0,
            expression_height: 0,
            file,
            interner,
            diagnostics,
        }
    }

    fn parse_program(mut self) -> Result<Program, Vec<Diagnostic>> {
        let start = self.peek().span.start;
        let mut functions = Vec::new();
        let mut structs = Vec::new();
        let mut enums = Vec::new();
        while !self.at(TokenKind::Eof) {
            let previous = self.cursor;
            if self.at(TokenKind::Fn) {
                if let Some(function) = self.parse_function() {
                    functions.push(function);
                } else {
                    self.synchronize_item();
                }
            } else if self.at(TokenKind::Struct) {
                if let Some(definition) = self.parse_struct() {
                    structs.push(definition);
                } else {
                    self.synchronize_item();
                }
            } else if self.at(TokenKind::Enum) {
                if let Some(definition) = self.parse_enum() {
                    enums.push(definition);
                } else {
                    self.synchronize_item();
                }
            } else {
                self.error_here("E1000", "expected a function, struct, or enum declaration");
                self.synchronize_item();
            }
            if self.cursor == previous && !self.at(TokenKind::Eof) {
                self.advance();
            }
        }
        let end = self.peek().span.end;
        let program = Program {
            functions,
            structs,
            enums,
            span: Span::new(self.file, start, end),
        };
        if self.diagnostics.is_empty() {
            Ok(program)
        } else {
            Err(self.diagnostics)
        }
    }

    fn parse_struct(&mut self) -> Option<StructDef> {
        let start = self.advance().span.start;
        let name = self.expect(TokenKind::Identifier, "expected struct name")?;
        let symbol = self.interner.intern(name.lexeme);
        self.expect(TokenKind::LBrace, "expected `{` after struct name")?;
        let mut fields = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let field = self.expect(TokenKind::Identifier, "expected field name")?;
            self.expect(TokenKind::Colon, "expected `:` after field name")?;
            let ty = self.parse_type()?;
            fields.push(FieldDef {
                name: self.interner.intern(field.lexeme),
                span: Span::new(self.file, field.span.start, ty.span.end),
                ty,
            });
            if !self.consume(TokenKind::Comma) {
                break;
            }
        }
        let end = self
            .expect(TokenKind::RBrace, "expected `}` after struct fields")?
            .span
            .end;
        Some(StructDef {
            name: symbol,
            fields,
            span: Span::new(self.file, start, end),
        })
    }

    fn parse_enum(&mut self) -> Option<EnumDef> {
        let start = self.advance().span.start;
        let name = self.expect(TokenKind::Identifier, "expected enum name")?;
        let name = self.interner.intern(name.lexeme);
        self.expect(TokenKind::LBrace, "expected `{` after enum name")?;
        let mut variants = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let token = self.expect(TokenKind::Identifier, "expected enum variant")?;
            let variant_name = self.interner.intern(token.lexeme);
            let payload = if self.consume(TokenKind::LParen) {
                let payload = self.parse_type()?;
                self.expect(TokenKind::RParen, "expected `)` after enum payload")?;
                Some(payload)
            } else {
                None
            };
            let end = self.previous_span().end;
            variants.push(EnumVariant {
                name: variant_name,
                payload,
                span: Span::new(self.file, token.span.start, end),
            });
            if !self.consume(TokenKind::Comma) && !self.at(TokenKind::RBrace) {
                self.error_here("E1004", "expected `,` between enum variants");
                return None;
            }
        }
        let close = self.expect(TokenKind::RBrace, "expected `}` after enum variants")?;
        Some(EnumDef {
            name,
            variants,
            span: Span::new(self.file, start, close.span.end),
        })
    }

    fn parse_function(&mut self) -> Option<Function> {
        let start = self.expect(TokenKind::Fn, "expected `fn`")?.span.start;
        let name_token = self.expect(TokenKind::Identifier, "expected function name")?;
        let name = self.interner.intern(name_token.lexeme);
        if self
            .expect(TokenKind::LParen, "expected `(` after function name")
            .is_none()
        {
            self.synchronize_item();
            return None;
        }

        let mut parameters = Vec::new();
        while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
            let before = self.cursor;
            match self.parse_parameter() {
                Some(parameter) => parameters.push(parameter),
                None => self.synchronize_parameter(),
            }
            if self.cursor == before {
                self.advance();
            }
            if !self.consume(TokenKind::Comma) {
                break;
            }
        }
        if self
            .expect(TokenKind::RParen, "expected `)` after parameters")
            .is_none()
        {
            self.synchronize_item();
            return None;
        }

        let return_type = if self.consume(TokenKind::Arrow) {
            self.parse_type()
        } else {
            None
        };
        let body = self.parse_block()?;
        Some(Function {
            name,
            parameters,
            return_type,
            span: Span::new(self.file, start, body.span.end),
            body,
        })
    }

    fn parse_parameter(&mut self) -> Option<Parameter> {
        let mutable = self.consume(TokenKind::Mut);
        let name_token = self.expect(TokenKind::Identifier, "expected parameter name")?;
        let name = self.interner.intern(name_token.lexeme);
        self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
        let ty = self.parse_type()?;
        Some(Parameter {
            name,
            mutable,
            span: Span::new(self.file, name_token.span.start, ty.span.end),
            ty,
        })
    }

    // Bound both recursive parsing and the trees passed to recursive AST visitors.
    // A long left-associative chain need not recurse in the Pratt parser.
    fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth >= 40 {
            self.error_here("E1005", "syntax nesting limit exceeded");
            return None;
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    fn parse_type(&mut self) -> Option<Type> {
        self.nested(Self::parse_type_inner)
    }

    fn parse_type_inner(&mut self) -> Option<Type> {
        if self.at(TokenKind::Ampersand) {
            let start = self.advance().span.start;
            let mutable = self.consume(TokenKind::Mut);
            let inner = self.parse_type()?;
            return Some(Type {
                span: Span::new(self.file, start, inner.span.end),
                kind: TypeKind::Ref {
                    mutable,
                    inner: Box::new(inner),
                },
            });
        }
        if self.at(TokenKind::LParen) {
            let start = self.advance().span.start;
            let close = self.expect(TokenKind::RParen, "expected `)` in unit type")?;
            return Some(Type {
                kind: TypeKind::Unit,
                span: Span::new(self.file, start, close.span.end),
            });
        }
        if self.at(TokenKind::LBracket) {
            let start = self.advance().span.start;
            let elem = self.parse_type()?;
            let kind = if self.consume(TokenKind::Semicolon) {
                let length = self.expect(TokenKind::Integer, "expected array length")?;
                let digits: String = length.lexeme.chars().filter(|ch| *ch != '_').collect();
                let len = match digits.parse::<usize>() {
                    Ok(len) => len,
                    Err(_) => {
                        self.diagnostics.push(Diagnostic::error(
                            "E1002",
                            "array length does not fit usize",
                            length.span,
                        ));
                        return None;
                    }
                };
                TypeKind::Array {
                    elem: Box::new(elem),
                    len,
                }
            } else {
                TypeKind::Slice {
                    elem: Box::new(elem),
                }
            };
            let close = self.expect(
                TokenKind::RBracket,
                "expected `]` after array or slice type",
            )?;
            return Some(Type {
                kind,
                span: Span::new(self.file, start, close.span.end),
            });
        }
        let token = self.expect(TokenKind::Identifier, "expected a type name")?;
        Some(Type {
            kind: TypeKind::Path(self.interner.intern(token.lexeme)),
            span: token.span,
        })
    }

    fn parse_block(&mut self) -> Option<Block> {
        let open = self.expect(TokenKind::LBrace, "expected `{` to start function body")?;
        let mut statements = Vec::new();
        let mut tail = None;
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let before = self.cursor;
            if let Some(statement) = self.parse_statement() {
                statements.push(statement);
            } else if let Some(expression) = self.parse_expression(0) {
                if self.consume(TokenKind::Semicolon) {
                    statements.push(Statement {
                        span: Span::new(self.file, expression.span.start, self.previous_span().end),
                        kind: StatementKind::Expression(expression),
                    });
                } else if self.at(TokenKind::RBrace) {
                    tail = Some(Box::new(expression));
                    break;
                } else if matches!(
                    expression.kind,
                    ExpressionKind::If { .. }
                        | ExpressionKind::Match { .. }
                        | ExpressionKind::While { .. }
                        | ExpressionKind::Loop { .. }
                        | ExpressionKind::Block(_)
                ) {
                    statements.push(Statement {
                        span: expression.span,
                        kind: StatementKind::Expression(expression),
                    });
                } else {
                    self.error_here("E1001", "expected `;` or `}` after expression");
                    self.synchronize_statement();
                }
            } else {
                self.synchronize_statement();
            }
            if self.cursor == before {
                self.advance();
            }
        }
        let close = self.expect(TokenKind::RBrace, "expected `}` to close function body")?;
        Some(Block {
            statements,
            tail,
            span: Span::new(self.file, open.span.start, close.span.end),
        })
    }

    fn parse_statement(&mut self) -> Option<Statement> {
        if self.at(TokenKind::Let) {
            let start = self.advance().span.start;
            let mutable = self.consume(TokenKind::Mut);
            let name_token = self.expect(TokenKind::Identifier, "expected binding name")?;
            let name = self.interner.intern(name_token.lexeme);
            let annotation = if self.consume(TokenKind::Colon) {
                self.parse_type()
            } else {
                None
            };
            self.expect(TokenKind::Equal, "expected `=` in let binding")?;
            let value = self.parse_expression(0)?;
            let end = self
                .expect(TokenKind::Semicolon, "expected `;` after let binding")?
                .span
                .end;
            return Some(Statement {
                kind: StatementKind::Let {
                    name,
                    mutable,
                    annotation,
                    value,
                },
                span: Span::new(self.file, start, end),
            });
        }

        if self.at(TokenKind::Return) {
            let start = self.advance().span.start;
            let value = if self.at(TokenKind::Semicolon) {
                None
            } else {
                self.parse_expression(0)
            };
            let end = self
                .expect(TokenKind::Semicolon, "expected `;` after return")?
                .span
                .end;
            return Some(Statement {
                kind: StatementKind::Return(value),
                span: Span::new(self.file, start, end),
            });
        }

        if self.at(TokenKind::Break) || self.at(TokenKind::Continue) {
            let token = self.advance();
            let kind = if token.kind == TokenKind::Continue {
                StatementKind::Continue
            } else {
                StatementKind::Break(if self.at(TokenKind::Semicolon) {
                    None
                } else {
                    Some(self.parse_expression(0)?)
                })
            };
            let end = self
                .expect(TokenKind::Semicolon, "expected `;` after control statement")?
                .span
                .end;
            return Some(Statement {
                kind,
                span: Span::new(self.file, token.span.start, end),
            });
        }
        None
    }

    fn parse_expression(&mut self, min_binding_power: u8) -> Option<Expression> {
        self.parse_expression_mode(min_binding_power, true)
    }

    fn parse_expression_mode(
        &mut self,
        min_binding_power: u8,
        allow_struct: bool,
    ) -> Option<Expression> {
        let parent_height = std::mem::take(&mut self.expression_height);
        let result = self.nested(|p| p.parse_expression_inner(min_binding_power, allow_struct));
        self.expression_height = parent_height.max(self.expression_height);
        result
    }

    fn parse_expression_inner(
        &mut self,
        min_binding_power: u8,
        allow_struct: bool,
    ) -> Option<Expression> {
        let mut left = self.parse_prefix(allow_struct)?;
        loop {
            self.expression_height += 1;
            if self.expression_height > 64 {
                self.error_here("E1005", "expression nesting limit exceeded");
                return None;
            }
            if self.at(TokenKind::LBracket) && 15 >= min_binding_power {
                self.advance();
                let start = if self.at(TokenKind::DotDot) || self.at(TokenKind::RBracket) {
                    None
                } else {
                    Some(Box::new(self.parse_expression_mode(0, false)?))
                };
                if self.consume(TokenKind::DotDot) {
                    let end = if self.at(TokenKind::RBracket) {
                        None
                    } else {
                        Some(Box::new(self.parse_expression_mode(0, false)?))
                    };
                    let close = self.expect(TokenKind::RBracket, "expected `]` after slice")?;
                    left = Expression {
                        span: Span::new(self.file, left.span.start, close.span.end),
                        kind: ExpressionKind::Slice {
                            base: Box::new(left),
                            start,
                            end,
                        },
                    };
                } else {
                    let Some(index) = start else {
                        self.error_here("E1004", "expected an index or range");
                        return None;
                    };
                    let close = self.expect(TokenKind::RBracket, "expected `]` after index")?;
                    left = Expression {
                        span: Span::new(self.file, left.span.start, close.span.end),
                        kind: ExpressionKind::Index {
                            base: Box::new(left),
                            index,
                        },
                    };
                }
                continue;
            }
            if self.at(TokenKind::Dot) && 15 >= min_binding_power {
                self.advance();
                let field = self.expect(TokenKind::Identifier, "expected field name after `.`")?;
                let span = Span::new(self.file, left.span.start, field.span.end);
                left = Expression {
                    span,
                    kind: ExpressionKind::Field {
                        base: Box::new(left),
                        field: self.interner.intern(field.lexeme),
                    },
                };
                continue;
            }
            if self.at(TokenKind::Equal) && min_binding_power == 0 {
                self.advance();
                let value = self.parse_expression_mode(0, allow_struct)?;
                let span = Span::new(self.file, left.span.start, value.span.end);
                left = Expression {
                    span,
                    kind: ExpressionKind::Assign {
                        target: Box::new(left),
                        value: Box::new(value),
                    },
                };
                continue;
            }
            if self.at(TokenKind::LParen) {
                const CALL_BINDING_POWER: u8 = 15;
                if CALL_BINDING_POWER < min_binding_power {
                    break;
                }
                self.advance();
                let mut arguments = Vec::new();
                while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
                    let before = self.cursor;
                    if let Some(argument) = self.parse_expression(0) {
                        arguments.push(argument);
                    } else {
                        self.synchronize_parameter();
                    }
                    if self.cursor == before {
                        self.advance();
                    }
                    if !self.consume(TokenKind::Comma) {
                        break;
                    }
                }
                let close = self.expect(TokenKind::RParen, "expected `)` after arguments")?;
                left = Expression {
                    span: Span::new(self.file, left.span.start, close.span.end),
                    kind: ExpressionKind::Call {
                        callee: Box::new(left),
                        arguments,
                    },
                };
                continue;
            }

            let Some((operator, left_bp, right_bp)) = infix_binding_power(self.peek().kind) else {
                break;
            };
            if left_bp < min_binding_power {
                break;
            }
            self.advance();
            let right = self.parse_expression_mode(right_bp, allow_struct)?;
            let span = Span::new(self.file, left.span.start, right.span.end);
            left = Expression {
                kind: ExpressionKind::Binary {
                    operator,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_prefix(&mut self, allow_struct: bool) -> Option<Expression> {
        let token = self.peek();
        match token.kind {
            TokenKind::Text => {
                self.advance();
                let text = token.lexeme.strip_prefix('"')?.strip_suffix('"')?;
                let mut bytes = Vec::new();
                let mut iter = text.bytes();
                while let Some(byte) = iter.next() {
                    // The lexer has already validated the escape grammar.
                    let value = if byte == b'\\' {
                        match iter.next()? {
                            b'n' => b'\n',
                            b't' => b'\t',
                            b'r' => b'\r',
                            b'0' => 0,
                            other => other,
                        }
                    } else {
                        byte
                    };
                    // Stage 0 materializes one array element per byte.
                    if bytes.len() == 1024 {
                        self.diagnostics.push(Diagnostic::error(
                            "E1008",
                            "text literals are limited to 1024 decoded bytes",
                            token.span,
                        ));
                        return None;
                    }
                    bytes.push(value);
                }
                Some(Expression {
                    kind: ExpressionKind::Text(bytes),
                    span: token.span,
                })
            }
            TokenKind::Integer => {
                self.advance();
                let digits: String = token
                    .lexeme
                    .chars()
                    .filter(|character| *character != '_')
                    .collect();
                match digits.parse::<i64>() {
                    Ok(value) => Some(Expression {
                        kind: ExpressionKind::Integer(value),
                        span: token.span,
                    }),
                    Err(_) => {
                        self.diagnostics.push(Diagnostic::error(
                            "E1002",
                            "integer literal does not fit in i64",
                            token.span,
                        ));
                        None
                    }
                }
            }
            TokenKind::True | TokenKind::False => {
                self.advance();
                Some(Expression {
                    kind: ExpressionKind::Boolean(token.kind == TokenKind::True),
                    span: token.span,
                })
            }
            TokenKind::Identifier => {
                self.advance();
                let name = self.interner.intern(token.lexeme);
                if self.consume(TokenKind::ColonColon) {
                    let variant =
                        self.expect(TokenKind::Identifier, "expected variant after `::`")?;
                    let variant = self.interner.intern(variant.lexeme);
                    let payload = if self.consume(TokenKind::LParen) {
                        let payload = if self.at(TokenKind::RParen) {
                            None
                        } else {
                            Some(Box::new(self.parse_expression(0)?))
                        };
                        self.expect(TokenKind::RParen, "expected `)` after variant payload")?;
                        payload
                    } else {
                        None
                    };
                    return Some(Expression {
                        kind: ExpressionKind::EnumInit {
                            enum_name: name,
                            variant,
                            payload,
                        },
                        span: Span::new(self.file, token.span.start, self.previous_span().end),
                    });
                }
                if allow_struct && self.consume(TokenKind::LBrace) {
                    let mut fields = Vec::new();
                    while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                        let field = self.expect(TokenKind::Identifier, "expected field name")?;
                        let field_name = self.interner.intern(field.lexeme);
                        let value = if self.consume(TokenKind::Colon) {
                            self.parse_expression(0)?
                        } else {
                            Expression {
                                kind: ExpressionKind::Name(field_name),
                                span: field.span,
                            }
                        };
                        fields.push((field_name, value, field.span));
                        if !self.consume(TokenKind::Comma) {
                            break;
                        }
                    }
                    let close =
                        self.expect(TokenKind::RBrace, "expected `}` after struct initializer")?;
                    return Some(Expression {
                        kind: ExpressionKind::StructInit { name, fields },
                        span: Span::new(self.file, token.span.start, close.span.end),
                    });
                }
                Some(Expression {
                    kind: ExpressionKind::Name(name),
                    span: token.span,
                })
            }
            TokenKind::LBracket => {
                self.advance();
                let mut elements = Vec::new();
                while !self.at(TokenKind::RBracket) && !self.at(TokenKind::Eof) {
                    elements.push(self.parse_expression(0)?);
                    if !self.consume(TokenKind::Comma) {
                        break;
                    }
                }
                let close = self.expect(TokenKind::RBracket, "expected `]` after array literal")?;
                Some(Expression {
                    kind: ExpressionKind::ArrayLit(elements),
                    span: Span::new(self.file, token.span.start, close.span.end),
                })
            }
            TokenKind::Match => self.parse_match(),
            TokenKind::Minus | TokenKind::Bang => {
                self.advance();
                const UNARY_BINDING_POWER: u8 = 13;
                let operand = self.parse_expression_mode(UNARY_BINDING_POWER, allow_struct)?;
                let operator = if token.kind == TokenKind::Minus {
                    UnaryOperator::Negate
                } else {
                    UnaryOperator::Not
                };
                Some(Expression {
                    span: Span::new(self.file, token.span.start, operand.span.end),
                    kind: ExpressionKind::Unary {
                        operator,
                        operand: Box::new(operand),
                    },
                })
            }
            TokenKind::Ampersand => {
                self.advance();
                let mutable = self.consume(TokenKind::Mut);
                let expr = self.parse_expression_mode(13, allow_struct)?;
                Some(Expression {
                    span: Span::new(self.file, token.span.start, expr.span.end),
                    kind: ExpressionKind::Ref {
                        mutable,
                        expr: Box::new(expr),
                    },
                })
            }
            TokenKind::Star => {
                self.advance();
                let expr = self.parse_expression_mode(13, allow_struct)?;
                Some(Expression {
                    span: Span::new(self.file, token.span.start, expr.span.end),
                    kind: ExpressionKind::Deref {
                        expr: Box::new(expr),
                    },
                })
            }
            TokenKind::If => self.parse_if(),
            TokenKind::While | TokenKind::Loop => {
                self.advance();
                let cond = if token.kind == TokenKind::While {
                    Some(self.parse_expression_mode(0, false)?)
                } else {
                    None
                };
                let body = self.parse_block()?;
                let span = Span::new(self.file, token.span.start, body.span.end);
                Some(Expression {
                    span,
                    kind: match cond {
                        Some(cond) => ExpressionKind::While {
                            cond: Box::new(cond),
                            body,
                        },
                        None => ExpressionKind::Loop { body },
                    },
                })
            }
            TokenKind::LBrace => {
                let block = self.parse_block()?;
                Some(Expression {
                    span: block.span,
                    kind: ExpressionKind::Block(block),
                })
            }
            TokenKind::LParen => {
                let open = self.advance();
                let mut expression = self.parse_expression(0)?;
                let close = self.expect(TokenKind::RParen, "expected `)` after expression")?;
                expression.span = Span::new(self.file, open.span.start, close.span.end);
                Some(expression)
            }
            _ => {
                self.error_here("E1003", "expected an expression");
                None
            }
        }
    }

    fn parse_match(&mut self) -> Option<Expression> {
        let start = self.advance().span.start;
        let scrutinee = self.parse_expression_mode(0, false)?;
        self.expect(TokenKind::LBrace, "expected `{` before match arms")?;
        let mut arms = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let pattern = self.parse_pattern()?;
            self.expect(TokenKind::FatArrow, "expected `=>` after match pattern")?;
            let body = self.parse_expression(0)?;
            let block_arm = matches!(body.kind, ExpressionKind::Block(_));
            let span = Span::new(self.file, pattern.span.start, body.span.end);
            arms.push(MatchArm {
                pattern,
                body,
                span,
            });
            if !self.consume(TokenKind::Comma) && !block_arm && !self.at(TokenKind::RBrace) {
                self.error_here("E1004", "expected `,` between match arms");
                return None;
            }
        }
        let close = self.expect(TokenKind::RBrace, "expected `}` after match arms")?;
        Some(Expression {
            kind: ExpressionKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span: Span::new(self.file, start, close.span.end),
        })
    }

    fn parse_pattern(&mut self) -> Option<Pattern> {
        let token = self.peek();
        let kind = match token.kind {
            TokenKind::Identifier if token.lexeme == "_" => {
                self.advance();
                PatternKind::Wildcard
            }
            TokenKind::Identifier => {
                self.advance();
                let name = self.interner.intern(token.lexeme);
                if self.consume(TokenKind::ColonColon) {
                    let variant =
                        self.expect(TokenKind::Identifier, "expected variant after `::`")?;
                    let variant_name = self.interner.intern(variant.lexeme);
                    let binding = if self.consume(TokenKind::LParen) {
                        let binding =
                            self.expect(TokenKind::Identifier, "expected variant binding")?;
                        let binding = self.interner.intern(binding.lexeme);
                        self.expect(TokenKind::RParen, "expected `)` after variant binding")?;
                        Some(binding)
                    } else {
                        None
                    };
                    PatternKind::Variant {
                        enum_name: name,
                        variant: variant_name,
                        binding,
                    }
                } else {
                    PatternKind::Binding(name)
                }
            }
            TokenKind::Integer | TokenKind::Minus => {
                let negative = self.consume(TokenKind::Minus);
                let number = self.expect(TokenKind::Integer, "expected an integer pattern")?;
                let digits = number.lexeme.replace('_', "");
                let signed = if negative {
                    format!("-{digits}")
                } else {
                    digits
                };
                let Ok(value) = signed.parse() else {
                    self.diagnostics.push(Diagnostic::error(
                        "E1002",
                        "pattern does not fit i64",
                        number.span,
                    ));
                    return None;
                };
                PatternKind::Integer(value)
            }
            TokenKind::True | TokenKind::False => {
                self.advance();
                PatternKind::Boolean(token.kind == TokenKind::True)
            }
            _ => {
                self.error_here("E1004", "expected match pattern");
                return None;
            }
        };
        Some(Pattern {
            kind,
            span: Span::new(self.file, token.span.start, self.previous_span().end),
        })
    }

    fn parse_if(&mut self) -> Option<Expression> {
        let start = self.expect(TokenKind::If, "expected `if`")?.span.start;
        let cond = self.parse_expression_mode(0, false)?;
        let then_block = self.parse_block()?;
        let else_block = if self.consume(TokenKind::Else) {
            if self.at(TokenKind::If) {
                let nested = self.nested(Self::parse_if)?;
                Some(Block {
                    span: nested.span,
                    statements: Vec::new(),
                    tail: Some(Box::new(nested)),
                })
            } else {
                Some(self.parse_block()?)
            }
        } else {
            None
        };
        let end = else_block
            .as_ref()
            .map_or(then_block.span.end, |block| block.span.end);
        Some(Expression {
            span: Span::new(self.file, start, end),
            kind: ExpressionKind::If {
                cond: Box::new(cond),
                then_block,
                else_block,
            },
        })
    }

    fn expect(&mut self, kind: TokenKind, message: &str) -> Option<Token<'src>> {
        if self.at(kind) {
            Some(self.advance())
        } else {
            self.error_here("E1004", message);
            None
        }
    }

    fn consume(&mut self, kind: TokenKind) -> bool {
        if self.at(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn at(&self, kind: TokenKind) -> bool {
        self.peek().kind == kind
    }

    fn peek(&self) -> Token<'src> {
        self.tokens.get(self.cursor).copied().unwrap_or(Token {
            kind: TokenKind::Eof,
            lexeme: "",
            span: Span::empty(self.file, u32::MAX),
        })
    }

    fn advance(&mut self) -> Token<'src> {
        let token = self.peek();
        if token.kind != TokenKind::Eof {
            self.cursor = self.cursor.saturating_add(1);
        }
        token
    }

    fn previous_span(&self) -> Span {
        self.cursor
            .checked_sub(1)
            .and_then(|index| self.tokens.get(index))
            .map_or(self.peek().span, |token| token.span)
    }

    fn error_here(&mut self, code: &str, message: &str) {
        self.diagnostics
            .push(Diagnostic::error(code, message, self.peek().span));
    }

    fn synchronize_statement(&mut self) {
        while !self.at(TokenKind::Eof) && !self.at(TokenKind::RBrace) {
            if self.consume(TokenKind::Semicolon) {
                return;
            }
            self.advance();
        }
    }

    fn synchronize_parameter(&mut self) {
        while !self.at(TokenKind::Eof)
            && !self.at(TokenKind::Comma)
            && !self.at(TokenKind::RParen)
            && !self.at(TokenKind::LBrace)
        {
            self.advance();
        }
        self.consume(TokenKind::Comma);
    }

    fn synchronize_item(&mut self) {
        while !self.at(TokenKind::Eof)
            && !self.at(TokenKind::Fn)
            && !self.at(TokenKind::Struct)
            && !self.at(TokenKind::Enum)
        {
            self.advance();
        }
    }
}

fn infix_binding_power(kind: TokenKind) -> Option<(BinaryOperator, u8, u8)> {
    let result = match kind {
        TokenKind::OrOr => (BinaryOperator::Or, 1, 2),
        TokenKind::AndAnd => (BinaryOperator::And, 3, 4),
        TokenKind::EqualEqual => (BinaryOperator::Equal, 5, 6),
        TokenKind::BangEqual => (BinaryOperator::NotEqual, 5, 6),
        TokenKind::Less => (BinaryOperator::Less, 7, 8),
        TokenKind::LessEqual => (BinaryOperator::LessEqual, 7, 8),
        TokenKind::Greater => (BinaryOperator::Greater, 7, 8),
        TokenKind::GreaterEqual => (BinaryOperator::GreaterEqual, 7, 8),
        TokenKind::Plus => (BinaryOperator::Add, 9, 10),
        TokenKind::Minus => (BinaryOperator::Subtract, 9, 10),
        TokenKind::Star => (BinaryOperator::Multiply, 11, 12),
        TokenKind::Slash => (BinaryOperator::Divide, 11, 12),
        TokenKind::Percent => (BinaryOperator::Remainder, 11, 12),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_deep_syntax_and_iterative_expression_chains() {
        for source in [
            format!("fn f(){{{}1{}}}", "(".repeat(4000), ")".repeat(4000)),
            format!("fn f(){{{}1}}", "1+".repeat(4000)),
            format!("fn f(a:{}i32){{}}", "& ".repeat(4000)),
            format!("fn f(){{{}{{}}}}", "if true {} else ".repeat(4000)),
        ] {
            let errors = parse_source(&source, FileId(0), &mut Interner::new()).unwrap_err();
            assert!(errors.iter().any(|d| d.code == "E1005"));
        }
    }

    #[test]
    fn parses_minimal_main_function_and_operator_precedence() {
        let source = "fn main() -> i32 { 1 + 2 * 3 }";
        let mut interner = Interner::new();
        let program = parse_source(source, FileId(0), &mut interner).unwrap();
        assert_eq!(program.functions.len(), 1);
        assert_eq!(interner.resolve(program.functions[0].name), Some("main"));
        let tail = program.functions[0].body.tail.as_deref();
        assert!(matches!(
            tail.map(|expression| &expression.kind),
            Some(ExpressionKind::Binary {
                operator: BinaryOperator::Add,
                right,
                ..
            }) if matches!(right.kind, ExpressionKind::Binary { operator: BinaryOperator::Multiply, .. })
        ));
    }

    #[test]
    fn parses_bindings_calls_and_returns() {
        let source = "fn main() -> i32 { let x: i32 = add(20, 22); return x; } fn add(a: i32, b: i32) -> i32 { a + b }";
        let mut interner = Interner::new();
        let program = parse_source(source, FileId(0), &mut interner).unwrap();
        assert_eq!(program.functions.len(), 2);
        assert!(matches!(
            program.functions[0].body.statements[0].kind,
            StatementKind::Let { .. }
        ));
        assert!(matches!(
            program.functions[0].body.statements[1].kind,
            StatementKind::Return(Some(_))
        ));
    }

    #[test]
    fn collects_multiple_syntax_errors_in_one_pass() {
        let source = "fn main( -> i32 { let = ; return ; }";
        let mut interner = Interner::new();
        let errors = parse_source(source, FileId(0), &mut interner).unwrap_err();
        assert!(
            errors.len() >= 2,
            "expected several diagnostics, got {errors:?}"
        );
        assert!(
            errors
                .iter()
                .all(|diagnostic| diagnostic.code.starts_with('E'))
        );
    }

    #[test]
    fn reports_lexical_errors_without_panicking() {
        let mut interner = Interner::new();
        let errors = parse_source("fn main() { @ 2 }", FileId(0), &mut interner).unwrap_err();
        assert!(errors.iter().any(|diagnostic| diagnostic.code == "E0001"));
    }
}
