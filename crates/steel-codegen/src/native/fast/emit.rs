//! Lower total integer expressions to Cranelift. SIMD loads are unaligned
//! and only occur in loops with a rounded-down, prechecked upper bound.
use super::*;
use cranelift_module::DataDescription;
use types::{I32, I32X4, I64};

type EmitResult<T> = Result<T, Box<Diagnostic>>;

struct Emitter<'a, 'b> {
    plan: &'a Plan,
    module: &'a mut ObjectModule,
    b: &'a mut FunctionBuilder<'b>,
    args: Vec<Value>,
    data: HashMap<usize, Value>,
    span: Span,
}

#[derive(Clone, Copy, Default)]
struct Inputs {
    residue: usize,
    acc: Option<Value>,
    byte_index: Option<Value>,
    vector: bool,
}

impl Plan {
    pub(in crate::native) fn emit(
        &self,
        context: &mut cranelift_codegen::Context,
        builder_context: &mut FunctionBuilderContext,
        module: &mut ObjectModule,
        span: Span,
    ) -> EmitResult<()> {
        let mut builder = FunctionBuilder::new(&mut context.func, builder_context);
        let start = builder.create_block();
        builder.append_block_params_for_function_params(start);
        builder.switch_to_block(start);
        let args = builder.block_params(start).to_vec();
        let mut e = Emitter {
            plan: self,
            module,
            b: &mut builder,
            args,
            data: HashMap::new(),
            span,
        };
        let result = e.lower()?;
        e.b.ins().return_(&[result]);
        builder.seal_all_blocks();
        builder.finalize(module.target_config());
        Ok(())
    }
}

impl Emitter<'_, '_> {
    fn bad(&self) -> Box<Diagnostic> {
        backend_error("E4015", "invalid native integer loop plan", self.span).into()
    }

    fn expr(&mut self, root: Id, inputs: Inputs) -> EmitResult<Value> {
        let mut memo = vec![None; self.plan.nodes.len()];
        self.eval(root, inputs, &mut memo)
    }

    fn eval(&mut self, id: Id, inputs: Inputs, memo: &mut [Option<Value>]) -> EmitResult<Value> {
        if let Some(value) = memo.get(id).copied().flatten() {
            return Ok(value);
        }
        let node = self.plan.nodes.get(id).ok_or_else(|| self.bad())?;
        let value = match *node {
            Node::Const(n) => self.b.ins().iconst(I32, n as i64),
            Node::Arg(i) => *self.args.get(i).ok_or_else(|| self.bad())?,
            Node::Acc => inputs.acc.ok_or_else(|| self.bad())?,
            Node::Cycle(ref items) => {
                let v = items
                    .get(inputs.residue % items.len())
                    .ok_or_else(|| self.bad())?;
                self.eval(*v, inputs, memo)?
            }
            Node::Read(i) => {
                let base = *self.data.get(&i).ok_or_else(|| self.bad())?;
                let index = inputs.byte_index.ok_or_else(|| self.bad())?;
                let ptr = self.b.ins().iadd(base, index);
                self.b.ins().load(
                    if inputs.vector { I32X4 } else { I32 },
                    MemFlagsData::new(),
                    ptr,
                    0,
                )
            }
            Node::Binary(op, l, r) => {
                let left = self.eval(l, inputs, memo)?;
                let right = self.eval(r, inputs, memo)?;
                match op {
                    Op::Add => self.b.ins().iadd(left, right),
                    Op::Subtract => self.b.ins().isub(left, right),
                    Op::Multiply => self.b.ins().imul(left, right),
                    _ => {
                        let cc = match op {
                            Op::Less => IntCC::SignedLessThan,
                            Op::LessEqual => IntCC::SignedLessThanOrEqual,
                            Op::Greater => IntCC::SignedGreaterThan,
                            Op::GreaterEqual => IntCC::SignedGreaterThanOrEqual,
                            Op::Equal => IntCC::Equal,
                            Op::NotEqual => IntCC::NotEqual,
                            _ => return Err(self.bad()),
                        };
                        self.b.ins().icmp(cc, left, right)
                    }
                }
            }
            Node::Select(c, t, f) => {
                let yes = self.eval(t, inputs, memo)?;
                let no = self.eval(f, inputs, memo)?;
                let mask = self.eval(c, inputs, memo)?;
                if inputs.vector && matches!(self.plan.nodes[f], Node::Const(0)) {
                    self.b.ins().band(mask, yes)
                } else if inputs.vector {
                    self.b.ins().bitselect(mask, yes, no)
                } else {
                    self.b.ins().select(mask, yes, no)
                }
            }
        };
        let value = if inputs.vector && matches!(node, Node::Const(_) | Node::Arg(_)) {
            self.b.ins().splat(I32X4, value)
        } else {
            value
        };
        memo[id] = Some(value);
        Ok(value)
    }

