use steel_ast::{Block, Expression, ExpressionKind, StatementKind, TypeKind};
use steel_parser::parse_source;
use steel_span::{FileId, Interner};

fn expression_shape(expr: &Expression, names: &Interner) -> String {
    match &expr.kind {
        ExpressionKind::Name(name) => names.resolve(*name).unwrap_or("?").to_owned(),
        ExpressionKind::Integer(value) => value.to_string(),
        ExpressionKind::Boolean(value) => value.to_string(),
        ExpressionKind::Field { base, field } => format!(
            "{}.{}",
            expression_shape(base, names),
            names.resolve(*field).unwrap_or("?")
        ),
        ExpressionKind::Assign { target, value } => format!(
            "assign({}, {})",
            expression_shape(target, names),
            expression_shape(value, names)
        ),
        ExpressionKind::If {
            cond,
            then_block,
            else_block,
        } => format!(
            "if {} {} else {}",
            expression_shape(cond, names),
            block_shape(then_block, names),
            else_block
                .as_ref()
                .map_or("none".to_owned(), |b| block_shape(b, names))
        ),
        ExpressionKind::Loop { body } => format!("loop {}", block_shape(body, names)),
        _ => "other".to_owned(),
    }
}

fn block_shape(block: &Block, names: &Interner) -> String {
    let mut parts = Vec::new();
    for statement in &block.statements {
        parts.push(match &statement.kind {
            StatementKind::Expression(expr) => expression_shape(expr, names),
            StatementKind::Break(None) => "break".to_owned(),
            _ => "other".to_owned(),
        });
    }
    if let Some(tail) = &block.tail {
        parts.push(expression_shape(tail, names));
    }
    format!("{{ {} }}", parts.join("; "))
}

#[test]
fn structured_syntax_matches_snapshot() {
    let mut names = Interner::new();
    let ast = parse_source(
        "struct P { x: i32 } fn f(p: &mut P) { if true { p.x = 1; } else if false { loop { break; } } }",
        FileId(0),
        &mut names,
    ).unwrap();
    let function = &ast.functions[0];
    let reference = matches!(
        function.parameters[0].ty.kind,
        TypeKind::Ref { mutable: true, .. }
    );
    let actual = format!(
        "struct {} fields={}\nparameter &mut={}\n{}\n",
        names.resolve(ast.structs[0].name).unwrap(),
        ast.structs[0].fields.len(),
        reference,
        block_shape(&function.body, &names)
    );
    assert_eq!(actual, include_str!("snapshots/structured.snap"));
    assert!(parse_source("fn f() { if true {", FileId(0), &mut names).is_err());
}
