//! Typed control-flow MIR, SSA-like values, verification, printing, and optimization.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use steel_ast::{BinaryOperator, UnaryOperator};
use steel_hir::{
    DefId, ExprId, HirBlock, HirExpressionKind, HirFunction, HirProgram, HirStatementKind,
    Intrinsic, LocalId,
};
use steel_span::{Diagnostic, Interner, Span};
use steel_types::{PointerWidth, StructLayout, Type, TypedHir};

mod aggregates;
mod bounds;
mod inline;
pub use inline::inline_small_calls;
mod promote;
mod reductions;
pub mod shadow_stack;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ValueId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BlockId(pub u32);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Constant {
    Integer(i64),
    Boolean(bool),
    FloatBits(u64),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Instruction {
    StackSlot {
        dst: ValueId,
        ty: Type,
        size: u32,
        align: u32,
        span: Span,
    },
    /// Low bits of a usize repetition count in the accumulator's integer width.
    CountCast {
        dst: ValueId,
        count: ValueId,
        span: Span,
    },
    IndexCast {
        dst: ValueId,
        index: ValueId,
        span: Span,
    },
    SliceLen {
        dst: ValueId,
        base: ValueId,
        span: Span,
    },
    IndexAddr {
        dst: ValueId,
        base: ValueId,
        index: ValueId,
        elem_size: u32,
        ty: Type,
        span: Span,
    },
    SliceInit {
        ptr: ValueId,
        base: ValueId,
        start: ValueId,
        end: ValueId,
        elem_size: u32,
        span: Span,
    },
    FieldAddr {
        dst: ValueId,
        base: ValueId,
        offset: u32,
        ty: Type,
        span: Span,
    },
    AddressOf {
        dst: ValueId,
        ptr: ValueId,
        span: Span,
    },
    Load {
        dst: ValueId,
        ptr: ValueId,
        span: Span,
    },
    Store {
        ptr: ValueId,
        value: ValueId,
        span: Span,
    },
    Constant {
        dst: ValueId,
        value: Constant,
        span: Span,
    },
    Assign {
        dst: ValueId,
        source: ValueId,
        span: Span,
    },
    BinaryOp {
        dst: ValueId,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
        span: Span,
    },
    UnaryOp {
        dst: ValueId,
        operator: UnaryOperator,
        operand: ValueId,
        span: Span,
    },
    Call {
        dst: Option<ValueId>,
        callee: DefId,
        arguments: Vec<ValueId>,
        span: Span,
    },
}

impl Instruction {
    pub fn result(&self) -> Option<ValueId> {
        match self {
            Self::StackSlot { dst, .. }
            | Self::CountCast { dst, .. }
            | Self::IndexCast { dst, .. }
            | Self::SliceLen { dst, .. }
            | Self::IndexAddr { dst, .. }
            | Self::FieldAddr { dst, .. }
            | Self::AddressOf { dst, .. }
            | Self::Load { dst, .. } => Some(*dst),
            Self::Store { .. } | Self::SliceInit { .. } => None,
            Self::Constant { dst, .. }
            | Self::Assign { dst, .. }
            | Self::BinaryOp { dst, .. }
            | Self::UnaryOp { dst, .. } => Some(*dst),
            Self::Call { dst, .. } => *dst,
        }
    }

    fn span(&self) -> Span {
        match self {
            Self::StackSlot { span, .. }
            | Self::CountCast { span, .. }
            | Self::IndexCast { span, .. }
            | Self::SliceLen { span, .. }
            | Self::IndexAddr { span, .. }
            | Self::FieldAddr { span, .. }
            | Self::AddressOf { span, .. }
            | Self::Load { span, .. }
            | Self::SliceInit { span, .. }
            | Self::Store { span, .. } => *span,
            Self::Constant { span, .. }
            | Self::Assign { span, .. }
            | Self::BinaryOp { span, .. }
            | Self::UnaryOp { span, .. }
            | Self::Call { span, .. } => *span,
        }
    }

