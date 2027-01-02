//! Name-resolved, ID-based high-level intermediate representation.

use std::collections::HashMap;

use steel_ast::{
    BinaryOperator, ExpressionKind, PatternKind, Program, StatementKind, TypeKind, UnaryOperator,
};
use steel_span::{Diagnostic, Interner, Span, Symbol};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DefId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct HirId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ExprId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct LocalId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StructId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct EnumId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VariantId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CapabilityKind {
    FsRead,
    FsWrite,
    Net,
    Env,
    Clock,
}

impl CapabilityKind {
    pub const ALL: [Self; 5] = [
        Self::FsRead,
        Self::FsWrite,
        Self::Net,
        Self::Env,
        Self::Clock,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::FsRead => "FsReadCap",
            Self::FsWrite => "FsWriteCap",
            Self::Net => "NetCap",
            Self::Env => "EnvCap",
            Self::Clock => "ClockCap",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.name() == name)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Intrinsic {
    WasiWriteByte,
    WasiClockNow,
}

impl Intrinsic {
    pub const ALL: [Self; 2] = [Self::WasiWriteByte, Self::WasiClockNow];

    pub const fn name(self) -> &'static str {
        match self {
            Self::WasiWriteByte => "wasi_write_byte",
            Self::WasiClockNow => "wasi_clock_now",
        }
    }

