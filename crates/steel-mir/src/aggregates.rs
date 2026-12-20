//! Lower aggregate values to typed memory operations and explicit CFG guards.
use super::*;
use steel_hir::{HirMatchArm, HirPatternKind, VariantId};

impl FunctionLowerer<'_> {
    pub(super) fn layout(&self, ty: Type) -> Option<(u32, u32)> {
        let t = self.typed;
        steel_types::layout_of(ty, t.pointer_width, &t.layouts, &t.enum_layouts, &t.arrays)
    }

    fn literal(&mut self, value: Constant, ty: Type, span: Span) -> ValueId {
        let dst = self.new_value(ty);
        self.emit(Instruction::Constant { dst, value, span });
        dst
    }

    fn binary(
        &mut self,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
        ty: Type,
        span: Span,
    ) -> ValueId {
        let dst = self.new_value(ty);
        self.emit(Instruction::BinaryOp {
            dst,
            operator,
            left,
            right,
            span,
        });
        dst
    }

    fn branch(&mut self, condition: ValueId, then_block: BlockId, else_block: BlockId) {
        self.terminate(Terminator::Branch {
            condition,
            then_block,
            else_block,
            then_arguments: vec![],
            else_arguments: vec![],
        });
    }

    fn guard(&mut self, op: BinaryOperator, left: ValueId, right: ValueId, span: Span) {
        let ok = self.binary(op, left, right, Type::Bool, span);
        let pass = self.add_block(vec![]);
        let trap = self.add_block(vec![]);
        self.branch(ok, pass, trap);
        self.switch_to(trap);
        self.terminate(Terminator::Unreachable);
        self.switch_to(pass);
    }

    pub(super) fn array_init(
        &mut self,
        elements: &[ExprId],
        ty: Type,
        span: Span,
    ) -> Option<ValueId> {
        let slot = self.stack_slot(ty, span)?;
        let elem = ty.element()?.resolve(&self.typed.arrays)?;
        let stride = self.layout(elem)?.0;
        for (i, &element) in elements.iter().enumerate() {
            let value = self.lower_expression(element)?;
            // Literal indices are statically within the checked array length.
            let offset = stride.checked_mul(u32::try_from(i).ok()?)?;
            let ptr = self.field_addr(slot, offset, elem, span);
            self.emit(Instruction::Store { ptr, value, span });
        }
        self.load(slot, ty, span)
    }

    fn sequence_base(&mut self, id: ExprId) -> Option<ValueId> {
        let ty = self.typed.expression_type(id)?;
        if matches!(ty, Type::Array { .. })
            && matches!(
                self.hir.expression(id)?.kind,
                HirExpressionKind::Local(_)
                    | HirExpressionKind::Field { .. }
                    | HirExpressionKind::Index { .. }
                    | HirExpressionKind::Deref { .. }
            )
        {
            self.lower_place(id)
        } else {
            self.lower_expression(id)
        }
    }

    fn sequence_len(&mut self, base: ValueId, ty: Type, span: Span) -> Option<ValueId> {
        match ty {
            Type::Array { len, .. } => Some(self.literal(
                Constant::Integer(i64::try_from(len).ok()?),
                Type::Usize,
                span,
            )),
            Type::Slice { .. } => {
                let dst = self.new_value(Type::Usize);
                self.emit(Instruction::SliceLen { dst, base, span });
                Some(dst)
            }
            _ => None,
        }
    }

    pub(super) fn length(&mut self, base: ExprId, span: Span) -> Option<ValueId> {
        let ty = self.typed.expression_type(base)?;
        let base = self.sequence_base(base)?;
        self.sequence_len(base, ty, span)
    }

    fn index_value(&mut self, id: ExprId, span: Span) -> Option<ValueId> {
        let index = self.lower_expression(id)?;
        if self.typed.expression_type(id)? == Type::I32 {
            let zero = self.literal(Constant::Integer(0), Type::I32, span);
            self.guard(BinaryOperator::GreaterEqual, index, zero, span);
            let dst = self.new_value(Type::Usize);
            self.emit(Instruction::IndexCast { dst, index, span });
            Some(dst)
        } else {
            Some(index)
        }
    }

    pub(super) fn index_addr(
        &mut self,
        base: ExprId,
        index: ExprId,
        span: Span,
    ) -> Option<ValueId> {
        let sequence = self.typed.expression_type(base)?;
        let ty = sequence.element()?.resolve(&self.typed.arrays)?;
        let elem_size = self.layout(ty)?.0;
        let base = self.sequence_base(base)?;
        let index = self.index_value(index, span)?;
        let len = self.sequence_len(base, sequence, span)?;
        self.guard(BinaryOperator::Less, index, len, span);
        let dst = self.new_value(Type::Address);
        self.emit(Instruction::IndexAddr {
            dst,
            base,
            index,
            elem_size,
            ty,
            span,
        });
        Some(dst)
    }

    pub(super) fn slice(
        &mut self,
        id: ExprId,
        start: Option<ExprId>,
        end: Option<ExprId>,
        ty: Type,
        span: Span,
    ) -> Option<ValueId> {
        let sequence = self.typed.expression_type(id)?;
        let elem = sequence.element()?.resolve(&self.typed.arrays)?;
        let elem_size = self.layout(elem)?.0;
        let base = self.sequence_base(id)?;
        let start = match start {
            Some(i) => self.index_value(i, span)?,
            None => self.literal(Constant::Integer(0), Type::Usize, span),
        };
        let end = match end {
            Some(i) => Some(self.index_value(i, span)?),
            None => None,
        };
        let len = self.sequence_len(base, sequence, span)?;
        let end = end.unwrap_or(len);
        self.guard(BinaryOperator::LessEqual, start, end, span);
        if end != len {
            self.guard(BinaryOperator::LessEqual, end, len, span);
        }
        let ptr = self.stack_slot(ty, span)?;
        self.emit(Instruction::SliceInit {
            ptr,
            base,
            start,
            end,
            elem_size,
            span,
        });
        self.load(ptr, ty, span)
    }

    fn variant_layout(&self, variant: VariantId) -> Option<(i64, Type, u32, Option<Type>)> {
        let id = self.hir.variant(variant)?.enum_id;
        let enum_def = self.hir.enum_def(id)?;
        let tag = enum_def.variants.iter().position(|&v| v == variant)?;
        let layout = self.typed.enum_layouts.get(id.0 as usize)?;
        let v = layout.variants.get(tag)?;
        let tag_ty = if layout.tag_size == 1 {
            Type::U8
        } else {
            Type::I32
        };
        Some((v.tag.into(), tag_ty, layout.payload_offset, v.payload))
    }

    pub(super) fn enum_init(
        &mut self,
        variant: VariantId,
        payload: Option<ExprId>,
        ty: Type,
        span: Span,
    ) -> Option<ValueId> {
        let (tag, tag_ty, offset, payload_ty) = self.variant_layout(variant)?;
        let slot = self.stack_slot(ty, span)?;
        let ptr = self.field_addr(slot, 0, tag_ty, span);
        let value = self.literal(Constant::Integer(tag), tag_ty, span);
        self.emit(Instruction::Store { ptr, value, span });
        if let Some(expr) = payload {
            let value = self.lower_expression(expr)?;
            let ptr = self.field_addr(slot, offset, payload_ty?, span);
            self.emit(Instruction::Store { ptr, value, span });
        }
        self.load(slot, ty, span)
    }

    pub(super) fn lower_match(
        &mut self,
        id: ExprId,
        arms: &[HirMatchArm],
        ty: Type,
        span: Span,
    ) -> Option<ValueId> {
        let subject = self.lower_expression(id)?;
        let subject_ty = self.typed.expression_type(id)?;
        let key = if let Type::Enum(e) = subject_ty {
            let tag_ty = if self.typed.enum_layouts.get(e.0 as usize)?.tag_size == 1 {
                Type::U8
            } else {
                Type::I32
            };
            let ptr = self.field_addr(subject, 0, tag_ty, span);
            self.load(ptr, tag_ty, span)?
        } else {
            subject
        };
        let result = self.result_parameter(ty);
        let merge = self.add_block(result.into_iter().collect());
        let mut reaches_merge = false;
        for arm in arms {
            let span = arm.pattern.span;
            let literal = match arm.pattern.kind {
                HirPatternKind::Variant { variant_id, .. } => {
                    let (tag, tag_ty, ..) = self.variant_layout(variant_id)?;
                    Some(self.literal(Constant::Integer(tag), tag_ty, span))
                }
                HirPatternKind::Integer(n) => {
                    Some(self.literal(Constant::Integer(n), subject_ty, span))
                }
                HirPatternKind::Boolean(b) => {
                    Some(self.literal(Constant::Boolean(b), Type::Bool, span))
                }
                HirPatternKind::Wildcard | HirPatternKind::Binding(_) => None,
            };
            let next = literal.map(|value| {
                let test = self.binary(BinaryOperator::Equal, key, value, Type::Bool, span);
                let hit = self.add_block(vec![]);
                let miss = self.add_block(vec![]);
                self.branch(test, hit, miss);
                self.switch_to(hit);
                miss
            });
            match arm.pattern.kind {
                HirPatternKind::Binding(local) => {
                    self.bind(local, subject, subject_ty, span, false)
                }
                HirPatternKind::Variant {
                    variant_id,
                    binding: Some(local),
                    ..
                } => {
                    let (_, _, offset, payload) = self.variant_layout(variant_id)?;
                    let payload = payload?;
                    let ptr = self.field_addr(subject, offset, payload, span);
                    let value = self.load(ptr, payload, span)?;
                    self.bind(local, value, payload, span, false);
                }
                _ => {}
            }
            let value = self.lower_expression(arm.body);
            if self.live {
                self.jump_result(merge, result.is_some(), value, arm.span);
                reaches_merge = true;
            }
            if let Some(next) = next {
                self.switch_to(next);
            } else {
                break;
            }
        }
        // A forged tag entering a function through the external ABI cannot select a payload.
        if self.live {
            self.terminate(Terminator::Unreachable);
        }
        self.switch_to(merge);
        self.live = reaches_merge;
        if self.live { result } else { None }
    }
}