    fn uses(&self) -> Vec<ValueId> {
        match self {
            Self::StackSlot { .. } => Vec::new(),
            Self::CountCast { count, .. } => vec![*count],
            Self::IndexCast { index, .. } => vec![*index],
            Self::IndexAddr { base, index, .. } => vec![*base, *index],
            Self::SliceInit {
                ptr,
                base,
                start,
                end,
                ..
            } => vec![*ptr, *base, *start, *end],
            Self::SliceLen { base, .. } | Self::FieldAddr { base, .. } => vec![*base],
            Self::AddressOf { ptr, .. } | Self::Load { ptr, .. } => vec![*ptr],
            Self::Store { ptr, value, .. } => vec![*ptr, *value],
            Self::Constant { .. } => Vec::new(),
            Self::Assign { source, .. } => vec![*source],
            Self::BinaryOp { left, right, .. } => vec![*left, *right],
            Self::UnaryOp { operand, .. } => vec![*operand],
            Self::Call { arguments, .. } => arguments.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Terminator {
    Return(Option<ValueId>),
    Goto {
        target: BlockId,
        arguments: Vec<ValueId>,
    },
    Branch {
        condition: ValueId,
        then_block: BlockId,
        then_arguments: Vec<ValueId>,
        else_block: BlockId,
        else_arguments: Vec<ValueId>,
    },
    Unreachable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BasicBlock {
    pub id: BlockId,
    /// Values supplied at the block entrance; parameters in the entry block are ABI parameters.
    pub parameters: Vec<ValueId>,
    pub instructions: Vec<Instruction>,
    pub terminator: Terminator,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MirFunction {
    pub def_id: DefId,
    pub name: steel_span::Symbol,
    pub parameters: Vec<ValueId>,
    pub return_type: Type,
    /// Parallel to `ValueId`; each SSA definition has one type.
    pub values: Vec<Type>,
    pub blocks: Vec<BasicBlock>,
    pub entry: BlockId,
    pub span: Span,
    pub intrinsic: Option<Intrinsic>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MirProgram {
    pub functions: Vec<MirFunction>,
    pub layouts: Vec<StructLayout>,
    pub enum_layouts: Vec<steel_types::EnumLayout>,
    pub arrays: Vec<Type>,
    pub pointer_width: PointerWidth,
}

impl MirProgram {
    pub fn function(&self, id: DefId) -> Option<&MirFunction> {
        self.functions.get(id.0 as usize)
    }

    pub fn function_mut(&mut self, id: DefId) -> Option<&mut MirFunction> {
        self.functions.get_mut(id.0 as usize)
    }
}

/// Lowers typed HIR into a control-flow graph for each function.
pub fn lower(typed: &TypedHir) -> Result<MirProgram, Vec<Diagnostic>> {
    let mut diagnostics = Vec::new();
    let functions: Vec<_> = typed.hir.functions().cloned().collect();
    let mut lowered = Vec::with_capacity(functions.len());
    for function in functions {
        match FunctionLowerer::new(typed, &function).lower() {
            Ok(function) => lowered.push(function),
            Err(mut errors) => diagnostics.append(&mut errors),
        }
    }
    for intrinsic in &typed.hir.intrinsics {
        let Some(signature) = typed.function_type(intrinsic.def_id) else {
            diagnostics.push(Diagnostic::error(
                "E3002",
                "intrinsic has no type signature",
                intrinsic.span,
            ));
            continue;
        };
        let parameters: Vec<_> = (0..signature.parameters.len())
            .map(|index| ValueId(index as u32))
            .collect();
        let mut values = signature.parameters.clone();
        let mut instructions = Vec::new();
        let result = if signature.result == Type::Void {
            None
        } else {
            let dst = ValueId(values.len() as u32);
            values.push(signature.result);
            instructions.push(Instruction::Constant {
                dst,
                value: Constant::Integer(0),
                span: intrinsic.span,
            });
            Some(dst)
        };
        lowered.push(MirFunction {
            def_id: intrinsic.def_id,
            name: intrinsic.name,
            parameters: parameters.clone(),
            return_type: signature.result,
            values,
            blocks: vec![BasicBlock {
                id: BlockId(0),
                parameters,
                instructions,
                terminator: Terminator::Return(result),
            }],
            entry: BlockId(0),
            span: intrinsic.span,
            intrinsic: Some(intrinsic.kind),
        });
    }
    let program = MirProgram {
        functions: lowered,
        layouts: typed.layouts.clone(),
        enum_layouts: typed.enum_layouts.clone(),
        arrays: typed.arrays.clone(),
        pointer_width: typed.pointer_width,
    };
    if diagnostics.is_empty() {
        if let Err(mut verification_errors) = verify(&program) {
            diagnostics.append(&mut verification_errors);
        }
    }
    if diagnostics.is_empty() {
        Ok(program)
    } else {
        Err(diagnostics)
    }
}

#[derive(Clone, Copy)]
enum LocalStorage {
    Value(ValueId),
    Place(ValueId),
}

#[derive(Clone, Copy)]
struct LoopTargets {
    header: BlockId,
    exit: BlockId,
    result: bool,
    has_break: bool,
}

struct FunctionLowerer<'a> {
    typed: &'a TypedHir,
    hir: &'a HirProgram,
    function: &'a HirFunction,
    mir: MirFunction,
    locals: Vec<Option<LocalStorage>>,
    borrowed: std::collections::HashSet<LocalId>,
    loops: Vec<LoopTargets>,
    current: BlockId,
    live: bool,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> FunctionLowerer<'a> {
    fn new(typed: &'a TypedHir, function: &'a HirFunction) -> Self {
        fn root(hir: &HirProgram, id: ExprId) -> Option<LocalId> {
            match &hir.expression(id)?.kind {
                HirExpressionKind::Local(local) => Some(*local),
                HirExpressionKind::Index { base, .. } | HirExpressionKind::Field { base, .. } => {
                    root(hir, *base)
                }
                _ => None,
            }
        }
        let borrowed = typed
            .hir
            .expressions
            .iter()
            .filter_map(|expr| match expr.kind {
                HirExpressionKind::Ref { expr, .. } => root(&typed.hir, expr),
                _ => None,
            })
            .collect();
        Self {
            typed,
            hir: &typed.hir,
            function,
            mir: MirFunction {
                def_id: function.def_id,
                name: function.name,
                parameters: Vec::new(),
                return_type: typed
                    .function_type(function.def_id)
                    .map_or(Type::Error, |s| s.result),
                values: Vec::new(),
                blocks: vec![BasicBlock {
                    id: BlockId(0),
                    parameters: Vec::new(),
                    instructions: Vec::new(),
                    terminator: Terminator::Unreachable,
                }],
                entry: BlockId(0),
                span: function.span,
                intrinsic: None,
            },
            locals: vec![None; typed.hir.locals.len()],
            borrowed,
            loops: Vec::new(),
            current: BlockId(0),
            live: true,
            diagnostics: Vec::new(),
        }
    }

    fn lower(mut self) -> Result<MirFunction, Vec<Diagnostic>> {
        for local in &self.function.parameters {
            let ty = self.typed.local_type(*local).unwrap_or(Type::Error);
            let value = self.new_value(ty);
            self.mir.parameters.push(value);
            if let Some(entry) = self.mir.blocks.first_mut() {
                entry.parameters.push(value);
            }
            self.bind(*local, value, ty, self.function.span, false);
        }
        let block = HirBlock {
            statements: self.function.body.clone(),
            tail: self.function.tail,
            span: self.function.span,
        };
        let result = self.lower_block(&block);
        if self.live {
            self.terminate(Terminator::Return(result));
        }
        if self.diagnostics.is_empty() {
            Ok(self.mir)
        } else {
            Err(self.diagnostics)
        }
    }

    fn lower_block(&mut self, block: &HirBlock) -> Option<ValueId> {
        for id in &block.statements {
            if !self.live {
                return None;
            }
            let Some(statement) = self.hir.statement(*id).cloned() else {
                self.error("E3002", "invalid HIR statement", block.span);
                continue;
            };
            match statement.kind {
                HirStatementKind::Let { local, value } => {
                    let source = self.lower_expression(value);
                    if let Some(source) = source {
                        let ty = self.typed.local_type(local).unwrap_or(Type::Error);
                        self.bind(local, source, ty, statement.span, true);
                    }
                }
                HirStatementKind::Expression(expr) => {
                    self.lower_expression(expr);
                }
                HirStatementKind::Return(expr) => {
                    let result = expr.and_then(|id| self.lower_expression(id));
                    if self.live {
                        self.terminate(Terminator::Return(result));
                    }
                }
                HirStatementKind::Break(expr) => {
                    let value = expr.and_then(|id| self.lower_expression(id));
                    if let Some(target) = self.loops.last_mut() {
                        target.has_break = true;
                        let target = *target;
                        let arguments = if target.result {
                            value.into_iter().collect()
                        } else {
                            Vec::new()
                        };
                        self.terminate(Terminator::Goto {
                            target: target.exit,
                            arguments,
                        });
                    } else {
                        self.error("E3004", "break has no loop target", statement.span);
                    }
                }
                HirStatementKind::Continue => {
                    if let Some(target) = self.loops.last() {
                        self.terminate(Terminator::Goto {
                            target: target.header,
                            arguments: Vec::new(),
                        });
                    } else {
                        self.error("E3004", "continue has no loop target", statement.span);
                    }
                }
            }
        }
        if self.live {
            block.tail.and_then(|id| self.lower_expression(id))
        } else {
            None
        }
    }

    fn bind(&mut self, local: LocalId, value: ValueId, ty: Type, span: Span, assign: bool) {
        let needs_slot = ty.is_aggregate()
            || self.borrowed.contains(&local)
            || self.hir.local(local).is_some_and(|local| local.mutable);
        let storage = if needs_slot {
            let Some(ptr) = self.stack_slot(ty, span) else {
                return;
            };
            self.emit(Instruction::Store { ptr, value, span });
            LocalStorage::Place(ptr)
        } else if assign {
            let dst = self.new_value(ty);
            self.emit(Instruction::Assign {
                dst,
                source: value,
                span,
            });
            LocalStorage::Value(dst)
        } else {
            LocalStorage::Value(value)
        };
        if let Some(slot) = self.locals.get_mut(local.0 as usize) {
            *slot = Some(storage);
        } else {
            self.error("E3002", "invalid local", span);
        }
    }

    fn lower_expression(&mut self, id: ExprId) -> Option<ValueId> {
        if !self.live {
            return None;
        }
        let Some(expression) = self.hir.expression(id).cloned() else {
            self.error("E3002", "invalid HIR expression", self.function.span);
            return None;
        };
        let ty = self.typed.expression_type(id).unwrap_or(Type::Error);
        let span = expression.span;
        match expression.kind {
            HirExpressionKind::Integer(value) => {
                let dst = self.new_value(ty);
                self.emit(Instruction::Constant {
                    dst,
                    value: Constant::Integer(value),
                    span,
                });
                Some(dst)
            }
            HirExpressionKind::Boolean(value) => {
                let dst = self.new_value(ty);
                self.emit(Instruction::Constant {
                    dst,
                    value: Constant::Boolean(value),
                    span,
                });
                Some(dst)
            }
            HirExpressionKind::Local(local) => {
                match self.locals.get(local.0 as usize).copied().flatten() {
                    Some(LocalStorage::Value(value)) => Some(value),
                    Some(LocalStorage::Place(ptr)) => self.load(ptr, ty, span),
                    None => {
                        self.error("E3002", "local has no storage", span);
                        None
                    }
                }
            }
            HirExpressionKind::Function(_) => {
                self.error("E3005", "function values are unsupported", span);
                None
            }
            HirExpressionKind::Unary { operator, operand } => {
                let operand = self.lower_expression(operand)?;
                let dst = self.new_value(ty);
                self.emit(Instruction::UnaryOp {
                    dst,
                    operator,
                    operand,
                    span,
                });
                Some(dst)
            }
            HirExpressionKind::Binary {
                operator,
                left,
                right,
            } if matches!(operator, BinaryOperator::And | BinaryOperator::Or) => {
                self.lower_short_circuit(operator, left, right, span)
            }
            HirExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                let left = self.lower_expression(left)?;
                let right = self.lower_expression(right)?;
                let dst = self.new_value(ty);
                self.emit(Instruction::BinaryOp {
                    dst,
                    operator,
                    left,
                    right,
                    span,
                });
                Some(dst)
            }
            HirExpressionKind::Call { callee, arguments } => {
                let Some(HirExpressionKind::Function(callee)) =
                    self.hir.expression(callee).map(|e| &e.kind)
                else {
                    self.error("E3005", "only direct calls are supported", span);
                    return None;
                };
                let callee = *callee;
                let mut args = Vec::new();
                for arg in arguments {
                    let arg_ty = self.typed.expression_type(arg).unwrap_or(Type::Error);
                    let value = self.lower_expression(arg)?;
                    let value = if arg_ty.is_aggregate() {
                        self.copy_value(value, arg_ty, span)?
                    } else {
                        value
                    };
                    args.push(value);
                }
                let dst = (ty != Type::Void).then(|| self.new_value(ty));
                self.emit(Instruction::Call {
                    dst,
                    callee,
                    arguments: args,
                    span,
                });
                dst
            }
            HirExpressionKind::Block(block) => self.lower_block(&block),
            HirExpressionKind::If {
                cond,
                then_block,
                else_block,
            } => {
                let cond = self.lower_expression(cond)?;
                let then_id = self.add_block(Vec::new());
                let else_id = self.add_block(Vec::new());
                let result = self.result_parameter(ty);
                let merge = self.add_block(result.into_iter().collect());
                self.terminate(Terminator::Branch {
                    condition: cond,
                    then_block: then_id,
                    then_arguments: Vec::new(),
                    else_block: else_id,
                    else_arguments: Vec::new(),
                });
                self.switch_to(then_id);
                let then_value = self.lower_block(&then_block);
                let then_live = self.live;
                if self.live {
                    self.jump_result(merge, result.is_some(), then_value, span);
                }
                self.switch_to(else_id);
                let else_value = else_block
                    .as_ref()
                    .and_then(|block| self.lower_block(block));
                let else_live = self.live;
                if self.live {
                    self.jump_result(merge, result.is_some(), else_value, span);
                }
                self.switch_to(merge);
                self.live = then_live || else_live;
                if self.live { result } else { None }
            }
            HirExpressionKind::While { cond, body } => {
                self.lower_loop(Some(cond), &body, Type::Void, span);
                None
            }
            HirExpressionKind::Loop { body } => self.lower_loop(None, &body, ty, span),
            HirExpressionKind::EnumInit { variant, payload } => {
                self.enum_init(variant, payload, ty, span)
            }
            HirExpressionKind::Match { scrutinee, arms } => {
                self.lower_match(scrutinee, &arms, ty, span)
            }
            HirExpressionKind::ArrayLit(elements) | HirExpressionKind::Utf8Bytes(elements) => {
                self.array_init(&elements, ty, span)
            }
            HirExpressionKind::Index { base, index } => {
                let ptr = self.index_addr(base, index, span)?;
                self.load(ptr, ty, span)
            }
            HirExpressionKind::Len(base) => self.length(base, span),
            HirExpressionKind::Field { base, .. }
                if self.typed.expression_type(base)?.element().is_some() =>
            {
                self.length(base, span)
            }
            HirExpressionKind::Slice { base, start, end } => self.slice(base, start, end, ty, span),
            HirExpressionKind::Ref { expr, .. } if matches!(ty, Type::Slice { .. }) => {
                if self.typed.expression_type(expr)? == ty {
                    self.lower_expression(expr)
                } else {
                    self.slice(expr, None, None, ty, span)
                }
            }
            HirExpressionKind::StructInit { definition, fields } => {
                let ptr = self.stack_slot(Type::Struct(definition), span)?;
                let layout = self.typed.layouts.get(definition.0 as usize)?.clone();
                for (index, value) in fields {
                    let field = layout.fields.get(index)?;
                    let address = self.field_addr(ptr, field.offset, field.ty, span);
                    let value = self.lower_expression(value)?;
                    self.emit(Instruction::Store {
                        ptr: address,
                        value,
                        span,
                    });
                }
                self.load(ptr, ty, span)
            }
            HirExpressionKind::Field { base, .. } => {
                let ptr = self.field_address(id, base, span)?;
                self.load(ptr, ty, span)
            }
            HirExpressionKind::Ref { expr, .. } => {
                let ptr = self.lower_place(expr)?;
                let dst = self.new_value(ty);
                self.emit(Instruction::AddressOf { dst, ptr, span });
                Some(dst)
            }
            HirExpressionKind::Deref { expr } => {
                let ptr = self.lower_expression(expr)?;
                self.load(ptr, ty, span)
            }
            HirExpressionKind::Assign { target, value } => {
                let ptr = self.lower_place(target)?;
                let value = self.lower_expression(value)?;
                self.emit(Instruction::Store { ptr, value, span });
                None
            }
        }
    }

    fn lower_place(&mut self, id: ExprId) -> Option<ValueId> {
        let expression = self.hir.expression(id)?.clone();
        match expression.kind {
            HirExpressionKind::Local(local) => {
                match self.locals.get(local.0 as usize).copied().flatten() {
                    Some(LocalStorage::Place(ptr)) => Some(ptr),
                    _ => {
                        self.error("E3006", "local has no address", expression.span);
                        None
                    }
                }
            }
            HirExpressionKind::Index { base, index } => {
                self.index_addr(base, index, expression.span)
            }
            HirExpressionKind::Field { base, .. } => self.field_address(id, base, expression.span),
            HirExpressionKind::Deref { expr } => self.lower_expression(expr),
            _ => {
                self.error("E3006", "expression is not a place", expression.span);
                None
            }
        }
    }

    fn field_address(&mut self, id: ExprId, base: ExprId, span: Span) -> Option<ValueId> {
        let base_ty = self.typed.expression_type(base)?;
        let struct_id = match base_ty {
            Type::Struct(id) => id,
            Type::Ref {
                inner: steel_types::TypeId::Struct(id),
                ..
            } => id,
            _ => {
                self.error("E3006", "field base is not a struct", span);
                return None;
            }
        };
        let index = self
            .typed
            .field_indices
            .get(id.0 as usize)
            .copied()
            .flatten()?;
        let field = self
            .typed
            .layouts
            .get(struct_id.0 as usize)?
            .fields
            .get(index)?
            .clone();
        let base = if matches!(base_ty, Type::Ref { .. }) {
            self.lower_expression(base)?
        } else if matches!(
            self.hir.expression(base).map(|e| &e.kind),
            Some(
                HirExpressionKind::Local(_)
                    | HirExpressionKind::Index { .. }
                    | HirExpressionKind::Field { .. }
                    | HirExpressionKind::Deref { .. }
            )
        ) {
            self.lower_place(base)?
        } else {
            self.lower_expression(base)?
        };
        Some(self.field_addr(base, field.offset, field.ty, span))
    }

    fn lower_loop(
        &mut self,
        cond: Option<ExprId>,
        body: &HirBlock,
        ty: Type,
        _span: Span,
    ) -> Option<ValueId> {
        let header = self.add_block(Vec::new());
        let body_id = self.add_block(Vec::new());
        let result = self.result_parameter(ty);
        let exit = self.add_block(result.into_iter().collect());
        self.terminate(Terminator::Goto {
            target: header,
            arguments: Vec::new(),
        });
        self.switch_to(header);
        if let Some(cond) = cond {
            let condition = self.lower_expression(cond)?;
            self.terminate(Terminator::Branch {
                condition,
                then_block: body_id,
                then_arguments: Vec::new(),
                else_block: exit,
                else_arguments: Vec::new(),
            });
        } else {
            self.terminate(Terminator::Goto {
                target: body_id,
                arguments: Vec::new(),
            });
        }
        self.loops.push(LoopTargets {
            header,
            exit,
            result: result.is_some(),
            has_break: false,
        });
        self.switch_to(body_id);
        self.lower_block(body);
        if self.live {
            self.terminate(Terminator::Goto {
                target: header,
                arguments: Vec::new(),
            });
        }
        let targets = self.loops.pop();
        self.switch_to(exit);
        self.live = cond.is_some() || targets.is_some_and(|target| target.has_break);
        if self.live { result } else { None }
    }

    fn lower_short_circuit(
        &mut self,
        operator: BinaryOperator,
        left: ExprId,
        right: ExprId,
        span: Span,
    ) -> Option<ValueId> {
        let condition = self.lower_expression(left)?;
        let right_block = self.add_block(Vec::new());
        let result = self.new_value(Type::Bool);
        let merge = self.add_block(vec![result]);
        let short = self.new_value(Type::Bool);
        self.emit(Instruction::Constant {
            dst: short,
            value: Constant::Boolean(operator == BinaryOperator::Or),
            span,
        });
        let (then_block, then_arguments, else_block, else_arguments) =
            if operator == BinaryOperator::And {
                (right_block, Vec::new(), merge, vec![short])
            } else {
                (merge, vec![short], right_block, Vec::new())
            };
        self.terminate(Terminator::Branch {
            condition,
            then_block,
            then_arguments,
            else_block,
            else_arguments,
        });
        self.switch_to(right_block);
        let value = self.lower_expression(right);
        if self.live {
            self.jump_result(merge, true, value, span);
        }
        self.switch_to(merge);
        Some(result)
    }

    fn result_parameter(&mut self, ty: Type) -> Option<ValueId> {
        (!matches!(ty, Type::Void | Type::Never | Type::Error)).then(|| self.new_value(ty))
    }
    fn jump_result(
        &mut self,
        target: BlockId,
        needs_value: bool,
        value: Option<ValueId>,
        span: Span,
    ) {
        if needs_value && value.is_none() {
            self.error("E3003", "missing branch result", span);
        }
        self.terminate(Terminator::Goto {
            target,
            arguments: if needs_value {
                value.into_iter().collect()
            } else {
                Vec::new()
            },
        });
    }
    fn stack_slot(&mut self, ty: Type, span: Span) -> Option<ValueId> {
        let Some((size, align)) = self.layout(ty) else {
            self.error("E3006", "type has no stack layout", span);
            return None;
        };
        let dst = self.new_value(Type::Address);
        self.emit(Instruction::StackSlot {
            dst,
            ty,
            size,
            align,
            span,
        });
        Some(dst)
    }
    fn field_addr(&mut self, base: ValueId, offset: u32, ty: Type, span: Span) -> ValueId {
        let dst = self.new_value(Type::Address);
        self.emit(Instruction::FieldAddr {
            dst,
            base,
            offset,
            ty,
            span,
        });
        dst
    }
    fn load(&mut self, ptr: ValueId, ty: Type, span: Span) -> Option<ValueId> {
        let dst = self.new_value(ty);
        self.emit(Instruction::Load { dst, ptr, span });
        Some(dst)
    }
    fn copy_value(&mut self, value: ValueId, ty: Type, span: Span) -> Option<ValueId> {
        let ptr = self.stack_slot(ty, span)?;
        self.emit(Instruction::Store { ptr, value, span });
        self.load(ptr, ty, span)
    }
    fn new_value(&mut self, ty: Type) -> ValueId {
        let id = ValueId(self.mir.values.len() as u32);
        self.mir.values.push(ty);
        id
    }
    fn add_block(&mut self, parameters: Vec<ValueId>) -> BlockId {
        let id = BlockId(self.mir.blocks.len() as u32);
        self.mir.blocks.push(BasicBlock {
            id,
            parameters,
            instructions: Vec::new(),
            terminator: Terminator::Unreachable,
        });
        id
    }
    fn switch_to(&mut self, block: BlockId) {
        self.current = block;
        self.live = true;
    }
    fn emit(&mut self, instruction: Instruction) {
        if let Some(block) = self.mir.blocks.get_mut(self.current.0 as usize) {
            block.instructions.push(instruction);
        }
    }
    fn terminate(&mut self, terminator: Terminator) {
        if let Some(block) = self.mir.blocks.get_mut(self.current.0 as usize) {
            block.terminator = terminator;
        }
        self.live = false;
    }
    fn error(&mut self, code: &str, message: &str, span: Span) {
        self.diagnostics
            .push(Diagnostic::error(code, message, span));
    }
}

/// Checks IDs, SSA definition uniqueness/use order, branch targets, and return types.
pub fn verify(program: &MirProgram) -> Result<(), Vec<Diagnostic>> {
    let mut diagnostics = Vec::new();
    verify_layouts(program, &mut diagnostics);
    let mut definitions = HashMap::new();
    for function in &program.functions {
        if definitions.insert(function.def_id, function).is_some() {
            diagnostics.push(Diagnostic::error(
                "E3117",
                format!(
                    "MIR definition {} appears more than once",
                    function.def_id.0
                ),
                function.span,
            ));
        }
        if let Some(intrinsic) = function.intrinsic {
            let valid = match intrinsic {
                Intrinsic::WasiWriteByte => {
                    function.return_type == Type::I32
                        && function.parameters.len() == 2
                        && function
                            .parameters
                            .first()
                            .and_then(|id| function.values.get(id.0 as usize))
                            == Some(&Type::Capability(steel_hir::CapabilityKind::FsWrite))
                        && function
                            .parameters
                            .get(1)
                            .and_then(|id| function.values.get(id.0 as usize))
                            == Some(&Type::U8)
                }
                Intrinsic::WasiClockNow => {
                    function.return_type == Type::I64
                        && function.parameters.len() == 1
                        && function
                            .parameters
                            .first()
                            .and_then(|id| function.values.get(id.0 as usize))
                            == Some(&Type::Capability(steel_hir::CapabilityKind::Clock))
                }
            };
            if !valid {
                diagnostics.push(Diagnostic::error(
                    "E3127",
                    "invalid MIR intrinsic signature",
                    function.span,
                ));
            }
        }
    }
    for function in &program.functions {
        verify_function(function, program, &definitions, &mut diagnostics);
    }
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(diagnostics)
    }
}

fn verify_layouts(program: &MirProgram, diagnostics: &mut Vec<Diagnostic>) {
    let span = program
        .functions
        .first()
        .map_or(Span::default(), |function| function.span);
    let members: Vec<Vec<Type>> = program
        .layouts
        .iter()
        .map(|s| s.fields.iter().map(|f| f.ty).collect())
        .chain(
            program
                .enum_layouts
                .iter()
                .map(|e| e.variants.iter().filter_map(|v| v.payload).collect()),
        )
        .collect();
    if steel_types::layout_order(program.layouts.len(), &members, &program.arrays).is_err() {
        diagnostics.push(Diagnostic::error(
            "E3124",
            "recursive or invalid aggregate layout",
            span,
        ));
    }
    for (index, layout) in program.enum_layouts.iter().enumerate() {
        let computed = steel_types::enum_layout(layout.variants.iter().map(|v| v.payload), |ty| {
            type_layout(ty, program)
        });
        if layout.variants.is_empty() || computed.as_ref() != Some(layout) {
            diagnostics.push(Diagnostic::error(
                "E3124",
                format!("invalid layout for enum#{index}"),
                span,
            ));
        }
    }
    for (index, layout) in program.layouts.iter().enumerate() {
        let mut end = 0_u32;
        let mut alignment = 1_u32;
        let mut valid = true;
        for field in &layout.fields {
            let field_layout = if field.ty.is_owned_data() {
                type_layout(field.ty, program)
            } else {
                None
            };
            let Some((size, align)) =
                field_layout.filter(|(_, align)| align.is_power_of_two() && *align <= 8)
            else {
                valid = false;
                continue;
            };
            alignment = alignment.max(align);
            let offset = end.checked_add(align - 1).map(|n| n & !(align - 1));
            if offset != Some(field.offset) {
                valid = false;
            }
            match offset.and_then(|offset| offset.checked_add(size)) {
                Some(next) => end = next,
                None => valid = false,
            }
        }
        let size = end.checked_add(alignment - 1).map(|n| n & !(alignment - 1));
        if !valid || layout.align != alignment || size != Some(layout.size) {
            diagnostics.push(Diagnostic::error(
                "E3124",
                format!("invalid layout for struct#{index}"),
                span,
            ));
        }
    }
}

fn verify_function(
    function: &MirFunction,
    program: &MirProgram,
    function_definitions: &HashMap<DefId, &MirFunction>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(entry_index) = valid_block_index(function, function.entry) else {
        diagnostics.push(Diagnostic::error(
            "E3101",
            "function entry block does not exist",
            function.span,
        ));
        return;
    };
    let block_count = function.blocks.len();
    let mut successors = vec![Vec::<usize>::new(); block_count];
    let mut predecessors = vec![Vec::<usize>::new(); block_count];
    for (index, block) in function.blocks.iter().enumerate() {
        if block.id.0 as usize != index {
            diagnostics.push(Diagnostic::error(
                "E3108",
                "basic block ID does not match its position in the block arena",
                function.span,
            ));
        }
        for target in terminator_targets(&block.terminator) {
            if let Some(target_index) = valid_block_index(function, target) {
                successors[index].push(target_index);
                predecessors[target_index].push(index);
            } else {
                diagnostics.push(Diagnostic::error(
                    "E3102",
                    format!(
                        "basic block bb{} branches to missing bb{}",
                        block.id.0, target.0
                    ),
                    function.span,
                ));
            }
        }
    }

    let dominators = compute_dominators(entry_index, &successors, &predecessors);
    let mut definitions = HashMap::<ValueId, (usize, isize)>::new();
    let mut addresses = HashMap::<ValueId, Type>::new();
    let mut field_bases = HashMap::<ValueId, ValueId>::new();
    for (block_index, block) in function.blocks.iter().enumerate() {
        for value in &block.parameters {
            if block.id != function.entry
                && value_type(function, *value).is_some_and(|ty| matches!(ty, Type::Capability(_)))
            {
                diagnostics.push(Diagnostic::error(
                    "E3127",
                    "capabilities cannot be duplicated through MIR block parameters",
                    function.span,
                ));
            }
            record_definition(
                function,
                *value,
                block_index,
                -1,
                block.id,
                &mut definitions,
                diagnostics,
            );
        }
        for (instruction_index, instruction) in block.instructions.iter().enumerate() {
            match instruction {
                Instruction::StackSlot { dst, ty, .. } => {
                    addresses.insert(*dst, *ty);
                }
                Instruction::IndexAddr { dst, base, ty, .. }
                | Instruction::FieldAddr { dst, base, ty, .. } => {
                    addresses.insert(*dst, *ty);
                    field_bases.insert(*dst, *base);
                }
                _ => {}
            }
            if let Some(value) = instruction.result() {
                record_definition(
                    function,
                    value,
                    block_index,
                    instruction_index as isize,
                    block.id,
                    &mut definitions,
                    diagnostics,
                );
            }
        }
    }
    bounds::verify_bounds(function, &predecessors, &addresses, diagnostics);
    if !function
        .blocks
        .get(entry_index)
        .is_some_and(|block| block.parameters == function.parameters)
    {
        diagnostics.push(Diagnostic::error(
            "E3103",
            "entry block parameters must match the function signature in order",
            function.span,
        ));
    }

    for (block_index, block) in function.blocks.iter().enumerate() {
        for (instruction_index, instruction) in block.instructions.iter().enumerate() {
            for used in instruction.uses() {
                verify_use(
                    function,
                    used,
                    block_index,
                    instruction_index as isize,
                    &definitions,
                    &dominators,
                    instruction.span(),
                    diagnostics,
                );
            }
            verify_instruction_types(
                function,
                instruction,
                program,
                &addresses,
                &field_bases,
                function_definitions,
                diagnostics,
            );
        }
        for used in terminator_uses(&block.terminator) {
            verify_use(
                function,
                used,
                block_index,
                isize::MAX,
                &definitions,
                &dominators,
                function.span,
                diagnostics,
            );
        }
        match &block.terminator {
            Terminator::Branch {
                condition,
                then_block,
                then_arguments,
                else_block,
                else_arguments,
            } => {
                if value_type(function, *condition) != Some(Type::Bool) {
                    diagnostics.push(Diagnostic::error(
                        "E3104",
                        "branch condition must have type `bool`",
                        function.span,
                    ));
                }
                verify_edge_arguments(function, *then_block, then_arguments, diagnostics);
                verify_edge_arguments(function, *else_block, else_arguments, diagnostics);
            }
            Terminator::Goto { target, arguments } => {
                verify_edge_arguments(function, *target, arguments, diagnostics);
            }
            Terminator::Return(value) => {
                let actual = value
                    .and_then(|value| value_type(function, value))
                    .unwrap_or(Type::Void);
                if actual != function.return_type {
                    diagnostics.push(Diagnostic::error(
                        "E3105",
                        format!(
                            "MIR return has type `{actual}`, expected `{}`",
                            function.return_type
                        ),
                        function.span,
                    ));
                }
                if matches!(actual, Type::Capability(_)) {
                    diagnostics.push(Diagnostic::error(
                        "E3127",
                        "capabilities cannot be returned",
                        function.span,
                    ));
                }
            }
            Terminator::Unreachable => {}
        }
    }
}

fn record_definition(
    function: &MirFunction,
    value: ValueId,
    block: usize,
    position: isize,
    block_id: BlockId,
    definitions: &mut HashMap<ValueId, (usize, isize)>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if value_type(function, value).is_none() {
        diagnostics.push(Diagnostic::error(
            "E3106",
            format!("value %v{} has no type entry", value.0),
            function.span,
        ));
    }
    if definitions.insert(value, (block, position)).is_some() {
        diagnostics.push(Diagnostic::error(
            "E3107",
            format!("SSA value %v{} is defined more than once", value.0),
            function.span,
        ));
    }
    if block_id.0 as usize >= function.blocks.len() {
        diagnostics.push(Diagnostic::error(
            "E3108",
            "basic block ID does not match its position in the block arena",
            function.span,
        ));
    }
}

fn verify_use(
    function: &MirFunction,
    value: ValueId,
    use_block: usize,
    use_position: isize,
    definitions: &HashMap<ValueId, (usize, isize)>,
    dominators: &Dominance,
    span: Span,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some((definition_block, definition_position)) = definitions.get(&value).copied() else {
        diagnostics.push(Diagnostic::error(
            "E3109",
            format!("SSA value %v{} is used without a definition", value.0),
            span,
        ));
        return;
    };
    if definition_block == use_block {
        if definition_position >= use_position {
            diagnostics.push(Diagnostic::error(
                "E3110",
                format!("SSA value %v{} is used before its definition", value.0),
                span,
            ));
        }
    } else if !dominators.contains(definition_block, use_block) {
        diagnostics.push(Diagnostic::error(
            "E3111",
            format!("definition of %v{} does not dominate its use", value.0),
            span,
        ));
    }
    if value_type(function, value).is_none() {
        diagnostics.push(Diagnostic::error(
            "E3106",
            format!("value %v{} has no type entry", value.0),
            span,
        ));
    }
}

fn verify_instruction_types(
    function: &MirFunction,
    instruction: &Instruction,
    program: &MirProgram,
    addresses: &HashMap<ValueId, Type>,
    field_bases: &HashMap<ValueId, ValueId>,
    function_definitions: &HashMap<DefId, &MirFunction>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let pointee = |id: ValueId| match value_type(function, id) {
        Some(Type::Address) => addresses.get(&id).copied(),
        Some(Type::Ref { inner, .. }) => Some(Type::from_id(inner)),
        Some(ty) if ty.is_aggregate() => Some(ty),
        _ => None,
    };
    let writable = |mut id: ValueId| {
        let mut visited = HashSet::new();
        while visited.insert(id) {
            match value_type(function, id) {
                Some(Type::Ref { mutable, .. }) => return mutable,
                Some(Type::Address) if addresses.contains_key(&id) => {
                    if let Some(base) = field_bases.get(&id) {
                        id = *base;
                    } else {
                        return true;
                    }
                }
                _ => return false,
            }
        }
        false
    };
    match instruction {
        Instruction::StackSlot {
            dst,
            ty,
            size,
            align,
            span,
        } => {
            if matches!(ty, Type::Capability(_))
                || value_type(function, *dst) != Some(Type::Address)
                || !align.is_power_of_two()
                || type_layout(*ty, program) != Some((*size, *align))
            {
                diagnostics.push(Diagnostic::error(
                    "E3123",
                    "invalid stack slot layout",
                    *span,
                ));
            }
        }
        Instruction::CountCast { dst, count, span } => {
            if value_type(function, *count) != Some(Type::Usize)
                || !value_type(function, *dst).is_some_and(is_integer_type)
            {
                diagnostics.push(Diagnostic::error(
                    "E3129",
                    "invalid reduction count conversion",
                    *span,
                ));
            }
        }
        Instruction::IndexCast { dst, index, span } => {
            if value_type(function, *dst) != Some(Type::Usize)
                || value_type(function, *index) != Some(Type::I32)
            {
                diagnostics.push(Diagnostic::error(
                    "E3128",
                    "invalid index conversion",
                    *span,
                ));
            }
        }
        Instruction::SliceLen { dst, base, span } => {
            if value_type(function, *dst) != Some(Type::Usize)
                || !matches!(value_type(function, *base), Some(Type::Slice { .. }))
            {
                diagnostics.push(Diagnostic::error(
                    "E3128",
                    "invalid slice length operand",
                    *span,
                ));
            }
        }
        Instruction::IndexAddr {
            dst,
            base,
            index,
            ty,
            elem_size,
            span,
        } => {
            let elem = pointee(*base)
                .and_then(Type::element)
                .and_then(|id| id.resolve(&program.arrays));
            if value_type(function, *dst) != Some(Type::Address)
                || value_type(function, *index) != Some(Type::Usize)
                || elem != Some(*ty)
                || type_layout(*ty, program).map(|l| l.0) != Some(*elem_size)
                || matches!(pointee(*base), Some(Type::Slice { .. }))
                    && value_type(function, *base) == Some(Type::Address)
            {
                diagnostics.push(Diagnostic::error(
                    "E3128",
                    "invalid index address or stride",
                    *span,
                ));
            }
        }
        Instruction::SliceInit {
            ptr,
            base,
            start,
            end,
            elem_size,
            span,
        } => {
            let elem = pointee(*base).and_then(Type::element);
            let size = elem
                .and_then(|e| e.resolve(&program.arrays))
                .and_then(|t| type_layout(t, program))
                .map(|l| l.0);
            if size != Some(*elem_size)
                || !writable(*ptr)
                || value_type(function, *ptr) != Some(Type::Address)
                || pointee(*ptr) != elem.map(|elem| Type::Slice { elem })
                || value_type(function, *start) != Some(Type::Usize)
                || value_type(function, *end) != Some(Type::Usize)
                || matches!(pointee(*base), Some(Type::Slice { .. }))
                    && value_type(function, *base) == Some(Type::Address)
            {
                diagnostics.push(Diagnostic::error(
                    "E3128",
                    "invalid slice descriptor",
                    *span,
                ));
            }
        }
        Instruction::FieldAddr {
            dst,
            base,
            offset,
            ty,
            span,
        } => {
            let valid = match pointee(*base) {
                Some(Type::Enum(id)) => {
                    program
                        .enum_layouts
                        .get(id.0 as usize)
                        .is_some_and(|layout| {
                            (*offset == 0
                                && *ty
                                    == if layout.tag_size == 1 {
                                        Type::U8
                                    } else {
                                        Type::I32
                                    })
                                || (*offset == layout.payload_offset
                                    && layout.variants.iter().any(|v| v.payload == Some(*ty)))
                        })
                }
                Some(Type::Array { elem, len }) => {
                    elem.resolve(&program.arrays) == Some(*ty)
                        && type_layout(*ty, program).is_some_and(|(stride, _)| {
                            if stride == 0 {
                                *offset == 0 && len > 0
                            } else {
                                *offset % stride == 0 && (*offset / stride) < len as u32
                            }
                        })
                }
                Some(Type::Struct(id)) => {
                    program.layouts.get(id.0 as usize).is_some_and(|layout| {
                        layout
                            .fields
                            .iter()
                            .any(|field| field.offset == *offset && field.ty == *ty)
                    })
                }
                _ => false,
            };
            if value_type(function, *dst) != Some(Type::Address) || !valid {
                diagnostics.push(Diagnostic::error("E3123", "invalid field address", *span));
            }
        }
        Instruction::AddressOf { dst, ptr, span } => {
            let valid = match value_type(function, *dst) {
                Some(Type::Ref { mutable, inner }) => {
                    pointee(*ptr) == Some(Type::from_id(inner)) && (!mutable || writable(*ptr))
                }
                _ => false,
            };
            if !valid {
                diagnostics.push(Diagnostic::error(
                    "E3123",
                    "invalid reference address",
                    *span,
                ));
            }
        }
        Instruction::Load { dst, ptr, span } => {
            if pointee(*ptr) != value_type(function, *dst) || pointee(*ptr).is_none() {
                diagnostics.push(Diagnostic::error(
                    "E3123",
                    "load type does not match its address",
                    *span,
                ));
            }
        }
        Instruction::Store { ptr, value, span } => {
            if pointee(*ptr) != value_type(function, *value)
                || pointee(*ptr).is_none()
                || !writable(*ptr)
                || matches!(value_type(function, *value), Some(Type::Capability(_)))
            {
                diagnostics.push(Diagnostic::error(
                    "E3123",
                    "store type or mutability does not match its address",
                    *span,
                ));
            }
        }
        Instruction::Assign { dst, source, span } => {
            if value_type(function, *dst) != value_type(function, *source)
                || matches!(value_type(function, *dst), Some(Type::Capability(_)))
            {
                diagnostics.push(Diagnostic::error(
                    "E3112",
                    "assignment source and destination types differ",
                    *span,
                ));
            }
        }
        Instruction::BinaryOp {
            dst,
            operator,
            left,
            right,
            span,
        } => {
            let left_type = value_type(function, *left);
            let right_type = value_type(function, *right);
            let result_type = value_type(function, *dst);
            let expected_result = match operator {
                BinaryOperator::And | BinaryOperator::Or => Some(Type::Bool),
                BinaryOperator::Equal
                | BinaryOperator::NotEqual
                | BinaryOperator::Less
                | BinaryOperator::LessEqual
                | BinaryOperator::Greater
                | BinaryOperator::GreaterEqual => Some(Type::Bool),
                _ => left_type,
            };
            let operands_match = left_type.is_some() && left_type == right_type;
            let operator_matches_type = match operator {
                BinaryOperator::And | BinaryOperator::Or => left_type == Some(Type::Bool),
                BinaryOperator::Equal | BinaryOperator::NotEqual => {
                    left_type.is_some_and(is_comparable)
                }
                BinaryOperator::Less
                | BinaryOperator::LessEqual
                | BinaryOperator::Greater
                | BinaryOperator::GreaterEqual => left_type.is_some_and(is_numeric_type),
                _ => left_type.is_some_and(is_numeric_type),
            };
            if !operands_match || !operator_matches_type || result_type != expected_result {
                diagnostics.push(Diagnostic::error(
                    "E3113",
                    "binary operation has inconsistent operand/result types",
                    *span,
                ));
            }
        }
        Instruction::UnaryOp {
            dst,
            operator,
            operand,
            span,
        } => {
            let operand_type = value_type(function, *operand);
            let expected = match operator {
                UnaryOperator::Not => Some(Type::Bool),
                UnaryOperator::Negate => operand_type.filter(|ty| is_signed_or_float(*ty)),
            };
            if operand_type != expected || value_type(function, *dst) != expected {
                diagnostics.push(Diagnostic::error(
                    "E3114",
                    "unary operation has inconsistent operand/result types",
                    *span,
                ));
            }
        }
        Instruction::Call {
            dst,
            callee,
            arguments,
            span,
        } => {
            let Some(callee_function) = function_definitions.get(callee).copied() else {
                diagnostics.push(Diagnostic::error(
                    "E3118",
                    format!("call references missing function definition {}", callee.0),
                    *span,
                ));
                return;
            };
            if arguments.len() != callee_function.parameters.len() {
                diagnostics.push(Diagnostic::error(
                    "E3119",
                    format!(
                        "MIR call expects {} argument(s), found {}",
                        callee_function.parameters.len(),
                        arguments.len()
                    ),
                    *span,
                ));
            }
            for (argument, parameter) in arguments.iter().zip(&callee_function.parameters) {
                if value_type(function, *argument) != value_type(callee_function, *parameter) {
                    diagnostics.push(Diagnostic::error(
                        "E3120",
                        "MIR call argument type does not match parameter type",
                        *span,
                    ));
                }
            }
            match (dst, callee_function.return_type) {
                (None, Type::Void) => {}
                (Some(dst), result)
                    if result != Type::Void && value_type(function, *dst) == Some(result) => {}
                _ => diagnostics.push(Diagnostic::error(
                    "E3121",
                    "MIR call result does not match the callee return type",
                    *span,
                )),
            }
        }
        Instruction::Constant { dst, value, span } => {
            let valid = match value {
                Constant::Integer(value) => value_type(function, *dst).is_some_and(|ty| match ty {
                    Type::I32 => i32::try_from(*value).is_ok(),
                    Type::I64 => true,
                    Type::U8 => (0..=u8::MAX as i64).contains(value),
                    Type::Usize => *value >= 0,
                    _ => false,
                }),
                Constant::Boolean(_) => value_type(function, *dst) == Some(Type::Bool),
                Constant::FloatBits(_) => value_type(function, *dst) == Some(Type::F64),
            };
            if !valid {
                diagnostics.push(Diagnostic::error(
                    "E3122",
                    "MIR constant value does not match its declared type",
                    *span,
                ));
            }
        }
    }
}

pub fn type_layout(ty: Type, program: &MirProgram) -> Option<(u32, u32)> {
    steel_types::layout_of(
        ty,
        program.pointer_width,
        &program.layouts,
        &program.enum_layouts,
        &program.arrays,
    )
}

fn is_integer_type(ty: Type) -> bool {
    matches!(ty, Type::I32 | Type::I64 | Type::U8 | Type::Usize)
}

fn is_numeric_type(ty: Type) -> bool {
    is_integer_type(ty) || ty == Type::F64
}

fn is_signed_or_float(ty: Type) -> bool {
    matches!(ty, Type::I32 | Type::I64 | Type::F64)
}

fn is_comparable(ty: Type) -> bool {
    is_numeric_type(ty) || ty == Type::Bool
}

/// A preorder interval describes the subtree of each immediate dominator.
/// Disconnected blocks have no interval and cannot dominate another block.
struct Dominance(Vec<Option<(usize, usize)>>);
impl Dominance {
    fn contains(&self, ancestor: usize, node: usize) -> bool {
        matches!((self.0.get(ancestor),self.0.get(node)),(Some(Some((a,b))),Some(Some((c,_)))) if a<=c && c<b)
    }
}

// Cooper, Harvey and Kennedy's iterative immediate dominator algorithm.
// Use explicit DFS stacks so deeply nested CFGs do not recurse on the host.
fn compute_dominators(
    entry: usize,
    successors: &[Vec<usize>],
    predecessors: &[Vec<usize>],
) -> Dominance {
    let n = successors.len();
    let mut order = Vec::new();
    let mut seen = vec![false; n];
    let mut stack = vec![(entry, false)];
    while let Some((b, exit)) = stack.pop() {
        if exit {
            order.push(b);
        } else if !seen[b] {
            seen[b] = true;
            stack.push((b, true));
            stack.extend(successors[b].iter().map(|&s| (s, false)));
        }
    }
    order.reverse();
    let mut rank = vec![usize::MAX; n];
    for (i, &b) in order.iter().enumerate() {
        rank[b] = i;
    }
    let mut parent = vec![usize::MAX; n];
    parent[entry] = entry;
    loop {
        let mut changed = false;
        for &block in order.iter().skip(1) {
            let mut incoming = predecessors[block]
                .iter()
                .copied()
                .filter(|&p| parent[p] != usize::MAX);
            let Some(mut common) = incoming.next() else {
                continue;
            };
            for mut other in incoming {
                while common != other {
                    if rank[common] > rank[other] {
                        common = parent[common];
                    } else {
                        other = parent[other];
                    }
                }
            }
            if parent[block] != common {
                parent[block] = common;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut children = vec![Vec::new(); n];
    for &block in order.iter().skip(1) {
        if let Some(list) = children.get_mut(parent[block]) {
            list.push(block);
        }
    }
    let mut intervals = vec![None; n];
    let mut counter = 0;
    stack.push((entry, false));
    while let Some((b, exit)) = stack.pop() {
        if exit {
            intervals[b] = Some((rank[b], counter));
        } else {
            rank[b] = counter;
            counter += 1;
            stack.push((b, true));
            stack.extend(children[b].iter().map(|&s| (s, false)));
        }
    }
    Dominance(intervals)
}

fn valid_block_index(function: &MirFunction, block: BlockId) -> Option<usize> {
    let index = block.0 as usize;
    function
        .blocks
        .get(index)
        .filter(|candidate| candidate.id == block)
        .map(|_| index)
}

fn value_type(function: &MirFunction, value: ValueId) -> Option<Type> {
    function.values.get(value.0 as usize).copied()
}

fn terminator_targets(terminator: &Terminator) -> Vec<BlockId> {
    match terminator {
        Terminator::Goto { target, .. } => vec![*target],
        Terminator::Branch {
            then_block,
            else_block,
            ..
        } => vec![*then_block, *else_block],
        Terminator::Return(_) | Terminator::Unreachable => Vec::new(),
    }
}

fn terminator_uses(terminator: &Terminator) -> Vec<ValueId> {
    match terminator {
        Terminator::Return(value) => value.iter().copied().collect(),
        Terminator::Branch {
            condition,
            then_arguments,
            else_arguments,
            ..
        } => std::iter::once(*condition)
            .chain(then_arguments.iter().copied())
            .chain(else_arguments.iter().copied())
            .collect(),
        Terminator::Goto { arguments, .. } => arguments.clone(),
        Terminator::Unreachable => Vec::new(),
    }
}

fn verify_edge_arguments(
    function: &MirFunction,
    target: BlockId,
    arguments: &[ValueId],
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(target_index) = valid_block_index(function, target) else {
        return;
    };
    let Some(block) = function.blocks.get(target_index) else {
        return;
    };
    if arguments.len() != block.parameters.len() {
        diagnostics.push(Diagnostic::error(
            "E3115",
            format!(
                "edge to bb{} supplies {} value(s), but the block expects {}",
                target.0,
                arguments.len(),
                block.parameters.len()
            ),
            function.span,
        ));
    }
    for (argument, parameter) in arguments.iter().zip(&block.parameters) {
        if value_type(function, *argument) != value_type(function, *parameter) {
            diagnostics.push(Diagnostic::error(
                "E3116",
                format!(
                    "edge value %v{} has a type different from bb{} parameter %v{}",
                    argument.0, target.0, parameter.0
                ),
                function.span,
            ));
        }
    }
}

/// Canonical SSA shared by the portable and native loop optimizers.
pub fn simplify(program: &mut MirProgram) {
    for function in &mut program.functions {
        promote::promote_scalars(function);
        fold_constants(function);
        remove_unreachable_blocks(function);
    }
}

/// Retain the portable algebraic optimizations for targets without a native loop plan.
pub fn summarize_reductions(program: &mut MirProgram) {
    for function in &mut program.functions {
        reductions::summarize(function);
    }
}

pub fn optimize(program: &mut MirProgram) {
    simplify(program);
    summarize_reductions(program);
}

fn fold_constants(function: &mut MirFunction) {
    let value_types = function.values.clone();
    for block in &mut function.blocks {
        let mut constants = HashMap::<ValueId, Constant>::new();
        let mut upper_bounds = HashMap::<ValueId, i64>::new();
        for instruction in &mut block.instructions {
            let replacement = match instruction {
                Instruction::StackSlot { .. }
                | Instruction::IndexAddr { .. }
                | Instruction::CountCast { .. }
                | Instruction::IndexCast { .. }
                | Instruction::SliceLen { .. }
                | Instruction::SliceInit { .. }
                | Instruction::FieldAddr { .. }
                | Instruction::AddressOf { .. }
                | Instruction::Load { .. }
                | Instruction::Store { .. } => None,
                Instruction::Constant { dst, value, .. } => {
                    constants.insert(*dst, value.clone());
                    None
                }
                Instruction::Assign { dst, source, span } => {
                    constants.get(source).cloned().map(|value| {
                        constants.insert(*dst, value.clone());
                        Instruction::Constant {
                            dst: *dst,
                            value,
                            span: *span,
                        }
                    })
                }
                Instruction::UnaryOp {
                    dst,
                    operator,
                    operand,
                    span,
                } => {
                    let operand_constant = constants.get(operand).cloned();
                    operand_constant
                        .and_then(|value| {
                            fold_unary(*operator, &value, value_types.get(dst.0 as usize).copied()?)
                        })
                        .map(|value| {
                            constants.insert(*dst, value.clone());
                            Instruction::Constant {
                                dst: *dst,
                                value,
                                span: *span,
                            }
                        })
                }
                Instruction::BinaryOp {
                    dst,
                    operator,
                    left,
                    right,
                    span,
                } => {
                    // A positive constant divisor gives an exclusive upper
                    // bound only for unsigned remainders. Keep the rem itself.
                    if *operator == BinaryOperator::Remainder
                        && value_types.get(dst.0 as usize) == Some(&Type::Usize)
                        && let Some(Constant::Integer(n)) = constants.get(right)
                        && *n > 0
                    {
                        upper_bounds.insert(*dst, *n);
                    }
                    if *operator == BinaryOperator::Less
                        && let Some(limit) = upper_bounds.get(left)
                        && let Some(Constant::Integer(bound)) = constants.get(right)
                        && limit <= bound
                    {
                        let value = Constant::Boolean(true);
                        constants.insert(*dst, value.clone());
                        Some(Instruction::Constant {
                            dst: *dst,
                            value,
                            span: *span,
                        })
                    } else {
                        let operands = constants
                            .get(left)
                            .cloned()
                            .zip(constants.get(right).cloned());
                        operands
                            .and_then(|(left_value, right_value)| {
                                fold_binary(
                                    *operator,
                                    &left_value,
                                    &right_value,
                                    value_types.get(dst.0 as usize).copied()?,
                                )
                            })
                            .map(|value| {
                                constants.insert(*dst, value.clone());
                                Instruction::Constant {
                                    dst: *dst,
                                    value,
                                    span: *span,
                                }
                            })
                    }
                }
                Instruction::Call { dst, .. } => {
                    if let Some(dst) = dst {
                        constants.remove(dst);
                    }
                    None
                }
            };
            if let Some(replacement) = replacement {
                *instruction = replacement;
            }
        }
        let folded_branch = match &block.terminator {
            Terminator::Branch {
                condition,
                then_block,
                then_arguments,
                else_block,
                else_arguments,
            } => match constants.get(condition) {
                Some(Constant::Boolean(true)) => Some(Terminator::Goto {
                    target: *then_block,
                    arguments: then_arguments.clone(),
                }),
                Some(Constant::Boolean(false)) => Some(Terminator::Goto {
                    target: *else_block,
                    arguments: else_arguments.clone(),
                }),
                _ => None,
            },
            _ => None,
        };
        if let Some(terminator) = folded_branch {
            block.terminator = terminator;
        }
    }
}

fn fold_unary(operator: UnaryOperator, value: &Constant, ty: Type) -> Option<Constant> {
    match (operator, value) {
        (UnaryOperator::Not, Constant::Boolean(value)) => Some(Constant::Boolean(!value)),
        (UnaryOperator::Negate, Constant::Integer(value)) => Some(Constant::Integer(match ty {
            Type::I32 => (*value as i32).wrapping_neg() as i64,
            Type::U8 => (0_u8).wrapping_sub(*value as u8) as i64,
            Type::Usize => (0_u64).wrapping_sub(*value as u64) as i64,
            _ => value.wrapping_neg(),
        })),
        (UnaryOperator::Negate, Constant::FloatBits(bits)) if ty == Type::F64 => {
            Some(Constant::FloatBits((-f64::from_bits(*bits)).to_bits()))
        }
        _ => None,
    }
}

fn fold_binary(
    operator: BinaryOperator,
    left: &Constant,
    right: &Constant,
    result_type: Type,
) -> Option<Constant> {
    if result_type == Type::Usize
        && matches!(
            operator,
            BinaryOperator::Add
                | BinaryOperator::Subtract
                | BinaryOperator::Multiply
                | BinaryOperator::Divide
                | BinaryOperator::Remainder
        )
    {
        // The pass has no target pointer-width parameter, so it must preserve target-dependent usize arithmetic.
        return None;
    }
    match (left, right) {
        (Constant::Integer(left), Constant::Integer(right)) => {
            let value = match operator {
                BinaryOperator::Add => Some(wrapping_int(
                    *left,
                    *right,
                    result_type,
                    BinaryOperator::Add,
                )),
                BinaryOperator::Subtract => Some(wrapping_int(
                    *left,
                    *right,
                    result_type,
                    BinaryOperator::Subtract,
                )),
                BinaryOperator::Multiply => Some(wrapping_int(
                    *left,
                    *right,
                    result_type,
                    BinaryOperator::Multiply,
                )),
                BinaryOperator::Divide
                    if *right != 0 && !division_overflows(*left, *right, result_type) =>
                {
                    left.checked_div(*right)
                }
                BinaryOperator::Remainder
                    if *right != 0 && !division_overflows(*left, *right, result_type) =>
                {
                    left.checked_rem(*right)
                }
                BinaryOperator::Equal => return Some(Constant::Boolean(left == right)),
                BinaryOperator::NotEqual => return Some(Constant::Boolean(left != right)),
                BinaryOperator::Less => return Some(Constant::Boolean(left < right)),
                BinaryOperator::LessEqual => return Some(Constant::Boolean(left <= right)),
                BinaryOperator::Greater => return Some(Constant::Boolean(left > right)),
                BinaryOperator::GreaterEqual => return Some(Constant::Boolean(left >= right)),
                _ => None,
            }?;
            Some(Constant::Integer(value))
        }
        (Constant::Boolean(left), Constant::Boolean(right)) => match operator {
            BinaryOperator::And => Some(Constant::Boolean(*left && *right)),
            BinaryOperator::Or => Some(Constant::Boolean(*left || *right)),
            BinaryOperator::Equal => Some(Constant::Boolean(left == right)),
            BinaryOperator::NotEqual => Some(Constant::Boolean(left != right)),
            _ => None,
        },
        (Constant::FloatBits(left), Constant::FloatBits(right)) if result_type == Type::F64 => {
            let left = f64::from_bits(*left);
            let right = f64::from_bits(*right);
            match operator {
                BinaryOperator::Add => Some(Constant::FloatBits((left + right).to_bits())),
                BinaryOperator::Subtract => Some(Constant::FloatBits((left - right).to_bits())),
                BinaryOperator::Multiply => Some(Constant::FloatBits((left * right).to_bits())),
                BinaryOperator::Divide => Some(Constant::FloatBits((left / right).to_bits())),
                BinaryOperator::Remainder => Some(Constant::FloatBits((left % right).to_bits())),
                _ => None,
            }
        }
        _ => None,
    }
}

fn wrapping_int(left: i64, right: i64, ty: Type, operator: BinaryOperator) -> i64 {
    match ty {
        Type::I32 => {
            let (left, right) = (left as i32, right as i32);
            match operator {
                BinaryOperator::Add => left.wrapping_add(right) as i64,
                BinaryOperator::Subtract => left.wrapping_sub(right) as i64,
                BinaryOperator::Multiply => left.wrapping_mul(right) as i64,
                _ => 0,
            }
        }
        Type::U8 => {
            let (left, right) = (left as u8, right as u8);
            match operator {
                BinaryOperator::Add => left.wrapping_add(right) as i64,
                BinaryOperator::Subtract => left.wrapping_sub(right) as i64,
                BinaryOperator::Multiply => left.wrapping_mul(right) as i64,
                _ => 0,
            }
        }
        Type::Usize => {
            let (left, right) = (left as u64, right as u64);
            match operator {
                BinaryOperator::Add => left.wrapping_add(right) as i64,
                BinaryOperator::Subtract => left.wrapping_sub(right) as i64,
                BinaryOperator::Multiply => left.wrapping_mul(right) as i64,
                _ => 0,
            }
        }
        _ => match operator {
            BinaryOperator::Add => left.wrapping_add(right),
            BinaryOperator::Subtract => left.wrapping_sub(right),
            BinaryOperator::Multiply => left.wrapping_mul(right),
            _ => 0,
        },
    }
}

fn division_overflows(left: i64, right: i64, ty: Type) -> bool {
    right == -1
        && match ty {
            Type::I32 => left == i32::MIN as i64,
            Type::I64 => left == i64::MIN,
            _ => false,
        }
}

fn remove_unreachable_blocks(function: &mut MirFunction) {
    let Some(entry) = valid_block_index(function, function.entry) else {
        return;
    };
    let mut reachable = vec![false; function.blocks.len()];
    let mut queue = VecDeque::from([entry]);
    reachable[entry] = true;
    while let Some(index) = queue.pop_front() {
        let Some(block) = function.blocks.get(index) else {
            continue;
        };
        for target in terminator_targets(&block.terminator) {
            if let Some(target_index) = valid_block_index(function, target) {
                if !reachable[target_index] {
                    reachable[target_index] = true;
                    queue.push_back(target_index);
                }
            }
        }
    }
    let mut remap = vec![None; function.blocks.len()];
    let mut retained = Vec::new();
    for (old_index, block) in function.blocks.drain(..).enumerate() {
        if reachable.get(old_index).copied().unwrap_or(false) {
            let new_id = BlockId(retained.len().min(u32::MAX as usize) as u32);
            remap[old_index] = Some(new_id);
            let mut block = block;
            block.id = new_id;
            retained.push(block);
        }
    }
    for block in &mut retained {
        match &mut block.terminator {
            Terminator::Goto { target, .. } => {
                if let Some(Some(mapped)) = remap.get(target.0 as usize) {
                    *target = *mapped;
                }
            }
            Terminator::Branch {
                then_block,
                else_block,
                ..
            } => {
                if let Some(Some(mapped)) = remap.get(then_block.0 as usize) {
                    *then_block = *mapped;
                }
                if let Some(Some(mapped)) = remap.get(else_block.0 as usize) {
                    *else_block = *mapped;
                }
            }
            Terminator::Return(_) | Terminator::Unreachable => {}
        }
    }
    function.entry = remap.get(entry).copied().flatten().unwrap_or(BlockId(0));
    function.blocks = retained;
}

/// Stable text rendering used by snapshots and MIR debugging.
pub struct PrettyPrinter;

impl PrettyPrinter {
    pub fn print(program: &MirProgram, interner: &Interner) -> String {
        let mut output = String::new();
        for (function_index, function) in program.functions.iter().enumerate() {
            if function_index > 0 {
                output.push('\n');
            }
            let _ = write!(
                output,
                "fn @{}(",
                function
                    .intrinsic
                    .map_or_else(
                        || interner.resolve(function.name),
                        |intrinsic| Some(intrinsic.name())
                    )
                    .unwrap_or("<invalid-symbol>")
            );
            for (index, parameter) in function.parameters.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                let _ = write!(
                    output,
                    "{}: {}",
                    value_name(*parameter),
                    type_of(function, *parameter)
                );
            }
            let _ = writeln!(output, ") -> {} {{", function.return_type);
            for block in &function.blocks {
                let _ = write!(output, "bb{}", block.id.0);
                if !block.parameters.is_empty() && block.id != function.entry {
                    output.push('(');
                    for (index, parameter) in block.parameters.iter().enumerate() {
                        if index > 0 {
                            output.push_str(", ");
                        }
                        let _ = write!(
                            output,
                            "{}: {}",
                            value_name(*parameter),
                            type_of(function, *parameter)
                        );
                    }
                    output.push(')');
                }
                output.push_str(":\n");
                for instruction in &block.instructions {
                    output.push_str("  ");
                    print_instruction(&mut output, program, interner, function, instruction);
                    output.push('\n');
                }
                output.push_str("  ");
                print_terminator(&mut output, &block.terminator);
                output.push_str("\n");
            }
            output.push_str("}\n");
        }
        output
    }
}

fn print_instruction(
    output: &mut String,
    program: &MirProgram,
    interner: &Interner,
    function: &MirFunction,
    instruction: &Instruction,
) {
    match instruction {
        Instruction::StackSlot {
            dst,
            ty,
            size,
            align,
            ..
        } => {
            let _ = write!(
                output,
                "{}: address = stack_slot {ty}, size {size}, align {align}",
                value_name(*dst)
            );
        }
        Instruction::FieldAddr {
            dst,
            base,
            offset,
            ty,
            ..
        } => {
            let _ = write!(
                output,
                "{}: address = field_addr {} + {offset} ({ty})",
                value_name(*dst),
                value_name(*base)
            );
        }
        Instruction::CountCast { dst, count, .. } => {
            let _ = write!(
                output,
                "{}: {} = count_cast {}",
                value_name(*dst),
                value_type(function, *dst).unwrap_or(Type::Error),
                value_name(*count)
            );
        }
        Instruction::IndexCast { dst, index, .. } => {
            let _ = write!(
                output,
                "{}: usize = index_cast {}",
                value_name(*dst),
                value_name(*index)
            );
        }
        Instruction::SliceLen { dst, base, .. } => {
            let _ = write!(
                output,
                "{}: usize = slice_len {}",
                value_name(*dst),
                value_name(*base)
            );
        }
        Instruction::IndexAddr {
            dst,
            base,
            index,
            elem_size,
            ty,
            ..
        } => {
            let _ = write!(
                output,
                "{}: address = index_addr {}[{}], stride {elem_size} ({ty})",
                value_name(*dst),
                value_name(*base),
                value_name(*index)
            );
        }
        Instruction::SliceInit {
            ptr,
            base,
            start,
            end,
            elem_size,
            ..
        } => {
            let _ = write!(
                output,
                "slice_init {}, {}[{}..{}], stride {elem_size}",
                value_name(*ptr),
                value_name(*base),
                value_name(*start),
                value_name(*end)
            );
        }
        Instruction::AddressOf { dst, ptr, .. } => {
            let _ = write!(
                output,
                "{}: {} = address_of {}",
                value_name(*dst),
                type_of(function, *dst),
                value_name(*ptr)
            );
        }
        Instruction::Load { dst, ptr, .. } => {
            let _ = write!(
                output,
                "{}: {} = load {}",
                value_name(*dst),
                type_of(function, *dst),
                value_name(*ptr)
            );
        }
        Instruction::Store { ptr, value, .. } => {
            let _ = write!(output, "store {}, {}", value_name(*ptr), value_name(*value));
        }
        Instruction::Constant { dst, value, .. } => {
            let _ = write!(
                output,
                "{}: {} = const {}",
                value_name(*dst),
                type_of(function, *dst),
                constant_text(value)
            );
        }
        Instruction::Assign { dst, source, .. } => {
            let _ = write!(
                output,
                "{}: {} = assign {}",
                value_name(*dst),
                type_of(function, *dst),
                value_name(*source)
            );
        }
        Instruction::BinaryOp {
            dst,
            operator,
            left,
            right,
            ..
        } => {
            let _ = write!(
                output,
                "{}: {} = {} {}, {}",
                value_name(*dst),
                type_of(function, *dst),
                binary_name(*operator),
                value_name(*left),
                value_name(*right)
            );
        }
        Instruction::UnaryOp {
            dst,
            operator,
            operand,
            ..
        } => {
            let _ = write!(
                output,
                "{}: {} = {} {}",
                value_name(*dst),
                type_of(function, *dst),
                unary_name(*operator),
                value_name(*operand)
            );
        }
        Instruction::Call {
            dst,
            callee,
            arguments,
            ..
        } => {
            if let Some(dst) = dst {
                let _ = write!(
                    output,
                    "{}: {} = ",
                    value_name(*dst),
                    type_of(function, *dst)
                );
            }
            let callee_name = program
                .function(*callee)
                .and_then(|function| interner.resolve(function.name))
                .map_or_else(|| format!("<missing#{}>", callee.0), str::to_owned);
            let _ = write!(output, "call @{callee_name}(");
            for (index, argument) in arguments.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                output.push_str(&value_name(*argument));
            }
            output.push(')');
        }
    }
}

fn print_terminator(output: &mut String, terminator: &Terminator) {
    match terminator {
        Terminator::Return(Some(value)) => {
            let _ = write!(output, "return {}", value_name(*value));
        }
        Terminator::Return(None) => output.push_str("return"),
        Terminator::Goto { target, arguments } => {
            let _ = write!(output, "goto bb{}", target.0);
            print_edge_arguments(output, arguments);
        }
        Terminator::Branch {
            condition,
            then_block,
            then_arguments,
            else_block,
            else_arguments,
        } => {
            let _ = write!(
                output,
                "branch {}, bb{}",
                value_name(*condition),
                then_block.0
            );
            print_edge_arguments(output, then_arguments);
            let _ = write!(output, ", bb{}", else_block.0);
            print_edge_arguments(output, else_arguments);
        }
        Terminator::Unreachable => output.push_str("unreachable"),
    }
}

fn print_edge_arguments(output: &mut String, arguments: &[ValueId]) {
    if arguments.is_empty() {
        return;
    }
    output.push('(');
    for (index, argument) in arguments.iter().enumerate() {
        if index > 0 {
            output.push_str(", ");
        }
        output.push_str(&value_name(*argument));
    }
    output.push(')');
}

fn value_name(value: ValueId) -> String {
    format!("%v{}", value.0)
}

fn type_of(function: &MirFunction, value: ValueId) -> Type {
    function
        .values
        .get(value.0 as usize)
        .copied()
        .unwrap_or(Type::Error)
}

fn constant_text(value: &Constant) -> String {
    match value {
        Constant::Integer(value) => value.to_string(),
        Constant::Boolean(value) => value.to_string(),
        Constant::FloatBits(value) => format!("{}f64", f64::from_bits(*value)),
    }
}

fn binary_name(operator: BinaryOperator) -> &'static str {
    match operator {
        BinaryOperator::Add => "add",
        BinaryOperator::Subtract => "sub",
        BinaryOperator::Multiply => "mul",
        BinaryOperator::Divide => "div",
        BinaryOperator::Remainder => "rem",
        BinaryOperator::Equal => "eq",
        BinaryOperator::NotEqual => "ne",
        BinaryOperator::Less => "lt",
        BinaryOperator::LessEqual => "le",
        BinaryOperator::Greater => "gt",
        BinaryOperator::GreaterEqual => "ge",
        BinaryOperator::And => "and",
        BinaryOperator::Or => "or",
    }
}

fn unary_name(operator: UnaryOperator) -> &'static str {
    match operator {
        UnaryOperator::Negate => "neg",
        UnaryOperator::Not => "not",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use steel_hir::lower as lower_hir;
    use steel_span::{FileId, Interner};
    use steel_types::check;

    fn lower_source(source: &str) -> (MirProgram, Interner) {
        let mut interner = Interner::new();
        let ast = steel_parser::parse_source(source, FileId(0), &mut interner).unwrap();
        let hir = lower_hir(&ast, &interner).unwrap();
        let typed = check(hir, &interner).unwrap();
        (lower(&typed).unwrap(), interner)
    }

    fn call_count(f: &MirFunction) -> usize {
        f.blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter(|i| matches!(i, Instruction::Call { .. }))
            .count()
    }

    #[test]
    fn inlining_renames_joins_reuses_evaluated_arguments_and_folds_constants() {
        let (mut p, _) = lower_source(
            "fn square(x:i32)->i32{x*x}
            fn choose(a:i32,b:i32)->i32{if a>b{return a;} b}
            fn divide(a:i32,b:i32)->i32{a/b}
            fn f(x:i32,y:i32)->i32{choose(square(divide(x,y)),choose(y,x))}
            fn g()->i32{square(square(3))}",
        );
        simplify(&mut p);
        assert_eq!(inline_small_calls(&mut p).unwrap(), 5);
        verify(&p).unwrap();
        assert_eq!(call_count(&p.functions[3]), 1);
        assert_eq!(call_count(&p.functions[4]), 0);
        let g = &p.functions[4].blocks[0];
        assert!(matches!(
            g.instructions.last(),
            Some(Instruction::Constant {
                value: Constant::Integer(81),
                ..
            })
        ));
    }

    #[test]
    fn recursion_guards_and_mutation_are_not_inlined() {
        let (mut p, _) = lower_source(
            "fn mutual(x:i32)->i32{other(x)}
            fn other(x:i32)->i32{mutual(x)}
            fn recurse(x:i32)->i32{if x==0{0}else{recurse(x-1)}}
            fn writer(x:&mut i32)->i32{*x=9;*x}
            fn rem(a:i32,b:i32)->i32{a%b}
            fn copy(a:&[i32])->i32{a[0]}
            fn use_all(v:&[i32],z:&mut i32)->i32{writer(z)+rem(copy(v),recurse(1))+other(7)}",
        );
        simplify(&mut p);
        let original = p.clone();
        assert_eq!(inline_small_calls(&mut p).unwrap(), 0);
        assert_eq!(p, original);
    }

    #[test]
    fn inlining_bounds_code_growth_and_rejects_bad_ids() {
        let calls = "x=step(x);".repeat(80);
        let (mut p, _) = lower_source(&format!(
            "fn step(x:i32)->i32{{x+1}}
            fn f()->i32{{let mut x=0;{calls}x}}"
        ));
        simplify(&mut p);
        let count = inline_small_calls(&mut p).unwrap();
        assert!((1..80).contains(&count));
        assert_eq!(call_count(&p.functions[1]), 80 - count);
        p.functions[0].blocks[0].terminator = Terminator::Return(Some(ValueId(u32::MAX)));
        assert!(inline_small_calls(&mut p).is_err());
    }

    #[test]
    fn summarizes_only_pure_periodic_integer_reductions() {
        for (body, eligible) in [
            ("x=x+seed;", true),
            ("x=x-a[i%3];", true),
            ("x=a[i%2]+x;", true),
            ("x=x+a[i%2]*a[i%3];", true),
            ("x=x+a[i%4];", false),
            ("x=x+a[i];", false),
            ("x=x*x;", false),
            ("x=x+(x+1);", false),
            ("x=x+a[i%3]; a[0]=x;", false),
            ("x=x+id(seed);", false),
            ("if i<5 {x=x+1;}", false),
            ("x=x+seed; i=i+1;", false),
        ] {
            let src = format!(
                "fn id(v:i32)->i32{{v}} fn f(n:usize,seed:i32)->i32{{
                let mut a=[3,7,12]; let mut i:usize=0;let mut x=2;
                while i<n {{{body} i=i+1;}} x }}"
            );
            let (mut mir, interner) = lower_source(&src);
            optimize(&mut mir);
            verify(&mir).unwrap();
            let text = PrettyPrinter::print(&mir, &interner);
            assert_eq!(text.contains("count_cast"), eligible, "{src}\\n{text}");
        }
    }

    #[test]
    fn leaves_nonzero_starts_and_observable_counters_alone() {
        for src in [
            "fn f(n:usize)->i32{let mut i:usize=1;let mut x=0;while i<n{x=x+1;i=i+1;}x}",
            "fn f(n:usize)->i32{let mut i:usize=0;let mut x=0;while i<n{x=x+1;i=i+1;}if i==n{x}else{0}}",
            "fn f(n:usize)->i32{let mut i:usize=0;let mut x=0;while i<n{x=x+1;i=i+2;}x}",
            "fn f(n:usize)->usize{let mut i:usize=0;let mut x:usize=0;while i<n{x=x+i;i=i+1;}x}",
            "fn f(n:usize,x:f64)->f64{let mut i:usize=0;let mut y=x;while i<n{y=y+x;i=i+1;}y}",
        ] {
            let (mut mir, names) = lower_source(src);
            optimize(&mut mir);
            verify(&mir).unwrap();
            assert!(
                !PrettyPrinter::print(&mir, &names).contains(" = and "),
                "{src}"
            );
        }
    }

    #[test]
    fn unsigned_remainder_proves_only_valid_fixed_bounds() {
        for (ty, divisor, guard) in [
            ("usize", 4, false),
            ("usize", 2, false),
            ("usize", 5, true),
            ("usize", 0, true),
            ("i32", 4, true),
        ] {
            let (mut mir, _) = lower_source(&format!(
                "fn f(i:{ty})->i32 {{let a=[1,2,3,4];a[i%{divisor}]}}"
            ));
            optimize(&mut mir);
            verify(&mir).unwrap();
            assert_eq!(
                mir.functions[0]
                    .blocks
                    .iter()
                    .any(|b| matches!(b.terminator, Terminator::Branch { .. })),
                guard
            );
        }
    }

    #[test]
    fn promotes_loop_state_but_preserves_address_taken_scalars() {
        let (mut mir, _) = lower_source(
            "fn bump(x:&mut i32){*x=*x+1;} fn main()->i32{
            let mut i=0;let mut x=0;
            while i<42 {i=i+1; bump(&mut x);}
            x
        }",
        );
        optimize(&mut mir);
        verify(&mir).unwrap();
        let f = &mir.functions[1];
        assert_eq!(
            f.blocks
                .iter()
                .flat_map(|b| &b.instructions)
                .filter(|inst| matches!(inst, Instruction::StackSlot { .. }))
                .count(),
            1
        );
        assert!(f.blocks.iter().any(|b| !b.parameters.is_empty()));
    }