    pub const fn required_capability(self) -> CapabilityKind {
        match self {
            Self::WasiWriteByte => CapabilityKind::FsWrite,
            Self::WasiClockNow => CapabilityKind::Clock,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirIntrinsic {
    pub def_id: DefId,
    pub name: Symbol,
    pub kind: Intrinsic,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirStruct {
    pub id: StructId,
    pub name: Symbol,
    pub fields: Vec<(Symbol, TypeRef, Span)>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirEnum {
    pub id: EnumId,
    pub name: Symbol,
    pub variants: Vec<VariantId>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirVariant {
    pub id: VariantId,
    pub enum_id: EnumId,
    pub name: Symbol,
    pub payload: Option<TypeRef>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirMatchArm {
    pub pattern: HirPattern,
    pub body: ExprId,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirPattern {
    pub kind: HirPatternKind,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HirPatternKind {
    Wildcard,
    Binding(LocalId),
    Integer(i64),
    Boolean(bool),
    Variant {
        enum_id: EnumId,
        variant_id: VariantId,
        binding: Option<LocalId>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirBlock {
    pub statements: Vec<HirId>,
    pub tail: Option<ExprId>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TypeRef {
    pub kind: TypeRefKind,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TypeRefKind {
    Path(Symbol),
    Unit,
    Ref { mutable: bool, inner: Box<TypeRef> },
    Array { elem: Box<TypeRef>, len: usize },
    Slice { elem: Box<TypeRef> },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirLocal {
    pub id: LocalId,
    pub name: Symbol,
    pub mutable: bool,
    pub annotation: Option<TypeRef>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirFunction {
    pub def_id: DefId,
    pub hir_id: HirId,
    pub name: Symbol,
    pub parameters: Vec<LocalId>,
    pub return_type: Option<TypeRef>,
    pub body: Vec<HirId>,
    pub tail: Option<ExprId>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HirNode {
    Function(HirFunction),
    Statement(HirStatement),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirStatement {
    pub id: HirId,
    pub kind: HirStatementKind,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HirStatementKind {
    Let { local: LocalId, value: ExprId },
    Return(Option<ExprId>),
    Break(Option<ExprId>),
    Continue,
    Expression(ExprId),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HirExpression {
    pub id: ExprId,
    pub kind: HirExpressionKind,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HirExpressionKind {
    Integer(i64),
    Boolean(bool),
    Local(LocalId),
    Function(DefId),
    Unary {
        operator: UnaryOperator,
        operand: ExprId,
    },
    Binary {
        operator: BinaryOperator,
        left: ExprId,
        right: ExprId,
    },
    Call {
        callee: ExprId,
        arguments: Vec<ExprId>,
    },
    Block(HirBlock),
    If {
        cond: ExprId,
        then_block: HirBlock,
        else_block: Option<HirBlock>,
    },
    While {
        cond: ExprId,
        body: HirBlock,
    },
    Loop {
        body: HirBlock,
    },
    StructInit {
        definition: StructId,
        fields: Vec<(usize, ExprId)>,
    },
    EnumInit {
        variant: VariantId,
        payload: Option<ExprId>,
    },
    Match {
        scrutinee: ExprId,
        arms: Vec<HirMatchArm>,
    },
    ArrayLit(Vec<ExprId>),
    /// Backing storage of a read-only UTF-8 literal, including empty literals.
    Utf8Bytes(Vec<ExprId>),
    Len(ExprId),
    Index {
        base: ExprId,
        index: ExprId,
    },
    Slice {
        base: ExprId,
        start: Option<ExprId>,
        end: Option<ExprId>,
    },
    Field {
        base: ExprId,
        field: Symbol,
    },
    Ref {
        mutable: bool,
        expr: ExprId,
    },
    Deref {
        expr: ExprId,
    },
    Assign {
        target: ExprId,
        value: ExprId,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HirProgram {
    pub nodes: Vec<HirNode>,
    pub expressions: Vec<HirExpression>,
    pub locals: Vec<HirLocal>,
    pub structs: Vec<HirStruct>,
    pub enums: Vec<HirEnum>,
    pub variants: Vec<HirVariant>,
    pub intrinsics: Vec<HirIntrinsic>,
    /// Function definitions in source order. The index is the corresponding `DefId`.
    pub definitions: Vec<HirId>,
}

impl HirProgram {
    pub fn node(&self, id: HirId) -> Option<&HirNode> {
        self.nodes.get(id.0 as usize)
    }

    pub fn expression(&self, id: ExprId) -> Option<&HirExpression> {
        self.expressions.get(id.0 as usize)
    }

    pub fn local(&self, id: LocalId) -> Option<&HirLocal> {
        self.locals.get(id.0 as usize)
    }

    pub fn function(&self, id: DefId) -> Option<&HirFunction> {
        let hir_id = *self.definitions.get(id.0 as usize)?;
        match self.node(hir_id)? {
            HirNode::Function(function) => Some(function),
            HirNode::Statement(_) => None,
        }
    }

    pub fn functions(&self) -> impl Iterator<Item = &HirFunction> {
        self.definitions
            .iter()
            .filter_map(|id| match self.node(*id) {
                Some(HirNode::Function(function)) => Some(function),
                _ => None,
            })
    }

    pub fn statement(&self, id: HirId) -> Option<&HirStatement> {
        match self.node(id)? {
            HirNode::Statement(statement) => Some(statement),
            HirNode::Function(_) => None,
        }
    }

    pub fn enum_def(&self, id: EnumId) -> Option<&HirEnum> {
        self.enums.get(id.0 as usize)
    }

    pub fn variant(&self, id: VariantId) -> Option<&HirVariant> {
        self.variants.get(id.0 as usize)
    }
}

#[derive(Clone, Copy)]
struct FunctionBinding {
    id: DefId,
    span: Span,
}

/// Resolves functions and local names while lowering AST nodes into indexed HIR arenas.
pub fn lower(program: &Program, interner: &Interner) -> Result<HirProgram, Vec<Diagnostic>> {
    let mut lowerer = Lowerer::new(interner);
    lowerer.collect_functions(program);
    lowerer.collect_enums(program);
    lowerer.lower_functions(program);
    if lowerer.diagnostics.is_empty() {
        Ok(lowerer.hir)
    } else {
        Err(lowerer.diagnostics)
    }
}

struct Lowerer<'a> {
    interner: &'a Interner,
    hir: HirProgram,
    functions: HashMap<Symbol, FunctionBinding>,
    scopes: Vec<HashMap<Symbol, LocalId>>,
    diagnostics: Vec<Diagnostic>,
    current_def: DefId,
    structs: HashMap<Symbol, StructId>,
    enums: HashMap<Symbol, EnumId>,
    variants: HashMap<(Symbol, Symbol), VariantId>,
    loop_depth: usize,
    function_count: u32,
    intrinsic_argument: bool,
}

impl<'a> Lowerer<'a> {
    fn new(interner: &'a Interner) -> Self {
        Self {
            interner,
            hir: HirProgram::default(),
            functions: HashMap::new(),
            scopes: Vec::new(),
            diagnostics: Vec::new(),
            current_def: DefId(0),
            structs: HashMap::new(),
            enums: HashMap::new(),
            variants: HashMap::new(),
            loop_depth: 0,
            function_count: 0,
            intrinsic_argument: false,
        }
    }

    fn collect_functions(&mut self, program: &Program) {
        self.function_count = u32::try_from(program.functions.len()).unwrap_or(u32::MAX - 2);
        for definition in &program.structs {
            let id = StructId(self.hir.structs.len() as u32);
            if let Some(previous) = self.structs.get(&definition.name).copied() {
                let previous_span = self
                    .hir
                    .structs
                    .get(previous.0 as usize)
                    .map_or(definition.span, |s| s.span);
                self.diagnostics.push(
                    Diagnostic::error(
                        "E1101",
                        format!("duplicate struct `{}`", self.name(definition.name)),
                        definition.span,
                    )
                    .with_label(previous_span, "previous definition is here"),
                );
                continue;
            }
            self.structs.insert(definition.name, id);
            let mut seen = HashMap::new();
            let mut fields = Vec::new();
            for field in &definition.fields {
                if let Some(previous) = seen.insert(field.name, field.span) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E1104",
                            format!("duplicate field `{}`", self.name(field.name)),
                            field.span,
                        )
                        .with_label(previous, "previous field is here"),
                    );
                }
                fields.push((field.name, lower_type(&field.ty), field.span));
            }
            self.hir.structs.push(HirStruct {
                id,
                name: definition.name,
                fields,
                span: definition.span,
            });
        }
        for (index, function) in program.functions.iter().enumerate() {
            let id = DefId(index.min(u32::MAX as usize) as u32);
            if let Some(previous) = self.functions.get(&function.name) {
                let name = self.name(function.name);
                self.diagnostics.push(
                    Diagnostic::error(
                        "E1101",
                        format!("duplicate function definition `{name}`"),
                        function.span,
                    )
                    .with_label(previous.span, "previous definition is here"),
                );
            } else {
                self.functions.insert(
                    function.name,
                    FunctionBinding {
                        id,
                        span: function.span,
                    },
                );
            }
        }
        for kind in Intrinsic::ALL {
            let Some(name) = self.interner.lookup(kind.name()) else {
                continue;
            };
            let id = DefId(
                self.function_count
                    .saturating_add(self.hir.intrinsics.len() as u32),
            );
            if let Some(previous) = self.functions.get(&name) {
                self.diagnostics.push(Diagnostic::error(
                    "E1101",
                    format!("{} is a reserved intrinsic", kind.name()),
                    previous.span,
                ));
            } else {
                self.functions.insert(
                    name,
                    FunctionBinding {
                        id,
                        span: Span::default(),
                    },
                );
            }
            self.hir.intrinsics.push(HirIntrinsic {
                def_id: id,
                name,
                kind,
                span: Span::default(),
            });
        }
    }

    fn collect_enums(&mut self, program: &Program) {
        for definition in &program.enums {
            if self.structs.contains_key(&definition.name)
                || self.enums.contains_key(&definition.name)
            {
                self.diagnostics.push(Diagnostic::error(
                    "E1101",
                    format!("duplicate type `{}`", self.name(definition.name)),
                    definition.span,
                ));
                continue;
            }
            let enum_id = EnumId(self.hir.enums.len() as u32);
            let mut variant_ids = Vec::new();
            let mut seen = HashMap::new();
            for variant in &definition.variants {
                if let Some(previous) = seen.insert(variant.name, variant.span) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E1108",
                            format!("duplicate variant `{}`", self.name(variant.name)),
                            variant.span,
                        )
                        .with_label(previous, "previous variant is here"),
                    );
                    continue;
                }
                let id = VariantId(self.hir.variants.len() as u32);
                self.variants.insert((definition.name, variant.name), id);
                variant_ids.push(id);
                self.hir.variants.push(HirVariant {
                    id,
                    enum_id,
                    name: variant.name,
                    payload: variant.payload.as_ref().map(lower_type),
                    span: variant.span,
                });
            }
            self.enums.insert(definition.name, enum_id);
            self.hir.enums.push(HirEnum {
                id: enum_id,
                name: definition.name,
                variants: variant_ids,
                span: definition.span,
            });
        }
    }

    fn lower_functions(&mut self, program: &Program) {
        for (index, function) in program.functions.iter().enumerate() {
            self.current_def = DefId(index.min(u32::MAX as usize) as u32);
            self.scopes.clear();
            self.scopes.push(HashMap::new());

            let parameters = function
                .parameters
                .iter()
                .map(|parameter| {
                    let annotation = Some(lower_type(&parameter.ty));
                    self.add_local(
                        parameter.name,
                        parameter.mutable,
                        annotation,
                        parameter.span,
                    )
                })
                .collect();
            let mut body = Vec::with_capacity(function.body.statements.len());
            for statement in &function.body.statements {
                if let Some(id) = self.lower_statement(statement) {
                    body.push(id);
                }
            }
            let tail = function
                .body
                .tail
                .as_ref()
                .and_then(|expression| self.lower_expression(expression));
            let hir_id = HirId(self.hir.nodes.len().min(u32::MAX as usize) as u32);
            self.hir.nodes.push(HirNode::Function(HirFunction {
                def_id: self.current_def,
                hir_id,
                name: function.name,
                parameters,
                return_type: function.return_type.as_ref().map(lower_type),
                body,
                tail,
                span: function.span,
            }));
            self.hir.definitions.push(hir_id);
        }
        self.scopes.clear();
    }

    fn lower_statement(&mut self, statement: &steel_ast::Statement) -> Option<HirId> {
        let kind = match &statement.kind {
            StatementKind::Let {
                name,
                mutable,
                annotation,
                value,
            } => {
                let value = self.lower_expression(value);
                let annotation = annotation.as_ref().map(lower_type);
                let local = self.add_local(*name, *mutable, annotation, statement.span);
                let value = value?;
                HirStatementKind::Let { local, value }
            }
            StatementKind::Return(value) => HirStatementKind::Return(
                value
                    .as_ref()
                    .and_then(|expression| self.lower_expression(expression)),
            ),
            StatementKind::Break(value) => {
                if self.loop_depth == 0 {
                    self.diagnostics.push(Diagnostic::error(
                        "E2014",
                        "loop control used outside a loop",
                        statement.span,
                    ));
                }
                HirStatementKind::Break(
                    value
                        .as_ref()
                        .and_then(|value| self.lower_expression(value)),
                )
            }
            StatementKind::Continue => {
                if self.loop_depth == 0 {
                    self.diagnostics.push(Diagnostic::error(
                        "E2014",
                        "loop control used outside a loop",
                        statement.span,
                    ));
                }
                HirStatementKind::Continue
            }
            StatementKind::Expression(expression) => {
                HirStatementKind::Expression(self.lower_expression(expression)?)
            }
        };
        let id = HirId(self.hir.nodes.len().min(u32::MAX as usize) as u32);
        self.hir.nodes.push(HirNode::Statement(HirStatement {
            id,
            kind,
            span: statement.span,
        }));
        Some(id)
    }

    fn add_local(
        &mut self,
        name: Symbol,
        mutable: bool,
        annotation: Option<TypeRef>,
        span: Span,
    ) -> LocalId {
        let id = LocalId(self.hir.locals.len().min(u32::MAX as usize) as u32);
        let local = HirLocal {
            id,
            name,
            mutable,
            annotation,
            span,
        };
        if let Some(scope) = self.scopes.last_mut() {
            if let Some(previous_id) = scope.get(&name).copied() {
                let previous_span = self
                    .hir
                    .local(previous_id)
                    .map_or(span, |previous| previous.span);
                let name_text = self.name(name);
                self.diagnostics.push(
                    Diagnostic::error(
                        "E1101",
                        format!("duplicate local binding `{name_text}`"),
                        span,
                    )
                    .with_label(previous_span, "previous binding is here"),
                );
            } else {
                scope.insert(name, id);
            }
        }
        self.hir.locals.push(local);
        id
    }

    fn check_arity(&mut self, variant: VariantId, has_payload: bool, span: Span) {
        if let Some(v) = self.hir.variant(variant) {
            if v.payload.is_some() != has_payload {
                let message = if has_payload {
                    "unit variant takes no payload"
                } else {
                    "variant requires one payload"
                };
                self.diagnostics
                    .push(Diagnostic::error("E2009", message, span));
            }
        }
    }

    fn lower_expression(&mut self, expression: &steel_ast::Expression) -> Option<ExprId> {
        let kind = match &expression.kind {
            ExpressionKind::Integer(value) => HirExpressionKind::Integer(*value),
            ExpressionKind::Text(bytes) => {
                let values = bytes
                    .iter()
                    .map(|&b| {
                        self.push_expression(
                            HirExpressionKind::Integer(i64::from(b)),
                            expression.span,
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                let expr =
                    self.push_expression(HirExpressionKind::Utf8Bytes(values), expression.span)?;
                HirExpressionKind::Ref {
                    mutable: false,
                    expr,
                }
            }
            ExpressionKind::Boolean(value) => HirExpressionKind::Boolean(*value),
            ExpressionKind::Name(name) => {
                let local = self
                    .scopes
                    .iter()
                    .rev()
                    .find_map(|scope| scope.get(name).copied());
                if let Some(local) = local {
                    HirExpressionKind::Local(local)
                } else if let Some(function) = self.functions.get(name) {
                    HirExpressionKind::Function(function.id)
                } else {
                    let name_text = self.name(*name);
                    let capability_value = CapabilityKind::from_name(name_text).is_some();
                    self.diagnostics.push(Diagnostic::error(
                        if capability_value { "E0402" } else if self.intrinsic_argument { "E0401" } else { "E1102" },
                        if capability_value {
                            format!("capability `{name_text}` can only arrive as a function parameter")
                        } else if self.intrinsic_argument {
                            format!("WASI intrinsic requires a capability parameter, but `{name_text}` is unavailable")
                        } else {
                            format!("cannot find `{name_text}` in this scope")
                        },
                        expression.span,
                    ));
                    return None;
                }
            }
            ExpressionKind::Unary { operator, operand } => HirExpressionKind::Unary {
                operator: *operator,
                operand: self.lower_expression(operand)?,
            },
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                let left = self.lower_expression(left);
                let right = self.lower_expression(right);
                match (left, right) {
                    (Some(left), Some(right)) => HirExpressionKind::Binary {
                        operator: *operator,
                        left,
                        right,
                    },
                    _ => return None,
                }
            }
            ExpressionKind::Call { callee, arguments } => {
                if let ExpressionKind::Field { base, field } = &callee.kind {
                    if self.name(*field) == "len" && arguments.is_empty() {
                        let base = self.lower_expression(base)?;
                        return self.push_expression(HirExpressionKind::Len(base), expression.span);
                    }
                }
                let intrinsic_call = match callee.kind {
                    ExpressionKind::Name(name) => self
                        .functions
                        .get(&name)
                        .is_some_and(|binding| binding.id.0 >= self.function_count),
                    _ => false,
                };
                let callee = self.lower_expression(callee);
                let previous = self.intrinsic_argument;
                self.intrinsic_argument = intrinsic_call;
                let arguments = arguments
                    .iter()
                    .filter_map(|argument| self.lower_expression(argument))
                    .collect();
                self.intrinsic_argument = previous;
                let callee = callee?;
                HirExpressionKind::Call { callee, arguments }
            }
            ExpressionKind::Block(block) => HirExpressionKind::Block(self.lower_block(block)),
            ExpressionKind::If {
                cond,
                then_block,
                else_block,
            } => HirExpressionKind::If {
                cond: self.lower_expression(cond)?,
                then_block: self.lower_block(then_block),
                else_block: else_block.as_ref().map(|block| self.lower_block(block)),
            },
            ExpressionKind::While { cond, body } => {
                let cond = self.lower_expression(cond)?;
                self.loop_depth += 1;
                let body = self.lower_block(body);
                self.loop_depth -= 1;
                HirExpressionKind::While { cond, body }
            }
            ExpressionKind::Loop { body } => {
                self.loop_depth += 1;
                let body = self.lower_block(body);
                self.loop_depth -= 1;
                HirExpressionKind::Loop { body }
            }
            ExpressionKind::StructInit { name, fields } => {
                let Some(definition) = self.structs.get(name).copied() else {
                    self.diagnostics.push(Diagnostic::error(
                        "E1105",
                        format!("unknown struct `{}`", self.name(*name)),
                        expression.span,
                    ));
                    return None;
                };
                let declared = self
                    .hir
                    .structs
                    .get(definition.0 as usize)
                    .map(|s| s.fields.clone())
                    .unwrap_or_default();
                let mut seen = HashMap::new();
                let mut resolved = Vec::new();
                for (name, value, span) in fields {
                    let index = declared.iter().position(|(field, _, _)| field == name);
                    if let Some(index) = index {
                        if seen.insert(index, *span).is_some() {
                            self.diagnostics.push(Diagnostic::error(
                                "E1104",
                                format!("duplicate field `{}`", self.name(*name)),
                                *span,
                            ));
                        }
                        if let Some(value) = self.lower_expression(value) {
                            resolved.push((index, value));
                        }
                    } else {
                        self.diagnostics.push(Diagnostic::error(
                            "E1106",
                            format!("unknown field `{}`", self.name(*name)),
                            *span,
                        ));
                        self.lower_expression(value);
                    }
                }
                for (index, (name, _, span)) in declared.iter().enumerate() {
                    if !seen.contains_key(&index) {
                        self.diagnostics.push(Diagnostic::error(
                            "E1107",
                            format!("missing field `{}`", self.name(*name)),
                            *span,
                        ));
                    }
                }
                HirExpressionKind::StructInit {
                    definition,
                    fields: resolved,
                }
            }
            ExpressionKind::EnumInit {
                enum_name,
                variant,
                payload,
            } => {
                let Some(variant_id) = self.variants.get(&(*enum_name, *variant)).copied() else {
                    self.diagnostics.push(Diagnostic::error(
                        "E1108",
                        format!(
                            "unknown variant `{}::{}`",
                            self.name(*enum_name),
                            self.name(*variant)
                        ),
                        expression.span,
                    ));
                    return None;
                };
                self.check_arity(variant_id, payload.is_some(), expression.span);
                HirExpressionKind::EnumInit {
                    variant: variant_id,
                    payload: payload
                        .as_ref()
                        .and_then(|payload| self.lower_expression(payload)),
                }
            }
            ExpressionKind::Match { scrutinee, arms } => {
                let scrutinee = self.lower_expression(scrutinee)?;
                let mut lowered_arms = Vec::with_capacity(arms.len());
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    let pattern = match &arm.pattern.kind {
                        PatternKind::Wildcard => Some(HirPatternKind::Wildcard),
                        PatternKind::Binding(name) => Some(HirPatternKind::Binding(
                            self.add_local(*name, false, None, arm.pattern.span),
                        )),
                        PatternKind::Integer(value) => Some(HirPatternKind::Integer(*value)),
                        PatternKind::Boolean(value) => Some(HirPatternKind::Boolean(*value)),
                        PatternKind::Variant {
                            enum_name,
                            variant,
                            binding,
                        } => {
                            if let Some(variant_id) =
                                self.variants.get(&(*enum_name, *variant)).copied()
                            {
                                self.check_arity(variant_id, binding.is_some(), arm.pattern.span);
                                let enum_id = self
                                    .hir
                                    .variant(variant_id)
                                    .map_or(EnumId(u32::MAX), |definition| definition.enum_id);
                                let binding =
                                    binding.filter(|name| self.name(*name) != "_").map(|name| {
                                        self.add_local(name, false, None, arm.pattern.span)
                                    });
                                Some(HirPatternKind::Variant {
                                    enum_id,
                                    variant_id,
                                    binding,
                                })
                            } else {
                                self.diagnostics.push(Diagnostic::error(
                                    "E1108",
                                    format!(
                                        "unknown variant `{}::{}`",
                                        self.name(*enum_name),
                                        self.name(*variant)
                                    ),
                                    arm.pattern.span,
                                ));
                                None
                            }
                        }
                    };
                    let body = self.lower_expression(&arm.body);
                    self.scopes.pop();
                    if let (Some(kind), Some(body)) = (pattern, body) {
                        lowered_arms.push(HirMatchArm {
                            pattern: HirPattern {
                                kind,
                                span: arm.pattern.span,
                            },
                            body,
                            span: arm.span,
                        });
                    }
                }
                HirExpressionKind::Match {
                    scrutinee,
                    arms: lowered_arms,
                }
            }
            ExpressionKind::ArrayLit(elements) => HirExpressionKind::ArrayLit(
                elements
                    .iter()
                    .filter_map(|element| self.lower_expression(element))
                    .collect(),
            ),
            ExpressionKind::Index { base, index } => HirExpressionKind::Index {
                base: self.lower_expression(base)?,
                index: self.lower_expression(index)?,
            },
            ExpressionKind::Slice { base, start, end } => HirExpressionKind::Slice {
                base: self.lower_expression(base)?,
                start: start
                    .as_ref()
                    .and_then(|start| self.lower_expression(start)),
                end: end.as_ref().and_then(|end| self.lower_expression(end)),
            },
            ExpressionKind::Field { base, field } => HirExpressionKind::Field {
                base: self.lower_expression(base)?,
                field: *field,
            },
            ExpressionKind::Ref { mutable, expr } => HirExpressionKind::Ref {
                mutable: *mutable,
                expr: self.lower_expression(expr)?,
            },
            ExpressionKind::Deref { expr } => HirExpressionKind::Deref {
                expr: self.lower_expression(expr)?,
            },
            ExpressionKind::Assign { target, value } => HirExpressionKind::Assign {
                target: self.lower_expression(target)?,
                value: self.lower_expression(value)?,
            },
        };
        self.push_expression(kind, expression.span)
    }

    fn push_expression(&mut self, kind: HirExpressionKind, span: Span) -> Option<ExprId> {
        let id = ExprId(self.hir.expressions.len().min(u32::MAX as usize) as u32);
        self.hir.expressions.push(HirExpression { id, kind, span });
        Some(id)
    }

    fn lower_block(&mut self, block: &steel_ast::Block) -> HirBlock {
        self.scopes.push(HashMap::new());
        let statements = block
            .statements
            .iter()
            .filter_map(|statement| self.lower_statement(statement))
            .collect();
        let tail = block
            .tail
            .as_ref()
            .and_then(|expression| self.lower_expression(expression));
        self.scopes.pop();
        HirBlock {
            statements,
            tail,
            span: block.span,
        }
    }

    fn name(&self, symbol: Symbol) -> &str {
        self.interner.resolve(symbol).unwrap_or("<invalid-symbol>")
    }
}

fn lower_type(ty: &steel_ast::Type) -> TypeRef {
    let kind = match &ty.kind {
        TypeKind::Path(symbol) => TypeRefKind::Path(*symbol),
        TypeKind::Unit => TypeRefKind::Unit,
        TypeKind::Ref { mutable, inner } => TypeRefKind::Ref {
            mutable: *mutable,
            inner: Box::new(lower_type(inner)),
        },
        TypeKind::Array { elem, len } => TypeRefKind::Array {
            elem: Box::new(lower_type(elem)),
            len: *len,
        },
        TypeKind::Slice { elem } => TypeRefKind::Slice {
            elem: Box::new(lower_type(elem)),
        },
    };
    TypeRef {
        kind,
        span: ty.span,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use steel_span::{FileId, Interner};

    #[test]
    fn ids_resolve_nested_calls_and_bindings() {
        let mut interner = Interner::new();
        let source = "fn id(x: i32) -> i32 { let y = x; y } fn main() -> i32 { id(id(4)) }";
        let ast = steel_parser::parse_source(source, FileId(0), &mut interner).unwrap();
        let hir = lower(&ast, &interner).unwrap();
        assert_eq!(hir.definitions.len(), 2);
        assert_eq!(hir.expressions.len(), 7);
        let function = hir.function(DefId(1)).unwrap();
        let tail = hir.expression(function.tail.unwrap()).unwrap();
        assert!(matches!(tail.kind, HirExpressionKind::Call { .. }));
    }

    #[test]
    fn reports_undeclared_and_duplicate_names() {
        let mut interner = Interner::new();
        let source = "fn main() -> i32 { let x = missing; let x = 1; x } fn main() -> i32 { 0 }";
        let ast = steel_parser::parse_source(source, FileId(0), &mut interner).unwrap();
        let errors = lower(&ast, &interner).unwrap_err();
        assert!(errors.iter().any(|error| error.code == "E1101"));
        assert!(errors.iter().any(|error| error.code == "E1102"));
    }

    #[test]
    fn exposes_function_and_statement_ids_without_ast_copies() {
        let mut interner = Interner::new();
        let ast =
            steel_parser::parse_source("fn main() { let x = 1; x; }", FileId(0), &mut interner)
                .unwrap();
        let hir = lower(&ast, &interner).unwrap();
        let function = hir.function(DefId(0)).unwrap();
        assert!(hir.statement(function.body[0]).is_some());
        assert_eq!(function.hir_id.0 as usize, hir.definitions[0].0 as usize);
    }
}