    fn lower(&mut self) -> EmitResult<Value> {
        if let Action::Scalar(id) = self.plan.action {
            return self.expr(id, Inputs::default());
        }
        let init = self.expr(
            self.plan.initial.ok_or_else(|| self.bad())?,
            Inputs::default(),
        )?;
        let limit = self.plan.limit.ok_or_else(|| self.bad())?;
        let n = match limit {
            Limit::Fixed(n) => self.b.ins().iconst(I64, n as i64),
            Limit::Arg(i) => *self.args.get(i).ok_or_else(|| self.bad())?,
            Limit::Len(i) => self.b.ins().load(I64, MemFlagsData::new(), self.args[i], 8),
        };
        if let Action::Vector { term, weight } = self.plan.action {
            // Every indexed slice is read unconditionally in the scalar body.
            // There are no intervening writes, calls or other trapping operations.
            for &i in &self.plan.checked {
                let descriptor = self.args[i];
                if limit != Limit::Len(i) {
                    let len = self.b.ins().load(I64, MemFlagsData::new(), descriptor, 8);
                    let short = self.b.ins().icmp(IntCC::UnsignedGreaterThan, n, len);
                    self.b.ins().trapnz(
                        short,
                        TrapCode::user(1).unwrap_or(TrapCode::INTEGER_OVERFLOW),
                    );
                }
            }
            if weight == 0 {
                return Ok(init);
            }
            for i in self.plan.data_inputs(term) {
                let base = self.b.ins().load(I64, MemFlagsData::new(), self.args[i], 0);
                self.data.insert(i, base);
            }
            let sum = self.vector(n, term)?;
            return Ok(match weight {
                1 => self.b.ins().iadd(init, sum),
                -1 => self.b.ins().isub(init, sum),
                _ => {
                    let factor = self.b.ins().iconst(I32, weight as i64);
                    let scaled = self.b.ins().imul(sum, factor);
                    self.b.ins().iadd(init, scaled)
                }
            });
        }
        let period = self.b.ins().iconst(I64, self.plan.period as i64);
        let q = self.b.ins().udiv(n, period);
        let tail = self.b.ins().urem(n, period);
        match self.plan.action {
            Action::Periodic {
                term,
                subtract,
                multiplier,
            } => {
                if let Some(prefixes) =
                    prefix::Prefixes::build(self.plan, term, subtract, multiplier)
                {
                    if multiplier != 1 {
                        return self.affine(q, tail, init, prefixes, multiplier);
                    }
                    return self.polynomial(n, q, tail, init, prefixes);
                }
                self.cyclic(q, tail, init, term, subtract, multiplier)
            }
            Action::Stateful(root) => self.stateful(q, tail, init, root),
            _ => Err(self.bad()),
        }
    }