    #[test]
    fn verifier_rejects_missing_bounds_checks_and_invalid_strides() {
        let (mir, _) = lower_source("fn get(s:&[i32], i:usize)->i32 {s[i]}");
        verify(&mir).unwrap();
        let mut unguarded = mir.clone();
        let entry = &mut unguarded.functions[0].blocks[0];
        let Terminator::Branch { then_block, .. } = entry.terminator else {
            unreachable!()
        };
        entry.terminator = Terminator::Goto {
            target: then_block,
            arguments: vec![],
        };
        let mut wrong_stride = mir;
        for inst in wrong_stride.functions[0]
            .blocks
            .iter_mut()
            .flat_map(|b| &mut b.instructions)
        {
            if let Instruction::IndexAddr { elem_size, .. } = inst {
                *elem_size = 8;
            }
        }
        for bad in [unguarded, wrong_stride] {
            assert!(verify(&bad).unwrap_err().iter().any(|e| e.code == "E3128"));
        }
    }

    #[test]
    fn dominance_agrees_with_path_removal_on_small_graphs() {
        // Exhaust every directed graph on three nodes, including disconnected cycles.
        for mask in 0..512 {
            let mut succ = vec![Vec::new(); 3];
            let mut pred = vec![Vec::new(); 3];
            for (a, outs) in succ.iter_mut().enumerate() {
                for (b, ins) in pred.iter_mut().enumerate() {
                    if mask & (1 << (3 * a + b)) != 0 {
                        outs.push(b);
                        ins.push(a);
                    }
                }
            }
            let dom = compute_dominators(0, &succ, &pred);
            let reachable = |removed: usize| {
                let mut seen = [false; 3];
                let mut queue = vec![0];
                while let Some(node) = queue.pop() {
                    if node != removed && !seen[node] {
                        seen[node] = true;
                        queue.extend(succ[node].iter().copied());
                    }
                }
                seen
            };
            let all = reachable(3);
            for a in 0..3 {
                let without = reachable(a);
                for b in 0..3 {
                    assert_eq!(dom.contains(a, b), all[b] && !without[b], "{mask} {a} {b}");
                }
            }
        }
    }

