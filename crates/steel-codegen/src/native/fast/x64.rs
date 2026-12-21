//! Relocation-free x86-64 leaf functions. No prologue, calls, stack accesses
//! or nonvolatile register writes. Fall back to normal Cranelift lowering
//! whenever the plan doesn't fit the template or volatile register budget.
use super::{Action, Id, Limit, Node, Op, Plan};
use iced_x86::{IcedError, code_asm::*};

mod mixed;
mod periodic;
mod vector;

type Encoded<T> = Result<T, IcedError>;

#[cfg(windows)]
const INPUT: [AsmRegister64; 2] = [rcx, rdx];
#[cfg(not(windows))]
const INPUT: [AsmRegister64; 2] = [rdi, rsi];

#[cfg(windows)]
const INT: [AsmRegister32; 4] = [ecx, edx, r8d, r9d];
#[cfg(not(windows))]
const INT: [AsmRegister32; 6] = [edi, esi, edx, ecx, r8d, r9d];

pub(super) fn encode(plan: &Plan, avx2: bool) -> Encoded<Option<Vec<u8>>> {
    let mut a = CodeAssembler::new(64)?;
    let supported = match plan.action {
        Action::Vector { term, subtract } if avx2 => vector::emit(&mut a, plan, term, subtract)?,
        Action::Periodic {
            term,
            subtract,
            multiplier,
        } => periodic::emit(&mut a, plan, term, subtract, multiplier)?,
        Action::Stateful(root) => periodic::stateful(&mut a, plan, root)?,
        Action::Scalar(root) => {
            let mut budget = 12;
            if !expression(&mut a, plan, root, &[eax, r10d, r11d], &mut budget)? {
                return Ok(None);
            }
            a.ret()?;
            true
        }
        Action::Vector { .. } => false,
    };
    if supported {
        Ok(Some(a.assemble(0)?))
    } else {
        Ok(None)
    }
}

// Arguments stay live in their original registers. Only the three
// disjoint temporaries below may ever be overwritten by a scalar tree.
fn expression(
    a: &mut CodeAssembler,
    p: &Plan,
    id: Id,
    scratch: &[AsmRegister32],
    budget: &mut usize,
) -> Encoded<bool> {
    let Some((&out, rest)) = scratch.split_first() else {
        return Ok(false);
    };
    if *budget == 0 {
        return Ok(false);
    }
    *budget -= 1;
    match p.nodes[id] {
        Node::Const(0) => a.xor(out, out)?,
        Node::Const(n) => a.mov(out, n)?,
        Node::Arg(i) if i < INT.len() => a.mov(out, INT[i])?,
        Node::Binary(op @ (Op::Add | Op::Subtract | Op::Multiply), l, r) => {
            if let Node::Arg(i) = p.nodes[l]
                && i < INPUT.len()
            {
                match (op, &p.nodes[r]) {
                    (Op::Add, Node::Arg(j)) if *j < INPUT.len() => {
                        a.lea(out, ptr(INPUT[i] + INPUT[*j]))?;
                        return Ok(true);
                    }
                    (Op::Add, Node::Const(n)) => {
                        a.lea(out, ptr(INPUT[i] + *n))?;
                        return Ok(true);
                    }
                    (Op::Multiply, Node::Const(scale)) => {
                        match *scale {
                            2 | 3 | 5 | 9 => {
                                let factor = if *scale == 2 { 1 } else { *scale - 1 };
                                a.lea(out, ptr(INPUT[i] + INPUT[i] * factor))?;
                            }
                            n => a.imul_3(out, INT[i], n)?,
                        }
                        return Ok(true);
                    }
                    _ => {}
                }
            }
            if !expression(a, p, l, scratch, budget)? {
                return Ok(false);
            }
            // x - 2*y needs no additional live scratch register when y
            // is already available. Both subtractions wrap in i32.
            if op == Op::Subtract
                && let Node::Binary(Op::Multiply, y, scale) = p.nodes[r]
                && let Node::Const(2) = p.nodes[scale]
                && let Node::Arg(i) = p.nodes[y]
                && let Some(&arg) = INT.get(i)
            {
                a.sub(out, arg)?;
                a.sub(out, arg)?;
                return Ok(true);
            }
            if let Node::Const(n) = p.nodes[r] {
                match op {
                    Op::Add => a.add(out, n)?,
                    Op::Subtract => a.sub(out, n)?,
                    _ => a.imul_3(out, out, n)?,
                }
            } else {
                let rhs = match p.nodes[r] {
                    Node::Arg(i) if i < INT.len() => INT[i],
                    _ if expression(a, p, r, rest, budget)? => rest[0],
                    _ => return Ok(false),
                };
                match op {
                    Op::Add => a.add(out, rhs)?,
                    Op::Subtract => a.sub(out, rhs)?,
                    _ => a.imul_2(out, rhs)?,
                }
            }
        }
        Node::Select(c, t, f) => {
            let Node::Binary(op, l, r) = p.nodes[c] else {
                return Ok(false);
            };
            let Node::Arg(i) = p.nodes[l] else {
                return Ok(false);
            };
            if i >= INT.len() || !expression(a, p, f, scratch, budget)? {
                return Ok(false);
            }
            let yes = match p.nodes[t] {
                Node::Arg(j) if j < INT.len() => INT[j],
                _ if expression(a, p, t, rest, budget)? => rest[0],
                _ => return Ok(false),
            };
            match p.nodes[r] {
                Node::Arg(j) if j < INT.len() => a.cmp(INT[i], INT[j])?,
                Node::Const(0) => a.test(INT[i], INT[i])?,
                Node::Const(n) => a.cmp(INT[i], n)?,
                _ => return Ok(false),
            }
            match op {
                Op::Less => a.cmovl(out, yes)?,
                Op::LessEqual => a.cmovle(out, yes)?,
                Op::Greater => a.cmovg(out, yes)?,
                Op::GreaterEqual => a.cmovge(out, yes)?,
                Op::Equal => a.cmove(out, yes)?,
                Op::NotEqual => a.cmovne(out, yes)?,
                _ => return Ok(false),
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
