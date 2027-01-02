//! Relocation-free x86-64 leaf functions. No prologue, calls, stack accesses
//! or nonvolatile register writes. Fall back to normal Cranelift lowering
//! whenever the plan doesn't fit the template or volatile register budget.
use super::{Action, Id, Limit, Node, Op, Plan};
use iced_x86::{IcedError, code_asm::*};

mod linear;
mod mixed;
mod periodic;
mod vector;

type Encoded<T> = Result<T, IcedError>;

#[cfg(windows)]
const INPUT: [AsmRegister64; 2] = [rcx, rdx];
#[cfg(not(windows))]
const INPUT: [AsmRegister64; 2] = [rdi, rsi];

#[cfg(windows)]
const INT: [AsmRegister32; WIDE.len()] = [ecx, edx, r8d, r9d];
#[cfg(not(windows))]
const INT: [AsmRegister32; WIDE.len()] = [edi, esi, edx, ecx, r8d, r9d];

#[cfg(windows)]
const WIDE: [AsmRegister64; 4] = [rcx, rdx, r8, r9];
#[cfg(not(windows))]
const WIDE: [AsmRegister64; 6] = [rdi, rsi, rdx, rcx, r8, r9];

pub(super) fn encode(plan: &Plan, avx2: bool) -> Encoded<Option<Vec<u8>>> {
    let mut a = CodeAssembler::new(64)?;
    let supported = match plan.action {
        Action::Vector { term, weight } if avx2 => vector::emit(&mut a, plan, term, weight)?,
        Action::Periodic {
            term,
            subtract,
            multiplier,
        } => periodic::emit(&mut a, plan, term, subtract, multiplier)?,
        Action::Stateful(root) => periodic::stateful(&mut a, plan, root)?,
        Action::Scalar(root) => {
            let mut budget = 12;
            if !expression(
                &mut a,
                plan,
                root,
                &[eax, r10d, r11d],
                [true; 2],
                &mut budget,
            )? {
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

// Apply the loop-invariant multiplier just once, including scalar tails.
fn scale_sum(a: &mut CodeAssembler, weight: i32) -> Encoded<()> {
    match weight {
        1 => Ok(()),
        -1 => a.neg(eax),
        2 => a.add(eax, eax),
        3 | 5 | 9 => a.lea(eax, ptr(rax + rax * (weight - 1))),
        _ => a.imul_3(eax, eax, weight),
    }
}

type ConditionalMove = fn(&mut CodeAssembler, AsmRegister32, AsmRegister32) -> Encoded<()>;

fn conditional_move(op: Op, when_true: bool) -> Option<ConditionalMove> {
    Some(match (op, when_true) {
        (Op::Less, true) | (Op::GreaterEqual, false) => CodeAssembler::cmovl,
        (Op::LessEqual, true) | (Op::Greater, false) => CodeAssembler::cmovle,
        (Op::Greater, true) | (Op::LessEqual, false) => CodeAssembler::cmovg,
        (Op::GreaterEqual, true) | (Op::Less, false) => CodeAssembler::cmovge,
        (Op::Equal, true) | (Op::NotEqual, false) => CodeAssembler::cmove,
        (Op::NotEqual, true) | (Op::Equal, false) => CodeAssembler::cmovne,
        _ => return None,
    })
}

// When x dies here and one arm is (x - y) or
// (x - y) - y, use SUB to produce both the difference and exactly the
// flags of CMP. Factor the last subtraction out of the selection so that
// nothing between SUB and CMOV clobbers flags. This works for signed
// overflow too, because signed CMOV tests SF and OF together.
fn difference_select(
    a: &mut CodeAssembler,
    p: &Plan,
    root: Id,
    disposable: [bool; 2],
) -> Encoded<bool> {
    let Some((c, yes, no)) = linear::Form::conditional(p, root) else {
        return Ok(false);
    };
    if yes == no {
        return yes.emit(a, eax);
    }
    let Node::Binary(op, l, r) = p.nodes[c] else {
        return Ok(false);
    };
    let (Node::Arg(i), Node::Arg(j)) = (&p.nodes[l], &p.nodes[r]) else {
        return Ok(false);
    };
    if i == j || *i >= INPUT.len() || *j >= INPUT.len() || !disposable[*i] {
        return Ok(false);
    }
    let (x, y) = (INT[*i], INT[*j]);
    let (wide_x, wide_y) = (INPUT[*i], INPUT[*j]);
    // Recognize x - k*y and a*x + b*y in either arm. The latter must
    // fit two address calculations, including the factored-out suffix.
    for (diff, other, when_true) in [(&yes, &no, true), (&no, &yes, false)] {
        let Some((1, k @ (-1 | -2))) = diff.pair(*i, *j) else {
            continue;
        };
        if diff.bias != 0 {
            continue;
        }
        let k = -k;
        let Some((sx, sy)) = other.pair(*i, *j) else {
            continue;
        };
        let bias = other.bias;
        let sy = sy.wrapping_add(k - 1);
        // x + s*(x + t*y) also covers coefficients s*t > 8.
        let scale_x = sx.wrapping_sub(1);
        let inner = [1, 2, 4, 8]
            .into_iter()
            .find(|&t| matches!(scale_x, 1 | 2 | 4 | 8) && scale_x * t == sy);
        let Some(cmov) = conditional_move(op, when_true) else {
            return Ok(false);
        };
        // Once the first LEA has consumed x, SUB can run before the
        // second LEA. The address calculation preserves the signed flags.
        if sy == 1 && matches!(sx, 1 | 2 | 4 | 8) {
            a.lea(eax, ptr(wide_y + wide_x * sx + bias))?;
            a.sub(x, y)?;
        } else if matches!(sx, 2 | 3 | 5 | 9) && matches!(sy, 1 | 2 | 4 | 8) {
            a.lea(eax, ptr(wide_x + wide_x * (sx - 1)))?;
            a.sub(x, y)?;
            a.lea(eax, ptr(rax + wide_y * sy + bias))?;
        } else if let Some(t) = inner {
            a.lea(eax, ptr(wide_x + wide_y * t))?;
            a.lea(eax, ptr(wide_x + rax * scale_x + bias))?;
            a.sub(x, y)?;
        } else if sx == 1 && matches!(sy, 1 | 2 | 4 | 8) {
            a.lea(eax, ptr(wide_x + wide_y * sy + bias))?;
            a.sub(x, y)?;
        } else {
            continue;
        }
        cmov(a, eax, x)?;
        if k == 2 {
            a.sub(eax, y)?;
        }
        return Ok(true);
    }
    Ok(false)
}

// A left subtree can reuse an input only if every operation still to
// execute will leave that input unread. Be conservative for a complex
// sibling. Only the first two arguments can be consumed by difference_select.
fn before_rhs(mut disposable: [bool; 2], rhs: &Node) -> [bool; 2] {
    match rhs {
        Node::Arg(i) => {
            if let Some(slot) = disposable.get_mut(*i) {
                *slot = false;
            }
        }
        Node::Const(_) => {}
        _ => return [false; 2],
    }
    disposable
}

// For commutative operations evaluate the complex operand into the
// destination. A remaining argument can usually be read in place.
fn complex_first(nodes: &[Node], l: Id, r: Id) -> (Id, Id) {
    if matches!(nodes[l], Node::Arg(_) | Node::Const(_))
        && !matches!(nodes[r], Node::Arg(_) | Node::Const(_))
    {
        (r, l)
    } else {
        (l, r)
    }
}

fn expression(
    a: &mut CodeAssembler,
    p: &Plan,
    id: Id,
    scratch: &[AsmRegister32],
    disposable: [bool; 2],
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
            if let Some(form) = linear::Form::collect(p, id)
                && form.emit(a, out)?
            {
                return Ok(true);
            }
            if out == eax && difference_select(a, p, id, disposable)? {
                return Ok(true);
            }
            // A shared pure subtree needs only one evaluation, even
            // when it contains a selection that consumes an argument.
            if l == r {
                if !expression(a, p, l, scratch, disposable, budget)? {
                    return Ok(false);
                }
                match op {
                    Op::Add => a.add(out, out)?,
                    Op::Subtract => a.xor(out, out)?,
                    _ => a.imul_2(out, out)?,
                }
                return Ok(true);
            }
            let (l, r) = if op == Op::Subtract {
                (l, r)
            } else {
                complex_first(&p.nodes, l, r)
            };
            if !expression(
                a,
                p,
                l,
                scratch,
                before_rhs(disposable, &p.nodes[r]),
                budget,
            )? {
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
                    _ if expression(a, p, r, rest, [false; 2], budget)? => rest[0],
                    _ => return Ok(false),
                };
                match op {
                    Op::Add => a.add(out, rhs)?,
                    Op::Subtract => a.sub(out, rhs)?,
                    _ => a.imul_2(out, rhs)?,
                }
            }
        }
        Node::Select(_, _, _) if out == eax && difference_select(a, p, id, disposable)? => {}
        Node::Select(c, t, f) => {
            // Reuse the actual compared values. Never compare the inputs
            // to a wrapping sum as a substitute for comparing the result.
            if let Some((op, l, r)) = super::extremum(&p.nodes, id) {
                if l == r {
                    return expression(a, p, l, scratch, disposable, budget);
                }
                // Start the flag dependency on the original arguments.
                // MOV leaves the signed comparison intact.
                if let (Node::Arg(i), Node::Arg(j)) = (&p.nodes[l], &p.nodes[r])
                    && let (Some(&x), Some(&y)) = (INT.get(*i), INT.get(*j))
                {
                    a.cmp(x, y)?;
                    a.mov(out, y)?;
                    if op == Op::Less {
                        a.cmovl(out, x)?;
                    } else {
                        a.cmovg(out, x)?;
                    }
                    return Ok(true);
                }
                let (l, r) = complex_first(&p.nodes, l, r);
                if !expression(
                    a,
                    p,
                    l,
                    scratch,
                    before_rhs(disposable, &p.nodes[r]),
                    budget,
                )? {
                    return Ok(false);
                }
                let rhs = match p.nodes[r] {
                    Node::Arg(i) if i < INT.len() => INT[i],
                    _ if expression(a, p, r, rest, [false; 2], budget)? => rest[0],
                    _ => return Ok(false),
                };
                a.cmp(out, rhs)?;
                if op == Op::Less {
                    a.cmovg(out, rhs)?;
                } else {
                    a.cmovl(out, rhs)?;
                }
                return Ok(true);
            }
            let Node::Binary(op, l, r) = p.nodes[c] else {
                return Ok(false);
            };
            let Node::Arg(i) = p.nodes[l] else {
                return Ok(false);
            };
            if i >= INT.len() || !expression(a, p, f, scratch, [false; 2], budget)? {
                return Ok(false);
            }
            let yes = match p.nodes[t] {
                Node::Arg(j) if j < INT.len() => INT[j],
                _ if expression(a, p, t, rest, [false; 2], budget)? => rest[0],
                _ => return Ok(false),
            };
            match p.nodes[r] {
                Node::Arg(j) if j < INT.len() => a.cmp(INT[i], INT[j])?,
                Node::Const(0) => a.test(INT[i], INT[i])?,
                Node::Const(n) => a.cmp(INT[i], n)?,
                _ => return Ok(false),
            }
            let Some(cmov) = conditional_move(op, true) else {
                return Ok(false);
            };
            cmov(a, out, yes)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
