use steel_ast::{Expression, ExpressionKind, StatementKind};
use steel_parser::parse_source;
use steel_span::{FileId, Interner};

#[test]
fn parsed_function_shape_matches_snapshot() {
    let source = "fn main() -> i32 { let answer: i32 = 40 + 2; answer }";
    let mut interner = Interner::new();
    let program = parse_source(source, FileId(0), &mut interner).expect("fixture parses");
    let function = &program.functions[0];
    let binding = &function.body.statements[0];
    let binding_name = match &binding.kind {
        StatementKind::Let { name, .. } => interner.resolve(*name).unwrap_or("<invalid>"),
        _ => "<not-a-binding>",
    };
    let tail = function
        .body
        .tail
        .as_deref()
        .map(|expression| describe(expression, &interner))
        .unwrap_or_else(|| "<no-tail>".to_owned());
    let actual = format!(
        "fn {} -> i32\n  let {binding_name}\n  tail {tail}\n",
        interner.resolve(function.name).unwrap_or("<invalid>")
    );
    assert_eq!(actual, include_str!("snapshots/main.snap"));
}

#[test]
fn calls_and_unary_operators_bind_before_arithmetic() {
    let mut interner = Interner::new();
    let program = parse_source(
        "fn main() -> i32 { -twice(2) * 3 + 4 }",
        FileId(0),
        &mut interner,
    )
    .expect("fixture parses");
    let tail = program.functions[0]
        .body
        .tail
        .as_deref()
        .expect("tail expression");
    assert_eq!(describe(tail, &interner), "(((-twice(2)) * 3) + 4)");
}

fn describe(expression: &Expression, interner: &Interner) -> String {
    match &expression.kind {
        ExpressionKind::Integer(value) => value.to_string(),
        ExpressionKind::Boolean(value) => value.to_string(),
        ExpressionKind::Name(symbol) => interner.resolve(*symbol).unwrap_or("<invalid>").to_owned(),
        ExpressionKind::Unary { operator, operand } => {
            let symbol = match operator {
                steel_ast::UnaryOperator::Negate => "-",
                steel_ast::UnaryOperator::Not => "!",
            };
            format!("({symbol}{})", describe(operand, interner))
        }
        ExpressionKind::Binary {
            operator,
            left,
            right,
        } => {
            let symbol = match operator {
                steel_ast::BinaryOperator::Add => "+",
                steel_ast::BinaryOperator::Subtract => "-",
                steel_ast::BinaryOperator::Multiply => "*",
                steel_ast::BinaryOperator::Divide => "/",
                steel_ast::BinaryOperator::Remainder => "%",
                steel_ast::BinaryOperator::Equal => "==",
                steel_ast::BinaryOperator::NotEqual => "!=",
                steel_ast::BinaryOperator::Less => "<",
                steel_ast::BinaryOperator::LessEqual => "<=",
                steel_ast::BinaryOperator::Greater => ">",
                steel_ast::BinaryOperator::GreaterEqual => ">=",
                steel_ast::BinaryOperator::And => "&&",
                steel_ast::BinaryOperator::Or => "||",
            };
            format!(
                "({} {symbol} {})",
                describe(left, interner),
                describe(right, interner)
            )
        }
        ExpressionKind::Call { callee, arguments } => {
            let arguments = arguments
                .iter()
                .map(|argument| describe(argument, interner))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{}({arguments})", describe(callee, interner))
        }
        _ => "<extended-expression>".to_owned(),
    }
}