    fn vector(&mut self, n: Value, term: Id) -> EmitResult<Value> {
        let zero = self.b.ins().iconst(I32, 0);
        let empty = self.b.ins().splat(I32X4, zero);
        let mut index = self.b.ins().iconst(I64, 0);
        let mut total = empty;

        // Four independent chains expose instruction-level parallelism. A
        // second loop handles the remaining complete vectors, then 0..3 scalars.
        for groups in [4usize, 1] {
            let lanes = 4 * groups as i64;
            let end = self.b.ins().band_imm_s(n, -lanes);
            let body = self.b.create_block();
            let done = self.b.create_block();
            let i = self.b.append_block_param(body, I64);
            let mut args = vec![BlockArg::Value(index)];
            let mut sums = Vec::new();
            for j in 0..groups {
                sums.push(self.b.append_block_param(body, I32X4));
                args.push(BlockArg::Value(if j == 0 { total } else { empty }));
            }
            let result = self.b.append_block_param(done, I32X4);
            let needed = self.b.ins().icmp(IntCC::UnsignedLessThan, index, end);
            self.b
                .ins()
                .brif(needed, body, &args, done, &[total.into()]);
            self.b.switch_to_block(body);
            let base = self.b.ins().ishl_imm_u(i, 2);
            let next = self.b.ins().iadd_imm_u(i, lanes);
            let mut next_args = vec![BlockArg::Value(next)];
            for (j, sum) in sums.iter_mut().enumerate() {
                let offset = self.b.ins().iadd_imm_u(base, 16 * j as i64);
                let v = self.expr(
                    term,
                    Inputs {
                        vector: true,
                        byte_index: Some(offset),
                        ..Inputs::default()
                    },
                )?;
                *sum = self.b.ins().iadd(*sum, v);
                next_args.push((*sum).into());
            }
            let more = self.b.ins().icmp(IntCC::UnsignedLessThan, next, end);
            let finish = self.b.create_block();
            self.b.ins().brif(more, body, &next_args, finish, &[]);
            self.b.switch_to_block(finish);
            if groups == 4 {
                sums[0] = self.b.ins().iadd(sums[0], sums[1]);
                sums[2] = self.b.ins().iadd(sums[2], sums[3]);
                sums[0] = self.b.ins().iadd(sums[0], sums[2]);
            }
            self.b.ins().jump(done, &[sums[0].into()]);
            self.b.switch_to_block(done);
            total = result;
            index = end;
        }
        // Within each vector add opposite pairs, then adjacent pairs.
        // The shuffle masks are byte offsets, preserving each i32 intact.
        let le = MemFlagsData::new().with_endianness(ir::Endianness::Little);
        for distance in [8u8, 4] {
            let order: Vec<u8> = (0..16).map(|i| i ^ distance).collect();
            let mask = self.b.func.dfg.immediates.push(order.into());
            let bytes = self.b.ins().bitcast(types::I8X16, le, total);
            let other = self.b.ins().shuffle(bytes, bytes, mask);
            let words = self.b.ins().bitcast(I32X4, le, other);
            total = self.b.ins().iadd(total, words);
        }
        let acc = self.b.ins().extractlane(total, 0);
        let tail = self.b.create_block();
        let done = self.b.create_block();
        let i = self.b.append_block_param(tail, I64);
        let x = self.b.append_block_param(tail, I32);
        let result = self.b.append_block_param(done, I32);
        let left = self.b.ins().icmp(IntCC::UnsignedLessThan, index, n);
        self.b
            .ins()
            .brif(left, tail, &[index.into(), acc.into()], done, &[acc.into()]);
        self.b.switch_to_block(tail);
        let byte_index = self.b.ins().ishl_imm_u(i, 2);
        let v = self.expr(
            term,
            Inputs {
                byte_index: Some(byte_index),
                ..Inputs::default()
            },
        )?;
        let out = self.b.ins().iadd(x, v);
        let next = self.b.ins().iadd_imm_u(i, 1);
        let more = self.b.ins().icmp(IntCC::UnsignedLessThan, next, n);
        self.b
            .ins()
            .brif(more, tail, &[next.into(), out.into()], done, &[out.into()]);
        self.b.switch_to_block(done);
        Ok(result)
    }

