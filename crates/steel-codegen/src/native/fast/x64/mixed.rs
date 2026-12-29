//! AVX2 for independent integer expression trees. Schedule the shared DAG
//! once, then reuse it for full vectors, a masked in-bounds suffix, and
//! scalar inputs shorter than one vector.
use super::*;

#[derive(Clone, Copy)]
struct Reg(usize);
impl Reg {
    fn wide(self) -> AsmRegisterYmm {
        [ymm2, ymm3, ymm4, ymm5][self.0]
    }
    fn low(self) -> AsmRegisterXmm {
        [xmm2, xmm3, xmm4, xmm5][self.0]
    }
}

#[derive(Clone, Copy)]
enum Calc {
    Add,
    Sub,
    Mul,
    Gt,
    Eq,
    Min,
    Max,
}

enum Step {
    Read(AsmRegister64),
    FromMemory(Calc, Reg, Reg, AsmRegister64),
    Binary(Calc, Reg, Reg),
    Blend { mask: Reg, yes: Reg, no: Reg },
}

pub(super) struct Kernel {
    constants: Vec<(Reg, i32)>,
    arguments: Vec<(Reg, AsmRegister32)>,
    steps: Vec<(Reg, Step)>,
    output: Reg,
}

impl Kernel {
    pub(super) fn schedule(plan: &Plan, root: Id) -> Option<Self> {
        let nodes = plan.nodes.get(..=root)?;
        // IDs are in definition order. Descending traversal finds the
        // latest use of each live node, ignoring dead arms and assignments.
        let mut last = vec![None; nodes.len()];
        last[root] = Some(usize::MAX);
        for (i, node) in nodes.iter().enumerate().rev() {
            if last[i].is_none() {
                continue;
            }
            let mut depend = |id: Id| {
                last[id].get_or_insert(i);
            };
            match *node {
                Node::Binary(_, l, r) => {
                    depend(l);
                    depend(r);
                }
                Node::Select(c, t, f) => {
                    if super::super::extremum(nodes, i).is_none() {
                        depend(c);
                    }
                    depend(t);
                    depend(f);
                }
                Node::Read(s) if s < INPUT.len() && plan.checked.contains(&s) => {}
                Node::Arg(i) if i < INT.len() => {}
                Node::Const(_) => {}
                _ => return None,
            }
        }
        let mut constants = vec![];
        let mut arguments = vec![];
        let mut regs = vec![None; nodes.len()];
        let mut occupied = [None; 4];
        for (i, node) in nodes.iter().enumerate() {
            if last[i].is_none() || !matches!(node, Node::Arg(_) | Node::Const(_)) {
                continue;
            }
            let reg = Reg(occupied.iter().position(Option::is_none)?);
            regs[i] = Some(reg);
            occupied[reg.0] = Some(usize::MAX);
            match *node {
                Node::Arg(j) => arguments.push((reg, INT[j])),
                Node::Const(n) => constants.push((reg, n)),
                _ => return None,
            }
        }
        let mut steps: Vec<(Reg, Step)> = vec![];
        for (i, node) in nodes.iter().enumerate() {
            let Some(end) = last[i] else { continue };
            if regs[i].is_some() {
                continue;
            }
            if steps.len() >= 16 {
                return None;
            }
            let step = match *node {
                Node::Read(j) => Step::Read(INPUT[j]),
                Node::Binary(op, l, r) => {
                    // Negated predicates are implemented by reversing the
                    // blend, so the mask itself is always EQ or signed GT.
                    let (l, r) = (regs[l]?, regs[r]?);
                    match op {
                        Op::Add => Step::Binary(Calc::Add, l, r),
                        Op::Subtract => Step::Binary(Calc::Sub, l, r),
                        Op::Multiply => Step::Binary(Calc::Mul, l, r),
                        Op::Greater | Op::LessEqual => Step::Binary(Calc::Gt, l, r),
                        Op::Less | Op::GreaterEqual => Step::Binary(Calc::Gt, r, l),
                        Op::Equal | Op::NotEqual => Step::Binary(Calc::Eq, l, r),
                        _ => return None,
                    }
                }
                Node::Select(c, t, f) => {
                    let Node::Binary(op, ..) = nodes[c] else {
                        return None;
                    };
                    if let Some((order, ..)) = super::super::extremum(nodes, i) {
                        let op = if order == Op::Less {
                            Calc::Min
                        } else {
                            Calc::Max
                        };
                        Step::Binary(op, regs[t]?, regs[f]?)
                    } else {
                        let (t, f) =
                            if matches!(op, Op::LessEqual | Op::GreaterEqual | Op::NotEqual) {
                                (f, t)
                            } else {
                                (t, f)
                            };
                        Step::Blend {
                            mask: regs[c]?,
                            yes: regs[t]?,
                            no: regs[f]?,
                        }
                    }
                }
                _ => return None,
            };
            // The previous live step may be a read even if dead DAG nodes
            // separate it from its consumer. A memory operand is valid only
            // if this instruction consumes the final use of the register.
            let step = match (&step, steps.last()) {
                (&Step::Binary(op, l, r), Some(&(src, Step::Read(base))))
                    if src.0 == r.0 && l.0 != r.0 && occupied[r.0] == Some(i) =>
                {
                    steps.pop();
                    Step::FromMemory(op, l, r, base)
                }
                _ => step,
            };
            // VEX reads all operands before writing the result. Reuse a
            // register at its last use. Exhaustion falls back to Cranelift.
            let reg = Reg(occupied
                .iter()
                .position(|until| until.is_none_or(|u| u <= i))?);
            regs[i] = Some(reg);
            occupied[reg.0] = Some(end);
            steps.push((reg, step));
        }
        Some(Self {
            constants,
            arguments,
            steps,
            output: regs[root]?,
        })
    }

