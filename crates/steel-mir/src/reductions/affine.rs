//! For x <- a*x +/- term(i), a whole period is F(x) = A*x + B.
//! The first period runs normally. Its result gives B = F(x0) - A*x0.
//! Compose whole remaining periods by squaring F, then resume the original
//! loop for the tail. No arithmetic is reordered across observable effects.
use super::*;
use BinaryOperator::{Add, Divide, Equal, Multiply, Remainder, Subtract};

struct Builder<'a> {
    f: &'a mut MirFunction,
    at: usize,
    span: Span,
}

impl Builder<'_> {
    fn value(&mut self, ty: Type) -> ValueId {
        let id = ValueId(self.f.values.len() as u32);
        self.f.values.push(ty);
        id
    }
    fn append(&mut self, types: &[Type]) -> BlockId {
        let id = BlockId(self.f.blocks.len() as u32);
        let parameters = types.iter().map(|&ty| self.value(ty)).collect();
        self.f.blocks.push(BasicBlock {
            id,
            parameters,
            instructions: vec![],
            terminator: Terminator::Unreachable,
        });
        id
    }
    fn at(&mut self, id: BlockId) {
        self.at = id.0 as usize;
    }
    fn end(&mut self, term: Terminator) {
        self.f.blocks[self.at].terminator = term;
    }
    fn number(&mut self, n: i64, ty: Type) -> ValueId {
        let dst = self.value(ty);
        self.f.blocks[self.at]
            .instructions
            .push(Instruction::Constant {
                dst,
                value: Constant::Integer(n),
                span: self.span,
            });
        dst
    }
    fn bin(&mut self, operator: BinaryOperator, left: ValueId, right: ValueId) -> ValueId {
        let ty = if operator == Equal {
            Type::Bool
        } else {
            self.f.values[left.0 as usize]
        };
        let dst = self.value(ty);
        self.f.blocks[self.at]
            .instructions
            .push(Instruction::BinaryOp {
                dst,
                operator,
                left,
                right,
                span: self.span,
            });
        dst
    }
}

pub(super) fn apply(f: &mut MirFunction, p: Plan, a: i64) {
    let ty = p.update.ty;
    let power = match ty {
        Type::I32 => (a as i32).wrapping_pow(p.period as u32) as i64,
        Type::I64 => a.wrapping_pow(p.period as u32),
        Type::U8 => (a as u8).wrapping_pow(p.period as u32) as i64,
        _ => return,
    };
    if f.blocks.len() > u32::MAX as usize - 4 || f.values.len() > u32::MAX as usize - 32 {
        return;
    }
    let Some(index_ty) = value_type(f, p.counter) else {
        return;
    };
    let Terminator::Goto {
        target: header,
        arguments,
    } = f.blocks[p.latch].terminator.clone()
    else {
        return;
    };
    if arguments.len() != 2 {
        return;
    }
    let next = arguments[p.counter_pos];
    let first = arguments[1 - p.counter_pos];
    let mut b = Builder {
        f,
        at: p.latch,
        span: p.span,
    };
    let prepare = b.append(&[]);
    let repeat = b.append(&[index_ty, ty, ty, ty]);
    let double = b.append(&[]);
    let apply_odd = b.append(&[]);
    let period = b.number(p.period, index_ty);
    let first_done = b.bin(Equal, next, period);
    b.end(Terminator::Branch {
        condition: first_done,
        then_block: prepare,
        then_arguments: vec![],
        else_block: header,
        else_arguments: arguments,
    });

    b.at(prepare);
    let zero = b.number(0, index_ty);
    let one = b.number(1, index_ty);
    let two = b.number(2, index_ty);
    // Entering here proves limit >= period. Avoid limit + period overflow.
    let remaining = b.bin(Subtract, p.limit, period);
    let cycles = b.bin(Divide, remaining, period);
    let tail = b.bin(Remainder, p.limit, period);
    let resume = b.bin(Subtract, p.limit, tail);
    let factor = b.number(power, ty);
    let scaled = b.bin(Multiply, p.initial, factor);
    let offset = b.bin(Subtract, first, scaled);
    b.end(Terminator::Goto {
        target: repeat,
        arguments: vec![cycles, first, factor, offset],
    });

    b.at(repeat);
    let params = &b.f.blocks[b.at].parameters;
    let (q, x, m, k) = (params[0], params[1], params[2], params[3]);
    let done = b.bin(Equal, q, zero);
    let mut result = vec![x, x];
    result[p.counter_pos] = resume;
    b.end(Terminator::Branch {
        condition: done,
        then_block: header,
        then_arguments: result,
        else_block: double,
        else_arguments: vec![],
    });

    b.at(double);
    let half = b.bin(Divide, q, two);
    let low = b.bin(Remainder, q, two);
    let odd = b.bin(Equal, low, one);
    let squared = b.bin(Multiply, m, m);
    let product = b.bin(Multiply, m, k);
    let shift = b.bin(Add, product, k);
    b.end(Terminator::Branch {
        condition: odd,
        then_block: apply_odd,
        then_arguments: vec![],
        else_block: repeat,
        else_arguments: vec![half, x, squared, shift],
    });

    b.at(apply_odd);
    let product = b.bin(Multiply, x, m);
    let new_x = b.bin(Add, product, k);
    b.end(Terminator::Goto {
        target: repeat,
        arguments: vec![half, new_x, squared, shift],
    });
}
