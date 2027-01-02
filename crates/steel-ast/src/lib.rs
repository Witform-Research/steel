//! Syntax tree nodes. Names are interned and every syntax node retains its source span.

use steel_span::{Span, Symbol};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Program {
    pub functions: Vec<Function>,
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnumDef {
    pub name: Symbol,
    pub variants: Vec<EnumVariant>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnumVariant {
    pub name: Symbol,
    pub payload: Option<Type>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StructDef {
    pub name: Symbol,
    pub fields: Vec<FieldDef>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldDef {
    pub name: Symbol,
    pub ty: Type,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Function {
    pub name: Symbol,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<Type>,
    pub body: Block,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Parameter {
    pub name: Symbol,
    pub mutable: bool,
    pub ty: Type,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Type {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TypeKind {
    Path(Symbol),
    Unit,
    Ref { mutable: bool, inner: Box<Type> },
    Array { elem: Box<Type>, len: usize },
    Slice { elem: Box<Type> },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Block {
    pub statements: Vec<Statement>,
    /// The final expression without a semicolon, if present.
    pub tail: Option<Box<Expression>>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Statement {
    pub kind: StatementKind,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StatementKind {
    Let {
        name: Symbol,
        mutable: bool,
        annotation: Option<Type>,
        value: Expression,
    },
    Return(Option<Expression>),
    Break(Option<Expression>),
    Continue,
    Expression(Expression),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Expression {
    pub kind: ExpressionKind,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub body: Expression,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PatternKind {
    Wildcard,
    Binding(Symbol),
    Integer(i64),
    Boolean(bool),
    Variant {
        enum_name: Symbol,
        variant: Symbol,
        binding: Option<Symbol>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExpressionKind {
    Integer(i64),
    Text(Vec<u8>),
    Boolean(bool),
    Name(Symbol),
    Unary {
        operator: UnaryOperator,
        operand: Box<Expression>,
    },
    Binary {
        operator: BinaryOperator,
        left: Box<Expression>,
        right: Box<Expression>,
    },
    Call {
        callee: Box<Expression>,
        arguments: Vec<Expression>,
    },
    Block(Block),
    If {
        cond: Box<Expression>,
        then_block: Block,
        else_block: Option<Block>,
    },
    While {
        cond: Box<Expression>,
        body: Block,
    },
    Loop {
        body: Block,
    },
    StructInit {
        name: Symbol,
        fields: Vec<(Symbol, Expression, Span)>,
    },
    EnumInit {
        enum_name: Symbol,
        variant: Symbol,
        payload: Option<Box<Expression>>,
    },
    Match {
        scrutinee: Box<Expression>,
        arms: Vec<MatchArm>,
    },
    ArrayLit(Vec<Expression>),
    Index {
        base: Box<Expression>,
        index: Box<Expression>,
    },
    Slice {
        base: Box<Expression>,
        start: Option<Box<Expression>>,
        end: Option<Box<Expression>>,
    },
    Field {
        base: Box<Expression>,
        field: Symbol,
    },
    Ref {
        mutable: bool,
        expr: Box<Expression>,
    },
    Deref {
        expr: Box<Expression>,
    },
    Assign {
        target: Box<Expression>,
        value: Box<Expression>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnaryOperator {
    Negate,
    Not,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BinaryOperator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    And,
    Or,
}

/// Read-only recursive visitor with overridable hooks for each AST node category.
pub trait Visitor {
    fn visit_program(&mut self, node: &Program) {
        for structure in &node.structs {
            for field in &structure.fields {
                self.visit_type(&field.ty);
            }
        }
        for definition in &node.enums {
            for variant in &definition.variants {
                if let Some(payload) = &variant.payload {
                    self.visit_type(payload);
                }
            }
        }
        for function in &node.functions {
            self.visit_function(function);
        }
    }

    fn visit_function(&mut self, node: &Function) {
        for parameter in &node.parameters {
            self.visit_parameter(parameter);
        }
        if let Some(return_type) = &node.return_type {
            self.visit_type(return_type);
        }
        self.visit_block(&node.body);
    }

    fn visit_parameter(&mut self, node: &Parameter) {
        self.visit_type(&node.ty);
    }

    fn visit_type(&mut self, _node: &Type) {}

    fn visit_block(&mut self, node: &Block) {
        for statement in &node.statements {
            self.visit_statement(statement);
        }
        if let Some(tail) = &node.tail {
            self.visit_expression(tail);
        }
    }

    fn visit_statement(&mut self, node: &Statement) {
        match &node.kind {
            StatementKind::Let {
                annotation, value, ..
            } => {
                if let Some(annotation) = annotation {
                    self.visit_type(annotation);
                }
                self.visit_expression(value);
            }
            StatementKind::Return(value) => {
                if let Some(value) = value {
                    self.visit_expression(value);
                }
            }
            StatementKind::Expression(expression) => self.visit_expression(expression),
            StatementKind::Break(value) => {
                if let Some(value) = value {
                    self.visit_expression(value);
                }
            }
            StatementKind::Continue => {}
        }
    }

    fn visit_expression(&mut self, node: &Expression) {
        match &node.kind {
            ExpressionKind::Unary { operand, .. } => self.visit_expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.visit_expression(left);
                self.visit_expression(right);
            }
            ExpressionKind::Call { callee, arguments } => {
                self.visit_expression(callee);
                for argument in arguments {
                    self.visit_expression(argument);
                }
            }
            ExpressionKind::Block(block) | ExpressionKind::Loop { body: block } => {
                self.visit_block(block)
            }
            ExpressionKind::If {
                cond,
                then_block,
                else_block,
            } => {
                self.visit_expression(cond);
                self.visit_block(then_block);
                if let Some(block) = else_block {
                    self.visit_block(block);
                }
            }
            ExpressionKind::While { cond, body } => {
                self.visit_expression(cond);
                self.visit_block(body);
            }
            ExpressionKind::StructInit { fields, .. } => {
                for (_, value, _) in fields {
                    self.visit_expression(value);
                }
            }
            ExpressionKind::EnumInit { payload, .. } => {
                if let Some(payload) = payload {
                    self.visit_expression(payload);
                }
            }
            ExpressionKind::Match { scrutinee, arms } => {
                self.visit_expression(scrutinee);
                for arm in arms {
                    self.visit_expression(&arm.body);
                }
            }
            ExpressionKind::ArrayLit(elements) => {
                for element in elements {
                    self.visit_expression(element);
                }
            }
            ExpressionKind::Index { base, index } => {
                self.visit_expression(base);
                self.visit_expression(index);
            }
            ExpressionKind::Slice { base, start, end } => {
                self.visit_expression(base);
                if let Some(start) = start {
                    self.visit_expression(start);
                }
                if let Some(end) = end {
                    self.visit_expression(end);
                }
            }
            ExpressionKind::Field { base, .. }
            | ExpressionKind::Ref { expr: base, .. }
            | ExpressionKind::Deref { expr: base } => self.visit_expression(base),
            ExpressionKind::Assign { target, value } => {
                self.visit_expression(target);
                self.visit_expression(value);
            }
            ExpressionKind::Integer(_)
            | ExpressionKind::Text(_)
            | ExpressionKind::Boolean(_)
            | ExpressionKind::Name(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visitor_can_count_expression_nodes() {
        struct Counter(usize);
        impl Visitor for Counter {
            fn visit_expression(&mut self, node: &Expression) {
                self.0 += 1;
                // Invoke the default traversal for children.
                match &node.kind {
                    ExpressionKind::Unary { operand, .. } => self.visit_expression(operand),
                    ExpressionKind::Binary { left, right, .. } => {
                        self.visit_expression(left);
                        self.visit_expression(right);
                    }
                    ExpressionKind::Call { callee, arguments } => {
                        self.visit_expression(callee);
                        for argument in arguments {
                            self.visit_expression(argument);
                        }
                    }
                    _ => {}
                }
            }
        }

        let span = Span::empty(Default::default(), 0);
        let expr = Expression {
            kind: ExpressionKind::Binary {
                operator: BinaryOperator::Add,
                left: Box::new(Expression {
                    kind: ExpressionKind::Integer(1),
                    span,
                }),
                right: Box::new(Expression {
                    kind: ExpressionKind::Integer(2),
                    span,
                }),
            },
            span,
        };
        let mut counter = Counter(0);
        counter.visit_expression(&expr);
        assert_eq!(counter.0, 3);
    }
}