    pub(super) fn setup(&self, a: &mut CodeAssembler) -> Encoded<()> {
        for &(out, source) in &self.arguments {
            a.vmovd(out.low(), source)?;
            a.vpbroadcastd(out.wide(), out.low())?;
        }
        for &(out, value) in &self.constants {
            if value == 0 {
                a.vpxor(out.wide(), out.wide(), out.wide())?;
            } else {
                a.mov(eax, value)?;
                a.vmovd(out.low(), eax)?;
                a.vpbroadcastd(out.wide(), out.low())?;
            }
        }
        Ok(())
    }

    fn evaluate(&self, a: &mut CodeAssembler, disp: i32, scalar: bool) -> Encoded<()> {
        for (dest, step) in &self.steps {
            let out = dest.wide();
            match *step {
                Step::Read(base) if scalar => a.vmovd(dest.low(), dword_ptr(base + r9 * 4))?,
                Step::Read(base) => a.vmovdqu(out, ymmword_ptr(base + r9 * 4 + disp))?,
                Step::Binary(op, l, r) | Step::FromMemory(op, l, r, _) => {
                    let left = l.wide();
                    // iced-x86 exposes different operand types for memory and registers.
                    macro_rules! apply {
                        ($rhs:expr) => {
                            match op {
                                Calc::Add => a.vpaddd(out, left, $rhs)?,
                                Calc::Sub => a.vpsubd(out, left, $rhs)?,
                                Calc::Mul => a.vpmulld(out, left, $rhs)?,
                                Calc::Gt => a.vpcmpgtd(out, left, $rhs)?,
                                Calc::Eq => a.vpcmpeqd(out, left, $rhs)?,
                                Calc::Min => a.vpminsd(out, left, $rhs)?,
                                Calc::Max => a.vpmaxsd(out, left, $rhs)?,
                            }
                        };
                    }
                    if let Step::FromMemory(_, _, _, base) = *step {
                        if !scalar {
                            apply!(ymmword_ptr(base + r9 * 4 + disp));
                            continue;
                        }
                        // A vector memory operand would overread short inputs.
                        a.vmovd(r.low(), dword_ptr(base + r9 * 4))?;
                    }
                    apply!(r.wide());
                }
                Step::Blend { mask, yes, no } => {
                    a.vpblendvb(out, no.wide(), yes.wide(), mask.wide())?
                }
            }
        }
        Ok(())
    }