    #[test]
    fn lowers_nested_calls_to_ssa_values() {
        let (mir, _) = lower_source("fn id(x: i32) -> i32 { x } fn main() -> i32 { id(id(4)) }");
        assert_eq!(mir.functions.len(), 2);
        assert!(
            mir.functions[1].blocks[0]
                .instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::Call { .. }))
        );
        verify(&mir).unwrap();
    }

    #[test]
    fn constant_folding_rewrites_arithmetic_and_assignments() {
        let (mut mir, interner) = lower_source("fn main() -> i32 { let x = 20 + 22; x }");
        optimize(&mut mir);
        let text = PrettyPrinter::print(&mir, &interner);
        assert!(text.contains("const 42"));
        assert!(!text.contains(" = add "));
    }

    #[test]
    fn verifier_reports_missing_branch_targets() {
        let bad = MirProgram {
            functions: vec![MirFunction {
                def_id: DefId(0),
                name: steel_span::Symbol(0),
                parameters: Vec::new(),
                return_type: Type::Void,
                values: Vec::new(),
                blocks: vec![BasicBlock {
                    id: BlockId(0),
                    parameters: Vec::new(),
                    instructions: Vec::new(),
                    terminator: Terminator::Goto {
                        target: BlockId(99),
                        arguments: Vec::new(),
                    },
                }],
                entry: BlockId(0),
                span: Span::default(),
                intrinsic: None,
            }],
            ..MirProgram::default()
        };
        let errors = verify(&bad).unwrap_err();
        assert!(errors.iter().any(|error| error.code == "E3102"));
    }

    #[test]
    fn folding_does_not_remove_trapping_division() {
        let (mut mir, _) = lower_source("fn main() -> i32 { 1 / 0 }");
        optimize(&mut mir);
        assert!(
            mir.functions[0].blocks[0]
                .instructions
                .iter()
                .any(|instruction| matches!(
                    instruction,
                    Instruction::BinaryOp {
                        operator: BinaryOperator::Divide,
                        ..
                    }
                ))
        );
    }

    #[test]
    fn short_circuit_logic_uses_cfg_and_prunes_unreachable_calls() {
        let (mut mir, _) =
            lower_source("fn side() -> bool { true } fn main() -> bool { false && side() }");
        assert!(
            mir.functions[1]
                .blocks
                .iter()
                .any(|block| matches!(block.terminator, Terminator::Branch { .. }))
        );
        verify(&mir).unwrap();
        optimize(&mut mir);
        assert!(
            !mir.functions[1]
                .blocks
                .iter()
                .flat_map(|block| block.instructions.iter())
                .any(|instruction| matches!(instruction, Instruction::Call { .. }))
        );
        verify(&mir).unwrap();
    }
}