    fn cyclic(
        &mut self,
        q: Value,
        tail: Value,
        init: Value,
        term: Id,
        subtract: bool,
        multiplier: i32,
    ) -> EmitResult<Value> {
        let mut offset = self.b.ins().iconst(I32, 0);
        let mut prefix = offset;
        let mut factor = 1i32;
        let mut prefix_factor = self.b.ins().iconst(I32, 1);
        for i in 0..self.plan.period {
            let v = self.expr(
                term,
                Inputs {
                    residue: i,
                    ..Inputs::default()
                },
            )?;
            if multiplier != 1 {
                let a = self.b.ins().iconst(I32, multiplier as i64);
                offset = self.b.ins().imul(offset, a);
                factor = factor.wrapping_mul(multiplier);
            }
            offset = if subtract {
                self.b.ins().isub(offset, v)
            } else {
                self.b.ins().iadd(offset, v)
            };
            if i + 1 < self.plan.period {
                let take = self
                    .b
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedGreaterThan, tail, i as i64);
                prefix = self.b.ins().select(take, offset, prefix);
                if multiplier != 1 {
                    let a = self.b.ins().iconst(I32, factor as i64);
                    prefix_factor = self.b.ins().select(take, a, prefix_factor);
                }
            }
        }
        if multiplier == 1 {
            let count = self.b.ins().ireduce(I32, q);
            let full = self.b.ins().imul(count, offset);
            let x = self.b.ins().iadd(full, init);
            return Ok(self.b.ins().iadd(x, prefix));
        }
        let base = self.compose(q, init, factor, offset)?;
        let scaled = self.b.ins().imul(prefix_factor, base);
        Ok(self.b.ins().iadd(scaled, prefix))
    }

    fn static_data(&mut self, table: Vec<u8>) -> EmitResult<Value> {
        let mut data = DataDescription::new();
        data.define(table.into_boxed_slice());
        data.set_align(16);
        let error = |e: cranelift_module::ModuleError| {
            backend_error(
                "E4015",
                format!("cannot emit integer table: {e}"),
                self.span,
            )
        };
        let id = self
            .module
            .declare_anonymous_data(false, false)
            .map_err(error)?;
        self.module.define_data(id, &data).map_err(error)?;
        let gv = self.module.declare_data_in_func(id, self.b.func);
        Ok(self.b.ins().symbol_value(I64, gv))
    }

    // tail = n % period. All four words are within the selected row.
    fn prefix_row(
        &mut self,
        p: &prefix::Prefixes,
        tail: Value,
        multiplier: i32,
    ) -> EmitResult<Value> {
        let base = self.static_data(p.table(multiplier))?;
        let offset = self.b.ins().ishl_imm_u(tail, 4);
        Ok(self.b.ins().iadd(base, offset))
    }

    fn affine(
        &mut self,
        q: Value,
        tail: Value,
        init: Value,
        p: prefix::Prefixes,
        multiplier: i32,
    ) -> EmitResult<Value> {
        let row = self.prefix_row(&p, tail, multiplier)?;
        let input = p.arg.and_then(|i| self.args.get(i)).copied();
        let mut pair = None;
        for degree in (0..3).rev() {
            if pair.is_none() && p.full[degree] == 0 && p.rows.iter().all(|r| r[degree] == 0) {
                continue;
            }
            let whole = self.b.ins().iconst(I32, p.full[degree] as i64);
            let part = self
                .b
                .ins()
                .load(I32, MemFlagsData::new(), row, (4 * degree) as i32);
            pair = Some(if let Some((x, y)) = pair {
                let arg = input.ok_or_else(|| self.bad())?;
                let high = self.b.ins().imul(x, arg);
                let low = self.b.ins().imul(y, arg);
                (self.b.ins().iadd(high, whole), self.b.ins().iadd(low, part))
            } else {
                (whole, part)
            });
        }
        let zero = self.b.ins().iconst(I32, 0);
        let (offset, prefix) = pair.unwrap_or((zero, zero));
        let factor = multiplier.wrapping_pow(self.plan.period as u32);
        let x = self.compose(q, init, factor, offset)?;
        let scale = self.b.ins().load(I32, MemFlagsData::new(), row, 12);
        let value = self.b.ins().imul(x, scale);
        Ok(self.b.ins().iadd(value, prefix))
    }

    fn polynomial(
        &mut self,
        n: Value,
        q: Value,
        tail: Value,
        init: Value,
        p: prefix::Prefixes,
    ) -> EmitResult<Value> {
        let count = self.b.ins().ireduce(I32, q);
        let mut row = None;
        let mut result = None;
        for degree in (0..3).rev() {
            let full = p.full[degree];
            // If every term has the same coefficient, there are exactly n
            // copies of it. This also covers a zero coefficient.
            let step = p.rows[1][degree];
            let constant = p
                .rows
                .iter()
                .chain([&p.full])
                .enumerate()
                .all(|(i, t)| t[degree] == step.wrapping_mul(i as i32));
            if result.is_none() && constant && step == 0 {
                continue;
            }
            let value = if constant {
                let len = self.b.ins().ireduce(I32, n);
                self.b.ins().imul_imm_s(len, step as i64)
            } else {
                let mut nonzero = p.rows.iter().enumerate().filter(|(_, v)| v[degree] != 0);
                let prefix = match (nonzero.next(), nonzero.next()) {
                    (None, _) => self.b.ins().iconst(I32, 0),
                    (Some((i, v)), None) => {
                        let hit = self.b.ins().icmp_imm_u(IntCC::Equal, tail, i as i64);
                        let yes = self.b.ins().iconst(I32, v[degree] as i64);
                        let no = self.b.ins().iconst(I32, 0);
                        self.b.ins().select(hit, yes, no)
                    }
                    _ => {
                        let addr = if let Some(ptr) = row {
                            ptr
                        } else {
                            let ptr = self.prefix_row(&p, tail, 1)?;
                            row = Some(ptr);
                            ptr
                        };
                        self.b
                            .ins()
                            .load(I32, MemFlagsData::new(), addr, (4 * degree) as i32)
                    }
                };
                let total = self.b.ins().imul_imm_s(count, full as i64);
                self.b.ins().iadd(total, prefix)
            };
            result = Some(if let Some(previous) = result {
                let input = p
                    .arg
                    .and_then(|i| self.args.get(i))
                    .ok_or_else(|| self.bad())?;
                let scaled = self.b.ins().imul(previous, *input);
                self.b.ins().iadd(scaled, value)
            } else {
                value
            });
        }
        Ok(if let Some(delta) = result {
            self.b.ins().iadd(init, delta)
        } else {
            init
        })
    }

    // Each whole period maps x to factor*x + offset. For each hexadecimal
    // digit of q, precompute both coefficients of that many periods with
    // symbolic offset. Only the final multiplication needs the runtime offset.
    fn compose(
        &mut self,
        mut q: Value,
        mut x: Value,
        factor: i32,
        offset: Value,
    ) -> EmitResult<Value> {
        let table = coefficients(factor);
        let rows = table.len() / 128;
        let address = self.static_data(table)?;
        let done = self.b.create_block();
        let result = self.b.append_block_param(done, I32);
        for row in 0..rows {
            let step = self.b.create_block();
            self.b.ins().brif(q, step, &[], done, &[x.into()]);
            self.b.switch_to_block(step);
            // 16 pairs of i32 per row. Even the last load ends at byte 127.
            let digit = self.b.ins().band_imm_u(q, 15);
            let bytes = self.b.ins().ishl_imm_u(digit, 3);
            let ptr = self.b.ins().iadd(address, bytes);
            let start = (row * 128) as i32;
            let m = self.b.ins().load(I32, MemFlagsData::new(), ptr, start);
            let b = self.b.ins().load(I32, MemFlagsData::new(), ptr, start + 4);
            let scaled = self.b.ins().imul(x, m);
            let shift = self.b.ins().imul(offset, b);
            x = self.b.ins().iadd(scaled, shift);
            q = self.b.ins().ushr_imm_u(q, 4);
        }
        self.b.ins().jump(done, &[x.into()]);
        self.b.switch_to_block(done);
        Ok(result)
    }

    fn stateful(&mut self, q: Value, tail: Value, init: Value, root: Id) -> EmitResult<Value> {
        let body = self.b.create_block();
        let exit = self.b.create_block();
        let rounds = self.b.append_block_param(body, I64);
        let mut x = self.b.append_block_param(body, I32);
        let mut rest = self.b.append_block_param(exit, I32);
        self.b
            .ins()
            .brif(q, body, &[q.into(), init.into()], exit, &[init.into()]);
        self.b.switch_to_block(body);
        for residue in 0..self.plan.period {
            x = self.expr(
                root,
                Inputs {
                    residue,
                    acc: Some(x),
                    ..Inputs::default()
                },
            )?;
        }
        let next = self.b.ins().iadd_imm_s(rounds, -1);
        self.b
            .ins()
            .brif(next, body, &[next.into(), x.into()], exit, &[x.into()]);
        self.b.switch_to_block(exit);
        for residue in 0..self.plan.period - 1 {
            let update = self.expr(
                root,
                Inputs {
                    residue,
                    acc: Some(rest),
                    ..Inputs::default()
                },
            )?;
            let take = self
                .b
                .ins()
                .icmp_imm_u(IntCC::UnsignedGreaterThan, tail, residue as i64);
            rest = self.b.ins().select(take, update, rest);
        }
        Ok(rest)
    }
}

pub(super) fn coefficients(factor: i32) -> Vec<u8> {
    digit_table::<4>(factor)
}

// A digit d of weight w stores (factor^(d*w), S(d*w)), with S the
// geometric sum starting at 1. Keep enough rows for a full u64 count.
pub(super) fn digit_table<const BITS: u32>(factor: i32) -> Vec<u8> {
    let mut table = Vec::new();
    let (mut m, mut b) = (factor, 1i32);
    for _ in 0..64u32.div_ceil(BITS) {
        let (mut a, mut c) = (1i32, 0i32);
        for _ in 0..(1 << BITS) {
            table.extend_from_slice(&a.to_le_bytes());
            table.extend_from_slice(&c.to_le_bytes());
            a = a.wrapping_mul(m);
            c = c.wrapping_mul(m).wrapping_add(b);
        }
        (m, b) = (a, c);
        // Higher powers of the identity have no remaining effect.
        if (m, b) == (1, 0) {
            break;
        }
    }
    table
}
