//! Lower floating remainder to a private, target-independent helper.

use steel_ast::{BinaryOperator as Binary, UnaryOperator};
use steel_hir::DefId;
use steel_mir::{
    BasicBlock, BlockId, Constant, Instruction, MirFunction, MirProgram, Terminator, ValueId,
};
use steel_span::{Diagnostic, Interner, Span, Symbol};
use steel_types::Type;

use crate::backend_error;

pub(super) fn lower(
    program: &MirProgram,
    interner: &Interner,
) -> Result<Option<(MirProgram, Interner, DefId)>, Vec<Diagnostic>> {
    let span = program.functions.iter().find_map(|function| {
        function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .find_map(|instruction| match instruction {
                Instruction::BinaryOp {
                    operator: Binary::Remainder,
                    left,
                    span,
                    ..
                } if function.values.get(left.0 as usize) == Some(&Type::F64) => Some(*span),
                _ => None,
            })
    });
    let Some(span) = span else { return Ok(None) };
    let id = DefId(u32::try_from(program.functions.len()).map_err(|_| {
        vec![backend_error(
            "E4012",
            "too many functions for floating remainder",
            span,
        )]
    })?);
    let mut names = interner.clone();
    let mut name = "__steel_f64_remainder".to_owned();
    while program
        .functions
        .iter()
        .any(|function| interner.resolve(function.name) == Some(&name))
    {
        name.push('_');
    }
    let symbol = names.intern(&name);
    let mut lowered = program.clone();
    for function in &mut lowered.functions {
        for block in &mut function.blocks {
            for instruction in &mut block.instructions {
                if let Instruction::BinaryOp {
                    dst,
                    operator: Binary::Remainder,
                    left,
                    right,
                    span,
                } = instruction
                {
                    if function.values.get(left.0 as usize) == Some(&Type::F64) {
                        *instruction = Instruction::Call {
                            dst: Some(*dst),
                            callee: id,
                            arguments: vec![*left, *right],
                            span: *span,
                        };
                    }
                }
            }
        }
    }
    lowered.functions.push(helper(id, symbol, span));
    steel_mir::verify(&lowered)?;
    Ok(Some((lowered, names, id)))
}

struct Builder {
    values: Vec<Type>,
    blocks: Vec<BasicBlock>,
    span: Span,
}

impl Builder {
    fn value(&mut self, ty: Type) -> ValueId {
        let id = ValueId(self.values.len() as u32);
        self.values.push(ty);
        id
    }

    fn constant(&mut self, value: f64) -> (ValueId, Instruction) {
        let dst = self.value(Type::F64);
        (
            dst,
            Instruction::Constant {
                dst,
                value: Constant::FloatBits(value.to_bits()),
                span: self.span,
            },
        )
    }

    fn binary(
        &mut self,
        operator: Binary,
        left: ValueId,
        right: ValueId,
        ty: Type,
    ) -> (ValueId, Instruction) {
        let dst = self.value(ty);
        (
            dst,
            Instruction::BinaryOp {
                dst,
                operator,
                left,
                right,
                span: self.span,
            },
        )
    }

    fn negate(&mut self, operand: ValueId) -> (ValueId, Instruction) {
        let dst = self.value(Type::F64);
        (
            dst,
            Instruction::UnaryOp {
                dst,
                operator: UnaryOperator::Negate,
                operand,
                span: self.span,
            },
        )
    }

    fn block(
        &mut self,
        parameters: Vec<ValueId>,
        instructions: Vec<Instruction>,
        terminator: Terminator,
    ) {
        self.blocks.push(BasicBlock {
            id: BlockId(self.blocks.len() as u32),
            parameters,
            instructions,
            terminator,
        });
    }
}

fn jump(target: u32, arguments: &[ValueId]) -> Terminator {
    Terminator::Goto {
        target: BlockId(target),
        arguments: arguments.to_vec(),
    }
}

fn branch(condition: ValueId, then_block: u32, else_block: u32) -> Terminator {
    branch_args(condition, then_block, &[], else_block, &[])
}

fn branch_args(
    condition: ValueId,
    then_block: u32,
    then_arguments: &[ValueId],
    else_block: u32,
    else_arguments: &[ValueId],
) -> Terminator {
    Terminator::Branch {
        condition,
        then_block: BlockId(then_block),
        then_arguments: then_arguments.to_vec(),
        else_block: BlockId(else_block),
        else_arguments: else_arguments.to_vec(),
    }
}