    pub(super) fn emit(&self, a: &mut CodeAssembler, weight: i32, hot: Option<i32>) -> Encoded<()> {
        let mut pair = a.create_label();
        let mut partial = a.create_label();
        let mut lanes = a.create_label();
        let mut reduce = a.create_label();
        let mut tail = a.create_label();
        let mut done = a.create_label();
        a.xor(r9d, r9d)?;
        a.vpxor(ymm0, ymm0, ymm0)?;
        a.vpxor(ymm1, ymm1, ymm1)?;
        if let Some(n) = hot.filter(|&n| (8..=32).contains(&n) && n % 8 == 0) {
            let mut general = a.create_label();
            a.cmp(r8, n)?;
            a.jne(general)?;
            for i in 0..n / 8 {
                self.evaluate(a, 32 * i, false)?;
                a.vpaddd(ymm0, ymm0, self.output.wide())?;
            }
            a.jmp(reduce)?;
            a.set_label(&mut general)?;
        }
        let emit_pair = |a: &mut CodeAssembler, disp: i32| -> Encoded<()> {
            self.evaluate(a, disp, false)?;
            a.vpaddd(ymm0, ymm0, self.output.wide())?;
            self.evaluate(a, disp + 32, false)?;
            a.vpaddd(ymm1, ymm1, self.output.wide())
        };
        let mut merge = a.create_label();
        // Small schedules can amortize loop overhead over eight vectors.
        // r10 is the checked end rounded down to a multiple of 64 elements.
        // r9 addresses the midpoint, keeping every displacement in i8.
        a.mov(r10, r8)?;
        if self.steps.len() <= 8 {
            let mut remainder = a.create_label();
            let mut batch = a.create_label();
            a.and(r10, -64)?;
            a.je(remainder)?;
            a.mov(r9d, 32)?;
            a.set_label(&mut batch)?;
            for d in [-128, -64, 0, 64] {
                emit_pair(a, d)?;
            }
            a.add(r9, 64)?;
            a.cmp(r9, r10)?;
            a.jb(batch)?;
            // The last midpoint is end-32, the next would be end+32.
            // Resume at the exclusive end before handling any tail.
            a.mov(r9, r10)?;
            a.cmp(r9, r8)?;
            a.je(merge)?;
            a.set_label(&mut remainder)?;
            a.mov(r10, r8)?;
        }
        // At most three pairs remain after the wide loop. Larger schedules
        // use just this compact loop for all their pairs.
        a.and(r10, -16)?;
        a.cmp(r9, r10)?;
        a.je(merge)?;
        a.set_label(&mut pair)?;
        a.add(r9, 16)?;
        emit_pair(a, -64)?;
        a.cmp(r9, r10)?;
        a.jb(pair)?;
        a.set_label(&mut merge)?;
        a.vpaddd(ymm0, ymm0, ymm1)?;
        a.test(r8b, 8)?;
        a.je(partial)?;
        self.evaluate(a, 0, false)?;
        a.vpaddd(ymm0, ymm0, self.output.wide())?;
        a.add(r9, 8)?;
        a.set_label(&mut partial)?;
        a.cmp(r9, r8)?;
        a.je(reduce)?;
        // No whole vector means n < 8. Only the low scalar lane counts.
        a.test(r9, r9)?;
        a.je(tail)?;
        // Reload [n-8,n) in every stream and drop the 8-(n-r9)
        // previously counted lanes *after* evaluating the expression.
        // Masking inputs instead would retain biases from constants.
        a.sub(r9d, r8d)?;
        a.lea(r10d, ptr(r9 + 8))?;
        a.lea(r9, ptr(r8 - 8))?;
        self.evaluate(a, 0, false)?;
        a.vmovd(xmm1, r10d)?;
        a.vpbroadcastd(ymm1, xmm1)?;
        a.vpcmpgtd(ymm1, ymm1, ymmword_ptr(lanes))?;
        a.vpandn(ymm1, ymm1, self.output.wide())?;
        a.vpaddd(ymm0, ymm0, ymm1)?;
        a.set_label(&mut reduce)?;
        a.vextracti128(xmm1, ymm0, 1)?;
        a.vpaddd(xmm0, xmm0, xmm1)?;
        for order in [0x4e, 0xb1] {
            a.vpshufd(xmm1, xmm0, order)?;
            a.vpaddd(xmm0, xmm0, xmm1)?;
        }
        a.set_label(&mut done)?;
        a.vmovd(eax, xmm0)?;
        a.vzeroupper()?;
        scale_sum(a, weight)?;
        a.add(eax, r11d)?;
        a.ret()?;
        a.set_label(&mut tail)?;
        self.evaluate(a, 0, true)?;
        // Only the low lane survives, including for broadcast constants.
        a.vpaddd(xmm0, xmm0, self.output.low())?;
        a.inc(r9)?;
        a.cmp(r9, r8)?;
        a.jb(tail)?;
        a.jmp(done)?;
        a.set_label(&mut lanes)?;
        a.dd(&[0, 1, 2, 3, 4, 5, 6, 7])
    }
}
