//! Type inference and checking for the currently implemented Steel subset.

mod layout;
pub use layout::{align_up, enum_layout, layout_of, layout_order};

use std::collections::HashSet;
use std::fmt;

use steel_ast::{BinaryOperator, UnaryOperator};
use steel_hir::{
    CapabilityKind, DefId, EnumId, ExprId, HirBlock, HirExpressionKind, HirFunction,
    HirPatternKind, HirProgram, HirStatementKind, Intrinsic, LocalId, StructId, TypeRef,
    TypeRefKind, VariantId,
};
use steel_span::{Diagnostic, Interner, Span, Symbol};

/// The pointee of a basic reference. Nested references are not supported yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TypeId {
    I32,
    I64,
    U8,
    Usize,
    F64,
    Bool,
    Struct(StructId),
    Enum(EnumId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ElementId {
    Value(TypeId),
    Array(u32),
}
impl ElementId {
    pub fn resolve(self, arrays: &[Type]) -> Option<Type> {
        match self {
            Self::Value(id) => Some(Type::from_id(id)),
            Self::Array(i) => arrays
                .get(i as usize)
                .copied()
                .filter(|t| matches!(t, Type::Array { .. })),
        }
    }
}
impl fmt::Display for ElementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(id) => write!(f, "{}", Type::from_id(*id)),
            Self::Array(i) => write!(f, "array#{i}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Type {
    I32,
    I64,
    U8,
    Usize,
    F64,
    Bool,
    Capability(CapabilityKind),
    Void,
    Struct(StructId),
    Enum(EnumId),
    Array {
        elem: ElementId,
        len: usize,
    },
    Slice {
        elem: ElementId,
    },
    Ref {
        mutable: bool,
        inner: TypeId,
    },
    /// Internal MIR address of a stack slot or field.
    Address,
    Never,
    Function(DefId),
    Error,
}

impl Type {
    pub fn is_aggregate(self) -> bool {
        matches!(
            self,
            Self::Struct(_) | Self::Enum(_) | Self::Array { .. } | Self::Slice { .. }
        )
    }
    pub fn is_owned_data(self) -> bool {
        self.type_id().is_some() || matches!(self, Self::Array { .. })
    }
    fn is_borrow(self) -> bool {
        matches!(self, Self::Ref { .. } | Self::Slice { .. })
    }
    pub fn element(self) -> Option<ElementId> {
        match self {
            Self::Array { elem, .. } | Self::Slice { elem } => Some(elem),
            _ => None,
        }
    }
    pub fn type_id(self) -> Option<TypeId> {
        Some(match self {
            Self::I32 => TypeId::I32,
            Self::I64 => TypeId::I64,
            Self::U8 => TypeId::U8,
            Self::Usize => TypeId::Usize,
            Self::F64 => TypeId::F64,
            Self::Bool => TypeId::Bool,
            Self::Struct(id) => TypeId::Struct(id),
            Self::Enum(id) => TypeId::Enum(id),
            _ => return None,
        })
    }
    pub fn from_id(id: TypeId) -> Self {
        match id {
            TypeId::I32 => Self::I32,
            TypeId::I64 => Self::I64,
            TypeId::U8 => Self::U8,
            TypeId::Usize => Self::Usize,
            TypeId::F64 => Self::F64,
            TypeId::Bool => Self::Bool,
            TypeId::Struct(id) => Self::Struct(id),
            TypeId::Enum(id) => Self::Enum(id),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldLayout {
    pub name: Symbol,
    pub ty: Type,
    pub offset: u32,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StructLayout {
    pub size: u32,
    pub align: u32,
    pub fields: Vec<FieldLayout>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnumVariantLayout {
    pub tag: u32,
    pub payload: Option<Type>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnumLayout {
    pub size: u32,
    pub align: u32,
    pub tag_size: u32,
    pub payload_offset: u32,
    pub variants: Vec<EnumVariantLayout>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerWidth {
    Bits32,
    Bits64,
}

impl Default for PointerWidth {
    fn default() -> Self {
        Self::Bits64
    }
}

impl PointerWidth {
    pub fn bytes(self) -> u32 {
        if self == Self::Bits32 { 4 } else { 8 }
    }
    fn usize_max(self) -> i64 {
        match self {
            Self::Bits32 => u32::MAX as i64,
            Self::Bits64 => i64::MAX,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::I32 => formatter.write_str("i32"),
            Self::I64 => formatter.write_str("i64"),
            Self::U8 => formatter.write_str("u8"),
            Self::Usize => formatter.write_str("usize"),
            Self::F64 => formatter.write_str("f64"),
            Self::Bool => formatter.write_str("bool"),
            Self::Capability(kind) => formatter.write_str(kind.name()),
            Self::Void => formatter.write_str("void"),
            Self::Struct(id) => write!(formatter, "struct#{}", id.0),
            Self::Enum(id) => write!(formatter, "enum#{}", id.0),
            Self::Array { elem, len } => write!(formatter, "[{}; {len}]", elem),
            Self::Slice { elem } => write!(formatter, "&[{}]", elem),
            Self::Ref { mutable, inner } => write!(
                formatter,
                "&{}{}",
                if *mutable { "mut " } else { "" },
                Self::from_id(*inner)
            ),
            Self::Address => formatter.write_str("address"),
            Self::Never => formatter.write_str("never"),
            Self::Function(definition) => write!(formatter, "function#{}", definition.0),
            Self::Error => formatter.write_str("<error>"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FunctionType {
    pub parameters: Vec<Type>,
    pub result: Type,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TypedHir {
    pub hir: HirProgram,
    /// Parallel to `hir.expressions`; every expression has one inferred or checked type.
    pub expression_types: Vec<Type>,
    /// Parallel to `hir.locals`; let bindings are inferred in declaration order.
    pub local_types: Vec<Type>,
    /// Parallel to `hir.definitions`; signatures are collected before body checking.
    pub function_signatures: Vec<FunctionType>,
    pub intrinsics: Vec<Option<Intrinsic>>,
    pub layouts: Vec<StructLayout>,
    pub enum_layouts: Vec<EnumLayout>,
    pub arrays: Vec<Type>,
    pub field_indices: Vec<Option<usize>>,
    pub pointer_width: PointerWidth,
}

impl TypedHir {
    pub fn expression_type(&self, id: ExprId) -> Option<Type> {
        self.expression_types.get(id.0 as usize).copied()
    }

    pub fn local_type(&self, id: LocalId) -> Option<Type> {
        self.local_types.get(id.0 as usize).copied()
    }

    pub fn function_type(&self, id: DefId) -> Option<&FunctionType> {
        self.function_signatures.get(id.0 as usize)
    }
}

/// Resolves signatures, checks expressions, infers local bindings, and validates returns.
pub fn check(hir: HirProgram, interner: &Interner) -> Result<TypedHir, Vec<Diagnostic>> {
    check_with_pointer_width(hir, interner, PointerWidth::Bits64)
}

/// Checks target-sized integer literals for the requested pointer width.
pub fn check_with_pointer_width(
    hir: HirProgram,
    interner: &Interner,
    pointer_width: PointerWidth,
) -> Result<TypedHir, Vec<Diagnostic>> {
    Checker::new(hir, interner, pointer_width).check_program()
}

struct Checker<'a> {
    hir: HirProgram,
    interner: &'a Interner,
    expression_types: Vec<Type>,
    local_types: Vec<Type>,
    function_signatures: Vec<FunctionType>,
    intrinsics: Vec<Option<Intrinsic>>,
    diagnostics: Vec<Diagnostic>,
    loops: Vec<(bool, Option<Type>, Option<Type>)>,
    current_return: Type,
    struct_fields: Vec<Vec<(Symbol, Type, Span)>>,
    arrays: Vec<Type>,
    enum_payloads: Vec<Vec<(VariantId, Option<Type>, Span)>>,
    field_indices: Vec<Option<usize>>,
    scope_depth: usize,
    local_depths: Vec<usize>,
    reference_origins: Vec<usize>,
    expression_origins: Vec<Option<usize>>,
    loop_origins: Vec<usize>,
    pointer_width: PointerWidth,
    current_capabilities: HashSet<CapabilityKind>,
}

impl<'a> Checker<'a> {
    fn new(hir: HirProgram, interner: &'a Interner, pointer_width: PointerWidth) -> Self {
        Self {
            expression_types: vec![Type::Error; hir.expressions.len()],
            local_types: vec![Type::Error; hir.locals.len()],
            function_signatures: Vec::with_capacity(hir.definitions.len()),
            intrinsics: Vec::new(),
            field_indices: vec![None; hir.expressions.len()],
            scope_depth: 0,
            local_depths: vec![0; hir.locals.len()],
            reference_origins: vec![0; hir.locals.len()],
            expression_origins: vec![None; hir.expressions.len()],
            loop_origins: Vec::new(),
            hir,
            interner,
            diagnostics: Vec::new(),
            loops: Vec::new(),
            current_return: Type::Void,
            struct_fields: Vec::new(),
            arrays: Vec::new(),
            enum_payloads: Vec::new(),
            pointer_width,
            current_capabilities: HashSet::new(),
        }
    }

    fn check_program(mut self) -> Result<TypedHir, Vec<Diagnostic>> {
        self.collect_structs();
        self.collect_enums();
        let (layouts, enum_layouts) = self.compute_layouts();
        self.collect_signatures();
        let functions: Vec<_> = self.hir.functions().cloned().collect();
        for function in functions {
            self.check_function(&function);
        }
        if self.diagnostics.is_empty() {
            for (i, ty) in self
                .local_types
                .iter()
                .enumerate()
                .map(|(i, t)| (self.hir.locals[i].span, t))
                .chain(
                    self.hir
                        .functions()
                        .zip(&self.function_signatures)
                        .map(|(f, s)| (f.span, &s.result)),
                )
            {
                if matches!(ty, Type::Array { .. })
                    && layout_of(
                        *ty,
                        self.pointer_width,
                        &layouts,
                        &enum_layouts,
                        &self.arrays,
                    )
                    .is_none()
                {
                    self.diagnostics.push(Diagnostic::error(
                        "E2019",
                        "array size exceeds target storage",
                        i,
                    ));
                }
            }
        }
        if self.diagnostics.is_empty() {
            Ok(TypedHir {
                hir: self.hir,
                expression_types: self.expression_types,
                local_types: self.local_types,
                function_signatures: self.function_signatures,
                intrinsics: self.intrinsics,
                layouts,
                enum_layouts,
                arrays: self.arrays,
                field_indices: self.field_indices,
                pointer_width: self.pointer_width,
            })
        } else {
            Err(self.diagnostics)
        }
    }

    fn collect_signatures(&mut self) {
        let functions: Vec<_> = self.hir.functions().cloned().collect();
        for function in functions {
            let parameter_annotations: Vec<_> = function
                .parameters
                .iter()
                .map(|local_id| {
                    self.hir
                        .local(*local_id)
                        .and_then(|local| local.annotation.clone())
                })
                .collect();
            let parameters: Vec<Type> = parameter_annotations
                .iter()
                .map(|annotation| {
                    annotation
                        .as_ref()
                        .map(|ty| self.resolve_type(ty))
                        .unwrap_or(Type::Error)
                })
                .collect();
            let result = function
                .return_type
                .as_ref()
                .map(|ty| self.resolve_type(ty))
                .unwrap_or(Type::Void);
            if result.is_borrow() {
                self.diagnostics.push(Diagnostic::error(
                    "E2018",
                    "returning references is not supported by the basic lifetime model",
                    function.span,
                ));
            }
            if matches!(result, Type::Capability(_)) {
                self.diagnostics.push(Diagnostic::error(
                    "E0402",
                    "capabilities cannot be returned",
                    function.span,
                ));
            }
            for ty in &parameters {
                if *ty == Type::Void {
                    self.diagnostics.push(Diagnostic::error(
                        "E2018",
                        "parameters cannot have type void",
                        function.span,
                    ));
                }
            }
            self.function_signatures
                .push(FunctionType { parameters, result });
            self.intrinsics.push(None);
        }
        for intrinsic in self.hir.intrinsics.clone() {
            let (parameters, result) = match intrinsic.kind {
                Intrinsic::WasiWriteByte => (
                    vec![Type::Capability(CapabilityKind::FsWrite), Type::U8],
                    Type::I32,
                ),
                Intrinsic::WasiClockNow => {
                    (vec![Type::Capability(CapabilityKind::Clock)], Type::I64)
                }
            };
            let definition = intrinsic.def_id.0 as usize;
            if self.function_signatures.len() < definition {
                self.function_signatures.resize(
                    definition,
                    FunctionType {
                        parameters: Vec::new(),
                        result: Type::Error,
                    },
                );
                self.intrinsics.resize(definition, None);
            }
            self.function_signatures
                .push(FunctionType { parameters, result });
            self.intrinsics.push(Some(intrinsic.kind));
        }
    }

    fn resolve_type(&mut self, ty: &TypeRef) -> Type {
        match &ty.kind {
            TypeRefKind::Unit => Type::Void,
            TypeRefKind::Ref { mutable, inner } => {
                if let TypeRefKind::Slice { elem } = &inner.kind {
                    let element = self.resolve_type(elem);
                    if matches!(element, Type::Capability(_)) {
                        self.diagnostics.push(Diagnostic::error(
                            "E0402",
                            "capabilities cannot be slice elements",
                            ty.span,
                        ));
                    } else if !*mutable && let Some(elem) = self.element_id(element) {
                        return Type::Slice { elem };
                    } else if element != Type::Error {
                        self.diagnostics.push(Diagnostic::error(
                            "E2018",
                            "expected an immutable slice of owned values",
                            ty.span,
                        ));
                    }
                    return Type::Error;
                }
                let inner = self.resolve_type(inner);
                if let Some(inner) = inner.type_id() {
                    Type::Ref {
                        mutable: *mutable,
                        inner,
                    }
                } else {
                    if inner != Type::Error {
                        self.diagnostics.push(Diagnostic::error(
                            "E2018",
                            "references require a primitive, enum, or struct pointee",
                            ty.span,
                        ));
                    }
                    Type::Error
                }
            }
            TypeRefKind::Path(symbol) => match self.interner.resolve(*symbol).unwrap_or("") {
                "i32" => Type::I32,
                "i64" => Type::I64,
                "u8" => Type::U8,
                "usize" => Type::Usize,
                "f64" => Type::F64,
                "bool" => Type::Bool,
                "void" => Type::Void,
                _ => {
                    if let Some(capability) =
                        CapabilityKind::from_name(self.interner.resolve(*symbol).unwrap_or(""))
                    {
                        return Type::Capability(capability);
                    }
                    if let Some(definition) = self.hir.structs.iter().find(|s| s.name == *symbol) {
                        return Type::Struct(definition.id);
                    }
                    if let Some(definition) = self.hir.enums.iter().find(|e| e.name == *symbol) {
                        return Type::Enum(definition.id);
                    }
                    let name = self.interner.resolve(*symbol).unwrap_or("<invalid-symbol>");
                    self.diagnostics.push(Diagnostic::error(
                        "E2001",
                        format!("unknown type `{name}`"),
                        ty.span,
                    ));
                    Type::Error
                }
            },
            TypeRefKind::Array { elem, len } => {
                let elem = self.resolve_type(elem);
                if let Type::Capability(_) = elem {
                    self.diagnostics.push(Diagnostic::error(
                        "E0402",
                        "capabilities cannot be array elements",
                        ty.span,
                    ));
                    return Type::Error;
                }
                if let Some(elem) = self.element_id(elem) {
                    Type::Array { elem, len: *len }
                } else {
                    if elem != Type::Error {
                        self.diagnostics.push(Diagnostic::error(
                            "E2018",
                            "array elements must be sized values",
                            ty.span,
                        ));
                    }
                    Type::Error
                }
            }
            TypeRefKind::Slice { elem } => {
                let inner = self.resolve_type(elem);
                let code = if matches!(inner, Type::Capability(_)) {
                    "E0402"
                } else {
                    "E2018"
                };
                self.diagnostics.push(Diagnostic::error(
                    code,
                    "slice types require &[T] with owned elements",
                    ty.span,
                ));
                Type::Error
            }
        }
    }

    fn check_type_name(&mut self, symbol: Symbol, span: Span) {
        let Some(name) = self.interner.resolve(symbol) else {
            return;
        };
        let capability = CapabilityKind::from_name(name).is_some();
        if capability
            || matches!(
                name,
                "i32" | "i64" | "usize" | "f64" | "u8" | "bool" | "void"
            )
        {
            self.diagnostics.push(Diagnostic::error(
                if capability { "E0402" } else { "E2018" },
                format!("cannot redefine built-in type `{name}`"),
                span,
            ));
        }
    }

    fn collect_structs(&mut self) {
        for definition in self.hir.structs.clone() {
            self.check_type_name(definition.name, definition.span);
            let mut fields = Vec::new();
            for (name, ty, span) in definition.fields {
                let ty = self.resolve_type(&ty);
                if matches!(
                    ty,
                    Type::Void | Type::Ref { .. } | Type::Slice { .. } | Type::Capability(_)
                ) {
                    self.diagnostics.push(Diagnostic::error(
                        "E2018",
                        "struct fields must be values without references or capabilities",
                        span,
                    ));
                }
                fields.push((name, ty, span));
            }
            self.struct_fields.push(fields);
        }
    }

    fn collect_enums(&mut self) {
        for definition in self.hir.enums.clone() {
            self.check_type_name(definition.name, definition.span);
            if definition.variants.is_empty() {
                self.diagnostics.push(Diagnostic::error(
                    "E2018",
                    "an enum requires at least one variant",
                    definition.span,
                ));
            }
            let mut variants = Vec::new();
            for variant_id in definition.variants {
                let Some(variant) = self.hir.variant(variant_id).cloned() else {
                    continue;
                };
                let payload = variant.payload.as_ref().map(|ty| self.resolve_type(ty));
                if matches!(payload, Some(Type::Capability(_))) {
                    self.diagnostics.push(Diagnostic::error(
                        "E0402",
                        "capabilities cannot be enum payloads",
                        variant.span,
                    ));
                }
                if matches!(
                    payload,
                    Some(Type::Void | Type::Ref { .. } | Type::Slice { .. })
                ) {
                    self.diagnostics.push(Diagnostic::error(
                        "E2018",
                        "enum payloads must be sized values without references",
                        variant.span,
                    ));
                }
                variants.push((variant_id, payload, variant.span));
            }
            self.enum_payloads.push(variants);
        }
    }

    fn element_id(&mut self, ty: Type) -> Option<ElementId> {
        if !matches!(ty, Type::Array { .. }) {
            return ty.type_id().map(ElementId::Value);
        }
        let index = self
            .arrays
            .iter()
            .position(|&a| a == ty)
            .unwrap_or_else(|| {
                self.arrays.push(ty);
                self.arrays.len() - 1
            });
        Some(ElementId::Array(u32::try_from(index).ok()?))
    }

    fn check_function(&mut self, function: &HirFunction) {
        let signature = self
            .function_signatures
            .get(function.def_id.0 as usize)
            .cloned()
            .unwrap_or(FunctionType {
                parameters: Vec::new(),
                result: Type::Error,
            });
        self.current_return = signature.result;
        self.current_capabilities = signature
            .parameters
            .iter()
            .filter_map(|ty| {
                if let Type::Capability(kind) = ty {
                    Some(*kind)
                } else {
                    None
                }
            })
            .collect();
        for (index, parameter) in function.parameters.iter().enumerate() {
            if signature
                .parameters
                .get(index)
                .is_some_and(|ty| matches!(ty, Type::Capability(_)))
                && self
                    .hir
                    .local(*parameter)
                    .is_some_and(|local| local.mutable)
            {
                self.diagnostics.push(Diagnostic::error(
                    "E0402",
                    "capability parameters cannot be mutable",
                    self.hir
                        .local(*parameter)
                        .map_or(function.span, |local| local.span),
                ));
            }
        }
        self.loops.clear();
        self.loop_origins.clear();
        for (index, local) in function.parameters.iter().enumerate() {
            if let Some(slot) = self.local_types.get_mut(local.0 as usize) {
                *slot = signature
                    .parameters
                    .get(index)
                    .copied()
                    .unwrap_or(Type::Error);
            }
            if let Some(depth) = self.local_depths.get_mut(local.0 as usize) {
                *depth = 1;
            }
            if let Some(origin) = self.reference_origins.get_mut(local.0 as usize) {
                *origin = 0;
            }
        }
        let block = HirBlock {
            statements: function.body.clone(),
            tail: function.tail,
            span: function.span,
        };
        let actual = self.check_block(&block, Some(signature.result));
        if actual == Type::Void && signature.result != Type::Void && signature.result != Type::Error
        {
            self.diagnostics.push(Diagnostic::error(
                "E2010",
                format!(
                    "function returning `{}` does not return a value on every path",
                    signature.result
                ),
                function.span,
            ));
        } else {
            let result_span = function
                .tail
                .map_or(function.span, |tail| self.expr_span(tail));
            self.require_compatible(actual, signature.result, result_span, "function result");
        }
    }

    fn check_block(&mut self, block: &HirBlock, expected: Option<Type>) -> Type {
        self.scope_depth += 1;
        let result = self.check_block_contents(block, expected);
        self.scope_depth -= 1;
        result
    }

    fn check_block_contents(&mut self, block: &HirBlock, expected: Option<Type>) -> Type {
        let mut diverged = false;
        let mut reachable_state = None;
        for statement_id in &block.statements {
            if diverged && reachable_state.is_none() {
                reachable_state = Some((
                    self.loops.clone(),
                    self.loop_origins.clone(),
                    self.reference_origins.clone(),
                ));
            }
            let Some(statement) = self.hir.statement(*statement_id).cloned() else {
                self.diagnostics.push(Diagnostic::error(
                    "E2000",
                    "invalid HIR statement reference",
                    block.span,
                ));
                continue;
            };
            match statement.kind {
                HirStatementKind::Let { local, value } => {
                    let annotation = self
                        .hir
                        .local(local)
                        .and_then(|local| local.annotation.clone())
                        .map(|ty| self.resolve_type(&ty));
                    let inferred = self.check_expression(value, annotation);
                    if inferred == Type::Never {
                        diverged = true;
                    }
                    let ty = if let Some(expected) = annotation {
                        self.require_compatible(inferred, expected, statement.span, "binding");
                        expected
                    } else {
                        inferred
                    };
                    if matches!(ty, Type::Capability(_)) {
                        self.diagnostics.push(Diagnostic::error(
                            "E0402",
                            "capabilities cannot be stored in local bindings",
                            statement.span,
                        ));
                    }
                    if matches!(ty, Type::Void | Type::Never | Type::Function(_)) {
                        if ty != Type::Never {
                            self.diagnostics.push(Diagnostic::error(
                                "E2013",
                                "a binding requires a value",
                                statement.span,
                            ));
                        }
                    }
                    if let Some(slot) = self.local_types.get_mut(local.0 as usize) {
                        *slot = ty;
                    }
                    if let Some(depth) = self.local_depths.get_mut(local.0 as usize) {
                        *depth = self.scope_depth;
                    }
                    if ty.is_borrow() {
                        let origin = self.reference_origin(value);
                        if origin > self.scope_depth {
                            self.reference_escape(statement.span);
                        }
                        if let Some(slot) = self.reference_origins.get_mut(local.0 as usize) {
                            *slot = origin;
                        }
                    }
                }
                HirStatementKind::Return(value) => {
                    let actual = value
                        .map(|id| self.check_expression(id, Some(self.current_return)))
                        .unwrap_or(Type::Void);
                    self.require_compatible(actual, self.current_return, statement.span, "return");
                    diverged = true;
                }
                HirStatementKind::Break(value) => {
                    let Some((is_while, previous, expected)) = self.loops.last().copied() else {
                        self.diagnostics.push(Diagnostic::error(
                            "E2014",
                            "loop control used outside a loop",
                            statement.span,
                        ));
                        diverged = true;
                        continue;
                    };
                    let actual = value
                        .map(|id| self.check_expression(id, expected.or(previous)))
                        .unwrap_or(Type::Void);
                    if is_while && value.is_some() {
                        self.diagnostics.push(Diagnostic::error(
                            "E2020",
                            "while loops cannot break with a value",
                            statement.span,
                        ));
                    }
                    if let Some(previous) = previous {
                        self.require_compatible(actual, previous, statement.span, "break value");
                    }
                    if actual.is_borrow() {
                        let origin = value.map_or(usize::MAX, |id| self.reference_origin(id));
                        if let Some(slot) = self.loop_origins.last_mut() {
                            *slot = (*slot).max(origin);
                        }
                    }
                    if let Some(context) = self.loops.last_mut() {
                        context.1 = Some(actual);
                    }
                    diverged = true;
                }
                HirStatementKind::Continue => {
                    if self.loops.is_empty() {
                        self.diagnostics.push(Diagnostic::error(
                            "E2014",
                            "loop control used outside a loop",
                            statement.span,
                        ));
                    }
                    diverged = true;
                }
                HirStatementKind::Expression(expression) => {
                    let ty = self.check_expression(expression, None);
                    if matches!(ty, Type::Function(_)) {
                        self.diagnostics.push(Diagnostic::error(
                            "E2012",
                            "function values are not supported; call the function directly",
                            statement.span,
                        ));
                    }
                    if ty == Type::Never {
                        diverged = true;
                    }
                }
            }
        }
        if diverged && reachable_state.is_none() && block.tail.is_some() {
            reachable_state = Some((
                self.loops.clone(),
                self.loop_origins.clone(),
                self.reference_origins.clone(),
            ));
        }
        let tail = block
            .tail
            .map(|id| self.check_expression(id, expected))
            .unwrap_or(Type::Void);
        if let Some((loops, loop_origins, reference_origins)) = reachable_state {
            self.loops = loops;
            self.loop_origins = loop_origins;
            self.reference_origins = reference_origins;
        }
        if diverged { Type::Never } else { tail }
    }

    fn reference_origin(&self, id: ExprId) -> usize {
        let Some(expression) = self.hir.expression(id) else {
            return usize::MAX;
        };
        match &expression.kind {
            HirExpressionKind::Local(local) => self
                .reference_origins
                .get(local.0 as usize)
                .copied()
                .unwrap_or(usize::MAX),
            HirExpressionKind::Ref { expr, .. } | HirExpressionKind::Slice { base: expr, .. } => {
                if matches!(
                    self.expression_types.get(expr.0 as usize),
                    Some(Type::Slice { .. })
                ) {
                    self.reference_origin(*expr)
                } else {
                    self.place_origin(*expr)
                }
            }
            HirExpressionKind::Match { arms, .. } => arms
                .iter()
                .filter(|arm| self.expression_types.get(arm.body.0 as usize) != Some(&Type::Never))
                .map(|arm| self.reference_origin(arm.body))
                .max()
                .unwrap_or(0),
            HirExpressionKind::Block(block) => block
                .tail
                .map_or(usize::MAX, |tail| self.reference_origin(tail)),
            HirExpressionKind::If {
                then_block,
                else_block,
                ..
            } => {
                let first = then_block
                    .tail
                    .map_or(0, |tail| self.reference_origin(tail));
                let second = else_block
                    .as_ref()
                    .and_then(|block| block.tail)
                    .map_or(0, |tail| self.reference_origin(tail));
                first.max(second)
            }
            HirExpressionKind::Loop { .. } => self
                .expression_origins
                .get(id.0 as usize)
                .copied()
                .flatten()
                .unwrap_or(usize::MAX),
            _ => usize::MAX,
        }
    }

    fn place_origin(&self, id: ExprId) -> usize {
        let Some(expression) = self.hir.expression(id) else {
            return usize::MAX;
        };
        match &expression.kind {
            HirExpressionKind::Local(local) => self
                .local_depths
                .get(local.0 as usize)
                .copied()
                .unwrap_or(usize::MAX),
            HirExpressionKind::Index { base, .. } | HirExpressionKind::Field { base, .. } => {
                if matches!(
                    self.expression_types.get(base.0 as usize),
                    Some(Type::Ref { .. } | Type::Slice { .. })
                ) {
                    self.reference_origin(*base)
                } else {
                    self.place_origin(*base)
                }
            }
            HirExpressionKind::ArrayLit(_) | HirExpressionKind::Utf8Bytes(_) => self
                .expression_origins
                .get(id.0 as usize)
                .copied()
                .flatten()
                .unwrap_or(usize::MAX),
            HirExpressionKind::Deref { expr } => self.reference_origin(*expr),
            _ => usize::MAX,
        }
    }

    fn reference_escape(&mut self, span: Span) {
        self.diagnostics.push(Diagnostic::error(
            "E2024",
            "reference may outlive its local source",
            span,
        ));
    }

    fn check_place(&mut self, id: ExprId, mutable: bool, span: Span) {
        let Some(expression) = self.hir.expression(id).cloned() else {
            return;
        };
        let valid = match expression.kind {
            HirExpressionKind::Local(local) => {
                let is_mut = self.hir.local(local).is_some_and(|local| local.mutable);
                if self
                    .local_types
                    .get(local.0 as usize)
                    .is_some_and(|ty| matches!(ty, Type::Capability(_)))
                {
                    self.diagnostics.push(Diagnostic::error(
                        "E0402",
                        "capabilities cannot be assigned or mutably borrowed",
                        span,
                    ));
                    return;
                }
                if mutable && !is_mut {
                    self.diagnostics.push(Diagnostic::error(
                        "E2021",
                        "cannot mutate or mutably borrow an immutable binding",
                        span,
                    ));
                }
                true
            }
            HirExpressionKind::Index { base, .. }
                if matches!(
                    self.expression_types.get(base.0 as usize),
                    Some(Type::Slice { .. })
                ) =>
            {
                if mutable {
                    self.diagnostics.push(Diagnostic::error(
                        "E2021",
                        "cannot write through an immutable slice",
                        span,
                    ));
                }
                true
            }
            HirExpressionKind::Field { base, .. }
                if self
                    .expression_types
                    .get(base.0 as usize)
                    .is_some_and(|ty| ty.element().is_some()) =>
            {
                false
            }
            HirExpressionKind::Index { base, .. } | HirExpressionKind::Field { base, .. } => {
                match self.expression_types.get(base.0 as usize).copied() {
                    Some(Type::Ref {
                        mutable: is_mut, ..
                    }) => {
                        if mutable && !is_mut {
                            self.diagnostics.push(Diagnostic::error(
                                "E2021",
                                "cannot mutate through an immutable reference",
                                span,
                            ));
                        }
                    }
                    _ => self.check_place(base, mutable, span),
                }
                true
            }
            HirExpressionKind::Deref { expr } => {
                match self.expression_types.get(expr.0 as usize).copied() {
                    Some(Type::Ref {
                        mutable: is_mut, ..
                    }) => {
                        if mutable && !is_mut {
                            self.diagnostics.push(Diagnostic::error(
                                "E2021",
                                "cannot mutate through an immutable reference",
                                span,
                            ));
                        }
                        true
                    }
                    Some(Type::Error) => true,
                    _ => false,
                }
            }
            _ => false,
        };
        if !valid {
            self.diagnostics.push(Diagnostic::error(
                "E2022",
                "expected an addressable place",
                span,
            ));
        }
    }

    fn check_expression(&mut self, id: ExprId, expected: Option<Type>) -> Type {
        let Some(expression) = self.hir.expression(id).cloned() else {
            self.diagnostics.push(Diagnostic::error(
                "E2000",
                "invalid HIR expression reference",
                Span::default(),
            ));
            return Type::Error;
        };
        let ty = match expression.kind {
            HirExpressionKind::Integer(value) => {
                self.integer_type(value, expected, expression.span)
            }
            HirExpressionKind::Boolean(_) => Type::Bool,
            HirExpressionKind::Local(local) => self
                .local_types
                .get(local.0 as usize)
                .copied()
                .unwrap_or_else(|| {
                    self.invalid_local(local, expression.span);
                    Type::Error
                }),
            HirExpressionKind::Function(definition) => {
                if self
                    .function_signatures
                    .get(definition.0 as usize)
                    .is_some()
                {
                    Type::Function(definition)
                } else {
                    self.diagnostics.push(Diagnostic::error(
                        "E2000",
                        "invalid HIR function reference",
                        expression.span,
                    ));
                    Type::Error
                }
            }
            HirExpressionKind::Unary { operator, operand } => {
                let operand_expected = match operator {
                    UnaryOperator::Not => Some(Type::Bool),
                    UnaryOperator::Negate => expected.filter(|ty| is_numeric(*ty)),
                };
                let operand_type = self.check_expression(operand, operand_expected);
                match operator {
                    UnaryOperator::Not
                        if operand_type == Type::Bool || operand_type == Type::Error =>
                    {
                        Type::Bool
                    }
                    UnaryOperator::Negate
                        if is_signed_or_float(operand_type) || operand_type == Type::Error =>
                    {
                        operand_type
                    }
                    _ => {
                        self.invalid_unary(operator, operand_type, expression.span);
                        Type::Error
                    }
                }
            }
            HirExpressionKind::Binary {
                operator,
                left,
                right,
            } => self.check_binary(operator, left, right, expected, expression.span),
            HirExpressionKind::Call { callee, arguments } => {
                self.check_call(callee, &arguments, expression.span)
            }
            HirExpressionKind::Block(block) => self.check_block(&block, expected),
            HirExpressionKind::If {
                cond,
                then_block,
                else_block,
            } => {
                let condition = self.check_expression(cond, Some(Type::Bool));
                self.require_compatible(
                    condition,
                    Type::Bool,
                    self.expr_span(cond),
                    "if condition",
                );
                let then_ty = self.check_block(&then_block, expected);
                let else_ty = else_block
                    .as_ref()
                    .map(|block| {
                        self.check_block(
                            block,
                            expected.or((then_ty != Type::Never).then_some(then_ty)),
                        )
                    })
                    .unwrap_or(Type::Void);
                if then_ty == Type::Never {
                    else_ty
                } else if else_ty == Type::Never {
                    then_ty
                } else {
                    self.require_compatible(else_ty, then_ty, expression.span, "if branches");
                    then_ty
                }
            }
            HirExpressionKind::While { cond, body } => {
                let condition = self.check_expression(cond, Some(Type::Bool));
                self.require_compatible(
                    condition,
                    Type::Bool,
                    self.expr_span(cond),
                    "while condition",
                );
                self.loops.push((true, None, Some(Type::Void)));
                self.loop_origins.push(0);
                let body_ty = self.check_block(&body, Some(Type::Void));
                self.require_compatible(body_ty, Type::Void, body.span, "while body");
                self.loops.pop();
                self.loop_origins.pop();
                Type::Void
            }
            HirExpressionKind::Loop { body } => {
                self.loops.push((false, None, expected));
                self.loop_origins.push(0);
                let body_ty = self.check_block(&body, Some(Type::Void));
                self.require_compatible(body_ty, Type::Void, body.span, "loop body");
                let origin = self.loop_origins.pop();
                if let Some(slot) = self.expression_origins.get_mut(id.0 as usize) {
                    *slot = origin;
                }
                self.loops
                    .pop()
                    .and_then(|(_, result, _)| result)
                    .unwrap_or(Type::Never)
            }
            HirExpressionKind::StructInit { definition, fields } => {
                let declared = self
                    .struct_fields
                    .get(definition.0 as usize)
                    .cloned()
                    .unwrap_or_default();
                for (index, value) in fields {
                    let expected = declared.get(index).map(|field| field.1);
                    let actual = self.check_expression(value, expected);
                    if let Some(expected) = expected {
                        self.require_compatible(
                            actual,
                            expected,
                            self.expr_span(value),
                            "field initializer",
                        );
                    }
                }
                Type::Struct(definition)
            }
            HirExpressionKind::EnumInit { variant, payload } => {
                let variant_info = self.variant_info(variant);
                let Some((enum_id, payload_type)) = variant_info else {
                    self.diagnostics.push(Diagnostic::error(
                        "E2000",
                        "invalid enum variant reference",
                        expression.span,
                    ));
                    return Type::Error;
                };
                match (payload, payload_type) {
                    (Some(value), Some(expected)) => {
                        let actual = self.check_expression(value, Some(expected));
                        self.require_compatible(
                            actual,
                            expected,
                            self.expr_span(value),
                            "enum payload",
                        );
                    }
                    (None, Some(_)) => self.diagnostics.push(Diagnostic::error(
                        "E2009",
                        "enum variant requires one payload value",
                        expression.span,
                    )),
                    (Some(value), None) => {
                        self.check_expression(value, None);
                        self.diagnostics.push(Diagnostic::error(
                            "E2009",
                            "unit enum variant does not accept a payload",
                            expression.span,
                        ));
                    }
                    (None, None) => {}
                }
                Type::Enum(enum_id)
            }
            HirExpressionKind::Match { scrutinee, arms } => {
                self.check_match(scrutinee, &arms, expected, expression.span)
            }
            HirExpressionKind::ArrayLit(elements) | HirExpressionKind::Utf8Bytes(elements) => {
                if let Some(slot) = self.expression_origins.get_mut(id.0 as usize) {
                    *slot = Some(self.scope_depth);
                }
                let expected_array = expected.filter(|ty| matches!(ty, Type::Array { .. }));
                let (element_type, expected_len) = match expected_array {
                    Some(Type::Array { elem, len }) => (elem.resolve(&self.arrays), Some(len)),
                    _ => (None, None),
                };
                if let Some(expected_len) = expected_len {
                    if expected_len != elements.len() {
                        self.diagnostics.push(Diagnostic::error(
                            "E2027",
                            format!(
                                "array literal has {} element(s), expected {expected_len}",
                                elements.len()
                            ),
                            expression.span,
                        ));
                    }
                }
                let mut inferred = element_type;
                for element in &elements {
                    let actual = self.check_expression(*element, inferred);
                    if let Some(expected) = inferred {
                        self.require_compatible(
                            actual,
                            expected,
                            self.expr_span(*element),
                            "array element",
                        );
                    } else if actual != Type::Error {
                        inferred = Some(actual);
                    }
                }
                let Some(element_type) = inferred else {
                    self.diagnostics.push(Diagnostic::error(
                        "E2027",
                        "cannot infer the element type of an empty array",
                        expression.span,
                    ));
                    return Type::Error;
                };
                if matches!(element_type, Type::Capability(_)) {
                    self.diagnostics.push(Diagnostic::error(
                        "E0402",
                        "capabilities cannot be array elements",
                        expression.span,
                    ));
                    Type::Error
                } else if let Some(elem) = self.element_id(element_type) {
                    Type::Array {
                        elem,
                        len: expected_len.unwrap_or(elements.len()),
                    }
                } else {
                    self.diagnostics.push(Diagnostic::error(
                        "E2018",
                        "array elements must be sized values",
                        expression.span,
                    ));
                    Type::Error
                }
            }
            HirExpressionKind::Len(base) => {
                self.sequence_element(base, expression.span);
                Type::Usize
            }
            HirExpressionKind::Index { base, index } => {
                let elem = self.sequence_element(base, expression.span);
                self.check_index(index);
                elem.and_then(|elem| elem.resolve(&self.arrays))
                    .unwrap_or(Type::Error)
            }
            HirExpressionKind::Slice { base, start, end } => {
                let elem = self.sequence_element(base, expression.span);
                for bound in [start, end].into_iter().flatten() {
                    self.check_index(bound);
                }
                elem.map_or(Type::Error, |elem| Type::Slice { elem })
            }
            HirExpressionKind::Field { base, field } => {
                let base_ty = self.check_expression(base, None);
                let base_ty = match base_ty {
                    Type::Ref { inner, .. } => Type::from_id(inner),
                    other => other,
                };
                if self.interner.resolve(field) == Some("len") && base_ty.element().is_some() {
                    Type::Usize
                } else if let Type::Struct(struct_id) = base_ty {
                    let found = self
                        .struct_fields
                        .get(struct_id.0 as usize)
                        .and_then(|fields| {
                            fields
                                .iter()
                                .enumerate()
                                .find(|(_, f)| f.0 == field)
                                .map(|(i, f)| (i, f.1))
                        });
                    if let Some((index, ty)) = found {
                        if let Some(slot) = self.field_indices.get_mut(id.0 as usize) {
                            *slot = Some(index);
                        }
                        ty
                    } else {
                        self.diagnostics.push(Diagnostic::error(
                            "E1106",
                            format!(
                                "unknown field `{}`",
                                self.interner.resolve(field).unwrap_or("<invalid>")
                            ),
                            expression.span,
                        ));
                        Type::Error
                    }
                } else {
                    if base_ty != Type::Error {
                        self.diagnostics.push(Diagnostic::error(
                            "E2023",
                            "field access requires a struct",
                            expression.span,
                        ));
                    }
                    Type::Error
                }
            }
            HirExpressionKind::Ref { mutable, expr } => {
                let hint = match (expected, self.hir.expression(expr).map(|e| &e.kind)) {
                    (_, Some(HirExpressionKind::Utf8Bytes(values))) => Some(Type::Array {
                        elem: ElementId::Value(TypeId::U8),
                        len: values.len(),
                    }),
                    (Some(Type::Slice { elem }), Some(HirExpressionKind::ArrayLit(values))) => {
                        Some(Type::Array {
                            elem,
                            len: values.len(),
                        })
                    }
                    _ => None,
                };
                let inner = self.check_expression(expr, hint);
                if !mutable && let Some(elem) = inner.element() {
                    Type::Slice { elem }
                } else {
                    self.check_place(expr, mutable, expression.span);
                    if let Some(inner) = inner.type_id() {
                        Type::Ref { mutable, inner }
                    } else {
                        if inner != Type::Error {
                            self.diagnostics.push(Diagnostic::error(
                                "E2018",
                                "cannot borrow this type",
                                expression.span,
                            ));
                        }
                        Type::Error
                    }
                }
            }
            HirExpressionKind::Deref { expr } => match self.check_expression(expr, None) {
                Type::Ref { inner, .. } => Type::from_id(inner),
                Type::Error => Type::Error,
                _ => {
                    self.diagnostics.push(Diagnostic::error(
                        "E2022",
                        "dereference requires a reference",
                        expression.span,
                    ));
                    Type::Error
                }
            },
            HirExpressionKind::Assign { target, value } => {
                let target_ty = self.check_expression(target, None);
                self.check_place(target, true, self.expr_span(target));
                let value_ty = self.check_expression(value, Some(target_ty));
                self.require_compatible(value_ty, target_ty, expression.span, "assignment");
                if target_ty.is_borrow() {
                    if let Some(HirExpressionKind::Local(local)) =
                        self.hir.expression(target).map(|expr| &expr.kind)
                    {
                        let local = *local;
                        let origin = self.reference_origin(value);
                        let depth = self
                            .local_depths
                            .get(local.0 as usize)
                            .copied()
                            .unwrap_or(0);
                        if origin > depth {
                            self.reference_escape(expression.span);
                        }
                        if let Some(slot) = self.reference_origins.get_mut(local.0 as usize) {
                            *slot = (*slot).max(origin);
                        }
                    }
                }
                Type::Void
            }
        };
        if let Some(slot) = self.expression_types.get_mut(id.0 as usize) {
            *slot = ty;
        }
        ty
    }

    fn sequence_element(&mut self, base: ExprId, span: Span) -> Option<ElementId> {
        let ty = self.check_expression(base, None);
        if ty != Type::Error && ty.element().is_none() {
            self.diagnostics.push(Diagnostic::error(
                "E2026",
                "expected an array or slice",
                span,
            ));
        }
        ty.element()
    }
    fn check_index(&mut self, id: ExprId) {
        let ty = self.check_expression(id, Some(Type::Usize));
        if !matches!(ty, Type::Usize | Type::I32 | Type::Error) {
            self.diagnostics.push(Diagnostic::error(
                "E2026",
                "indices and bounds require usize or i32",
                self.expr_span(id),
            ));
        }
    }

    fn check_binary(
        &mut self,
        operator: BinaryOperator,
        left: ExprId,
        right: ExprId,
        expected: Option<Type>,
        span: Span,
    ) -> Type {
        if matches!(operator, BinaryOperator::And | BinaryOperator::Or) {
            let left_type = self.check_expression(left, Some(Type::Bool));
            let right_type = self.check_expression(right, Some(Type::Bool));
            self.require_compatible(left_type, Type::Bool, span, "logical operator");
            self.require_compatible(right_type, Type::Bool, span, "logical operator");
            return Type::Bool;
        }

        let left_is_int = self.is_integer_expression(left);
        let right_is_int = self.is_integer_expression(right);
        let (left_type, right_type) = if left_is_int && !right_is_int {
            let right_type = self.check_expression(right, None);
            let left_expected = is_integer(right_type).then_some(right_type);
            let left_type = self.check_expression(left, left_expected);
            (left_type, right_type)
        } else {
            let left_expected = expected.filter(|ty| is_integer(*ty));
            let left_type = self.check_expression(left, left_expected);
            let right_expected = is_integer(left_type).then_some(left_type);
            let right_type = self.check_expression(right, right_expected);
            (left_type, right_type)
        };

        if left_type == Type::Error || right_type == Type::Error {
            return Type::Error;
        }
        if left_type != right_type {
            self.type_mismatch(left_type, right_type, span, "binary operator operands");
            return Type::Error;
        }

        match operator {
            BinaryOperator::Add
            | BinaryOperator::Subtract
            | BinaryOperator::Multiply
            | BinaryOperator::Divide
            | BinaryOperator::Remainder
                if is_numeric(left_type) =>
            {
                left_type
            }
            BinaryOperator::Equal | BinaryOperator::NotEqual
                if is_numeric(left_type) || left_type == Type::Bool =>
            {
                Type::Bool
            }
            BinaryOperator::Less
            | BinaryOperator::LessEqual
            | BinaryOperator::Greater
            | BinaryOperator::GreaterEqual
                if is_numeric(left_type) =>
            {
                Type::Bool
            }
            _ => {
                self.diagnostics.push(Diagnostic::error(
                    "E2011",
                    format!(
                        "operator `{}` is not defined for `{left_type}`",
                        operator_name(operator)
                    ),
                    span,
                ));
                Type::Error
            }
        }
    }

    fn variant_info(&self, variant: VariantId) -> Option<(EnumId, Option<Type>)> {
        let definition = self.hir.variant(variant)?;
        let payload = self
            .enum_payloads
            .get(definition.enum_id.0 as usize)?
            .iter()
            .find(|(id, _, _)| *id == variant)
            .and_then(|(_, payload, _)| *payload);
        Some((definition.enum_id, payload))
    }

    fn bind_pattern(&mut self, local: LocalId, ty: Type, origin: usize) {
        let index = local.0 as usize;
        if let Some(slot) = self.local_types.get_mut(index) {
            *slot = ty;
            self.local_depths[index] = self.scope_depth;
            self.reference_origins[index] = origin;
        }
    }

    fn check_match(
        &mut self,
        scrutinee: ExprId,
        arms: &[steel_hir::HirMatchArm],
        expected: Option<Type>,
        span: Span,
    ) -> Type {
        let scrutinee_ty = self.check_expression(scrutinee, None);
        let enum_id = match scrutinee_ty {
            Type::Enum(id) => Some(id),
            _ => None,
        };
        if matches!(scrutinee_ty, Type::Capability(_)) {
            self.diagnostics.push(Diagnostic::error(
                "E0402",
                "capabilities cannot be matched or rebound",
                span,
            ));
        } else if matches!(scrutinee_ty, Type::Void | Type::Function(_)) {
            self.diagnostics
                .push(Diagnostic::error("E2025", "match requires a value", span));
        }
        let mut booleans = HashSet::new();
        let mut integers = HashSet::new();
        let mut covered = HashSet::new();
        let mut has_general = false;
        let mut result = None;
        for arm in arms {
            let pattern_span = arm.pattern.span;
            self.scope_depth += 1;
            if has_general {
                self.diagnostics.push(Diagnostic::error(
                    "E2025",
                    "unreachable pattern after catch-all",
                    pattern_span,
                ));
            }
            match arm.pattern.kind {
                HirPatternKind::Wildcard => has_general = true,
                HirPatternKind::Binding(local) => {
                    has_general = true;
                    self.bind_pattern(local, scrutinee_ty, self.reference_origin(scrutinee));
                }
                HirPatternKind::Integer(value) => {
                    if !is_integer(scrutinee_ty) || !integers.insert(value) {
                        self.diagnostics.push(Diagnostic::error(
                            "E2025",
                            "incompatible or duplicate integer pattern",
                            pattern_span,
                        ));
                    } else {
                        self.integer_type(value, Some(scrutinee_ty), pattern_span);
                    }
                }
                HirPatternKind::Boolean(value) => {
                    if scrutinee_ty != Type::Bool || !booleans.insert(value) {
                        self.diagnostics.push(Diagnostic::error(
                            "E2025",
                            "incompatible or duplicate boolean pattern",
                            pattern_span,
                        ));
                    }
                }
                HirPatternKind::Variant {
                    enum_id: owner,
                    variant_id,
                    binding,
                } => {
                    if Some(owner) != enum_id || !covered.insert(variant_id) {
                        self.diagnostics.push(Diagnostic::error(
                            "E2025",
                            "incompatible or duplicate variant pattern",
                            pattern_span,
                        ));
                    }
                    if let Some(local) = binding {
                        let payload = self
                            .variant_info(variant_id)
                            .and_then(|v| v.1)
                            .unwrap_or(Type::Error);
                        self.bind_pattern(local, payload, 0);
                    }
                }
            }
            let arm_expected = expected.or(result.filter(|ty| *ty != Type::Never));
            let arm_type = self.check_expression(arm.body, arm_expected);
            self.scope_depth -= 1;
            if matches!(arm_type, Type::Capability(_)) {
                self.diagnostics.push(Diagnostic::error(
                    "E0402",
                    "match cannot produce a capability",
                    arm.span,
                ));
            }
            if let Some(previous) = result {
                if previous != Type::Never && arm_type != Type::Never {
                    self.require_compatible(arm_type, previous, arm.span, "match arms");
                } else if previous == Type::Never {
                    result = Some(arm_type);
                }
            } else {
                result = Some(arm_type);
            }
        }
        if let Some(enum_id) = enum_id {
            let all_variants = self
                .hir
                .enum_def(enum_id)
                .map(|definition| definition.variants.clone())
                .unwrap_or_default();
            if !has_general
                && all_variants
                    .iter()
                    .any(|variant| !covered.contains(variant))
            {
                let missing = all_variants
                    .iter()
                    .filter(|variant| !covered.contains(variant))
                    .filter_map(|variant| self.hir.variant(*variant))
                    .map(|variant| {
                        self.interner
                            .resolve(variant.name)
                            .unwrap_or("?")
                            .to_owned()
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                self.diagnostics.push(Diagnostic::error(
                    "E2025",
                    format!("non-exhaustive match; missing variants: {missing}"),
                    span,
                ));
            }
        }
        if enum_id.is_none()
            && !has_general
            && scrutinee_ty != Type::Error
            && !(scrutinee_ty == Type::Bool && booleans.len() == 2)
        {
            self.diagnostics.push(Diagnostic::error(
                "E2025",
                "non-exhaustive match, add a catch-all pattern",
                span,
            ));
        }
        result.unwrap_or(Type::Never)
    }

    fn check_call(&mut self, callee: ExprId, arguments: &[ExprId], span: Span) -> Type {
        let callee_type = self.check_expression(callee, None);
        let Type::Function(definition) = callee_type else {
            for argument in arguments {
                self.check_expression(*argument, None);
            }
            if callee_type != Type::Error {
                self.diagnostics.push(Diagnostic::error(
                    "E2012",
                    format!("value of type `{callee_type}` is not callable"),
                    span,
                ));
            }
            return Type::Error;
        };
        let Some(signature) = self.function_signatures.get(definition.0 as usize).cloned() else {
            return Type::Error;
        };
        if let Some(Some(intrinsic)) = self.intrinsics.get(definition.0 as usize) {
            let required = intrinsic.required_capability();
            if !self.current_capabilities.contains(&required) {
                self.diagnostics.push(Diagnostic::error(
                    "E0401",
                    format!(
                        "{} requires {} in the current function signature",
                        intrinsic.name(),
                        required.name()
                    ),
                    span,
                ));
            }
        }
        if arguments.len() != signature.parameters.len() {
            self.diagnostics.push(Diagnostic::error(
                "E2009",
                format!(
                    "function expects {} argument(s), but {} were provided",
                    signature.parameters.len(),
                    arguments.len()
                ),
                span,
            ));
        }
        for (index, argument) in arguments.iter().enumerate() {
            let expected = signature.parameters.get(index).copied();
            let actual = self.check_expression(*argument, expected);
            if let Some(expected) = expected {
                self.require_compatible(actual, expected, self.expr_span(*argument), "argument");
            }
        }
        signature.result
    }

    fn integer_type(&mut self, value: i64, expected: Option<Type>, span: Span) -> Type {
        if let Some(expected) = expected.filter(|ty| is_integer(*ty)) {
            if integer_fits(value, expected, self.pointer_width) {
                return expected;
            }
            self.diagnostics.push(Diagnostic::error(
                "E2007",
                format!("integer literal is out of range for `{expected}`"),
                span,
            ));
            return Type::Error;
        }
        if i32::try_from(value).is_ok() {
            Type::I32
        } else {
            Type::I64
        }
    }

    fn is_integer_expression(&self, id: ExprId) -> bool {
        self.hir
            .expression(id)
            .is_some_and(|expression| matches!(expression.kind, HirExpressionKind::Integer(_)))
    }

    fn expr_span(&self, id: ExprId) -> Span {
        self.hir
            .expression(id)
            .map_or(Span::default(), |expr| expr.span)
    }

    fn invalid_local(&mut self, local: LocalId, span: Span) {
        self.diagnostics.push(Diagnostic::error(
            "E2000",
            format!("invalid HIR local reference {}", local.0),
            span,
        ));
    }

    fn invalid_unary(&mut self, operator: UnaryOperator, operand: Type, span: Span) {
        let operator = match operator {
            UnaryOperator::Negate => "-",
            UnaryOperator::Not => "!",
        };
        self.diagnostics.push(Diagnostic::error(
            "E2011",
            format!("unary operator `{operator}` is not defined for `{operand}`"),
            span,
        ));
    }

    fn type_mismatch(&mut self, expected: Type, actual: Type, span: Span, context: &str) {
        self.diagnostics.push(Diagnostic::error(
            "E2008",
            format!("{context} have type `{actual}`, expected `{expected}`"),
            span,
        ));
    }

    fn require_compatible(&mut self, actual: Type, expected: Type, span: Span, context: &str) {
        if actual != Type::Error
            && actual != Type::Never
            && expected != Type::Error
            && actual != expected
        {
            self.type_mismatch(expected, actual, span, context);
        }
    }
}

fn integer_fits(value: i64, ty: Type, pointer_width: PointerWidth) -> bool {
    match ty {
        Type::I32 => i32::try_from(value).is_ok(),
        Type::I64 => true,
        Type::U8 => (0..=u8::MAX as i64).contains(&value),
        Type::Usize => (0..=pointer_width.usize_max()).contains(&value),
        _ => false,
    }
}

fn is_integer(ty: Type) -> bool {
    matches!(ty, Type::I32 | Type::I64 | Type::U8 | Type::Usize)
}

fn is_numeric(ty: Type) -> bool {
    is_integer(ty) || ty == Type::F64
}

fn is_signed_or_float(ty: Type) -> bool {
    matches!(ty, Type::I32 | Type::I64 | Type::F64)
}

fn operator_name(operator: BinaryOperator) -> &'static str {
    match operator {
        BinaryOperator::Add => "+",
        BinaryOperator::Subtract => "-",
        BinaryOperator::Multiply => "*",
        BinaryOperator::Divide => "/",
        BinaryOperator::Remainder => "%",
        BinaryOperator::Equal => "==",
        BinaryOperator::NotEqual => "!=",
        BinaryOperator::Less => "<",
        BinaryOperator::LessEqual => "<=",
        BinaryOperator::Greater => ">",
        BinaryOperator::GreaterEqual => ">=",
        BinaryOperator::And => "&&",
        BinaryOperator::Or => "||",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use steel_hir::lower;
    use steel_span::{FileId, Interner};

    fn checked(source: &str) -> Result<TypedHir, Vec<Diagnostic>> {
        let mut interner = Interner::new();
        let ast = steel_parser::parse_source(source, FileId(0), &mut interner).unwrap();
        let hir = lower(&ast, &interner)?;
        check(hir, &interner)
    }

    #[test]
    fn infers_locals_checks_nested_calls_and_arithmetic() {
        let typed = checked(
            "fn add(a: i32, b: i32) -> i32 { a + b } fn main() -> i32 { let x = add(20, 22); add(x, add(1, 1)) }",
        )
        .unwrap();
        assert_eq!(typed.function_signatures.len(), 2);
        assert!(typed.local_types.iter().all(|ty| *ty != Type::Error));
        assert!(typed.expression_types.iter().any(|ty| *ty == Type::I32));
    }

    #[test]
    fn rejects_incompatible_return_and_operator_operands() {
        let errors = checked("fn main() -> i32 { true + 1 }").unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.code == "E2011" || error.code == "E2008")
        );
    }

    #[test]
    fn requires_non_void_return_on_all_current_paths() {
        let errors = checked("fn main() -> i32 { let x = 1; }").unwrap_err();
        assert!(errors.iter().any(|error| error.code == "E2010"));
    }

    #[test]
    fn checks_call_arity_and_return_type() {
        let errors = checked("fn id(x: i32) -> i32 { x } fn main() -> bool { id() }").unwrap_err();
        assert!(errors.iter().any(|error| error.code == "E2009"));
        assert!(errors.iter().any(|error| error.code == "E2008"));
    }

    #[test]
    fn reports_loop_control_outside_a_loop() {
        let errors = checked("fn main() { break; }").unwrap_err();
        assert!(errors.iter().any(|error| error.code == "E2014"));
    }

    #[test]
    fn accepts_all_supported_primitive_signatures_and_operations() {
        let source = "fn a(x: i64) -> i64 { x - 1 } fn b(x: u8) -> u8 { x + 1 } fn c(x: usize) -> usize { x * 2 } fn d(x: f64, y: f64) -> f64 { x / y } fn e(x: bool) -> bool { !x } fn z() -> void { return; }";
        let typed = checked(source).unwrap();
        assert_eq!(typed.function_signatures.len(), 6);
        assert_eq!(typed.function_signatures[0].result, Type::I64);
        assert_eq!(typed.function_signatures[1].result, Type::U8);
        assert_eq!(typed.function_signatures[2].result, Type::Usize);
        assert_eq!(typed.function_signatures[3].result, Type::F64);
        assert_eq!(typed.function_signatures[4].result, Type::Bool);
        assert_eq!(typed.function_signatures[5].result, Type::Void);
    }

    #[test]
    fn rejects_integer_literals_outside_their_annotated_type() {
        let errors = checked("fn main() -> u8 { let x: u8 = 256; x }").unwrap_err();
        assert!(errors.iter().any(|error| error.code == "E2007"));
    }

    #[test]
    fn checks_usize_literals_against_target_pointer_width() {
        let source = "fn main() -> usize { 4294967296 }";
        let mut interner = Interner::new();
        let ast = steel_parser::parse_source(source, FileId(0), &mut interner).unwrap();
        let hir = lower(&ast, &interner).unwrap();
        let errors = check_with_pointer_width(hir, &interner, PointerWidth::Bits32).unwrap_err();
        assert!(errors.iter().any(|error| error.code == "E2007"));
    }
}