// Scale the positive divisor by powers of two, then subtract from largest to
// smallest. The subtraction test avoids overflow and preserves subnormals.
fn helper(id: DefId, name: Symbol, span: Span) -> MirFunction {
    let mut b = Builder {
        values: Vec::new(),
        blocks: Vec::new(),
        span,
    };
    let x = b.value(Type::F64);
    let y = b.value(Type::F64);
    let (zero, zero_inst) = b.constant(0.0);
    let (half, half_inst) = b.constant(0.5);
    let (two, two_inst) = b.constant(2.0);
    let (infinity, infinity_inst) = b.constant(f64::INFINITY);
    let (x_nan, x_nan_inst) = b.binary(Binary::NotEqual, x, x, Type::Bool);
    b.block(
        vec![x, y],
        vec![zero_inst, half_inst, two_inst, infinity_inst, x_nan_inst],
        branch(x_nan, 1, 2),
    );

    let (nan, nan_inst) = b.binary(Binary::Add, x, y, Type::F64);
    b.block(vec![], vec![nan_inst], Terminator::Return(Some(nan))); // bb1
    let (y_nan, y_nan_inst) = b.binary(Binary::NotEqual, y, y, Type::Bool);
    b.block(vec![], vec![y_nan_inst], branch(y_nan, 1, 3)); // bb2
    let (y_zero, y_zero_inst) = b.binary(Binary::Equal, y, zero, Type::Bool);
    b.block(vec![], vec![y_zero_inst], branch(y_zero, 4, 5)); // bb3
    let (invalid, invalid_inst) = b.constant(f64::NAN);
    b.block(
        vec![],
        vec![invalid_inst],
        Terminator::Return(Some(invalid)),
    ); // bb4

    let (x_negative, x_negative_inst) = b.binary(Binary::Less, x, zero, Type::Bool);
    let (y_negative, y_negative_inst) = b.binary(Binary::Less, y, zero, Type::Bool);
    b.block(
        vec![],
        vec![x_negative_inst, y_negative_inst],
        branch(x_negative, 6, 7),
    ); // bb5
    let (negative_x, negative_x_inst) = b.negate(x);
    b.block(vec![], vec![negative_x_inst], jump(8, &[negative_x])); // bb6
    b.block(vec![], vec![], jump(8, &[x])); // bb7
    let magnitude = b.value(Type::F64);
    b.block(vec![magnitude], vec![], branch(y_negative, 9, 10)); // bb8
    let (negative_y, negative_y_inst) = b.negate(y);
    b.block(vec![], vec![negative_y_inst], jump(11, &[negative_y])); // bb9
    b.block(vec![], vec![], jump(11, &[y])); // bb10
    let divisor = b.value(Type::F64);
    let (infinite, infinite_inst) = b.binary(Binary::Equal, magnitude, infinity, Type::Bool);
    b.block(vec![divisor], vec![infinite_inst], branch(infinite, 4, 12)); // bb11
    let (small, small_inst) = b.binary(Binary::Less, magnitude, divisor, Type::Bool);
    b.block(
        vec![],
        vec![small_inst],
        branch_args(small, 13, &[], 14, &[divisor]),
    ); // bb12
    b.block(vec![], vec![], Terminator::Return(Some(x))); // bb13

    let scale = b.value(Type::F64);
    let (difference, difference_inst) = b.binary(Binary::Subtract, magnitude, scale, Type::F64);
    let (can_double, can_double_inst) = b.binary(Binary::LessEqual, scale, difference, Type::Bool);
    b.block(
        vec![scale],
        vec![difference_inst, can_double_inst],
        branch_args(can_double, 15, &[], 16, &[magnitude, scale]),
    ); // bb14
    let (doubled, doubled_inst) = b.binary(Binary::Multiply, scale, two, Type::F64);
    b.block(vec![], vec![doubled_inst], jump(14, &[doubled])); // bb15
    let remainder = b.value(Type::F64);
    let current = b.value(Type::F64);
    let (keep_going, keep_going_inst) =
        b.binary(Binary::GreaterEqual, current, divisor, Type::Bool);
    b.block(
        vec![remainder, current],
        vec![keep_going_inst],
        branch_args(keep_going, 17, &[], 19, &[remainder]),
    ); // bb16
    let (subtract, subtract_inst) = b.binary(Binary::GreaterEqual, remainder, current, Type::Bool);
    b.block(
        vec![],
        vec![subtract_inst],
        branch_args(subtract, 18, &[], 20, &[remainder]),
    ); // bb17
    let (reduced, reduced_inst) = b.binary(Binary::Subtract, remainder, current, Type::F64);
    b.block(vec![], vec![reduced_inst], jump(20, &[reduced])); // bb18
    let result = b.value(Type::F64);
    b.block(vec![result], vec![], branch(x_negative, 21, 22)); // bb19
    let next_remainder = b.value(Type::F64);
    let (smaller, smaller_inst) = b.binary(Binary::Multiply, current, half, Type::F64);
    b.block(
        vec![next_remainder],
        vec![smaller_inst],
        jump(16, &[next_remainder, smaller]),
    ); // bb20
    let (signed, signed_inst) = b.negate(result);
    b.block(vec![], vec![signed_inst], Terminator::Return(Some(signed))); // bb21
    b.block(vec![], vec![], Terminator::Return(Some(result))); // bb22

    MirFunction {
        def_id: id,
        name,
        parameters: vec![x, y],
        return_type: Type::F64,
        values: b.values,
        blocks: b.blocks,
        entry: BlockId(0),
        span,
        intrinsic: None,
    }
}
