//! Bottom-up summaries for total, read-only functions. A Sum is an i32
//! constant plus a pointwise term reduced over one particular [0, len).
//! Only operations linear in the sums can move under that reduction.
use super::*;
use steel_hir::DefId;

pub(super) fn module_plans(p: &MirProgram) -> HashMap<DefId, Plan> {
    // One dependency per call site, one visit per ready function. Unknown
    // callees, effects and recursive components never unlock their callers.
    let mut callers: HashMap<DefId, Vec<usize>> = HashMap::new();
    let mut pending = vec![0; p.functions.len()];
    let mut ready = Vec::new();
    for (i, f) in p.functions.iter().enumerate() {
        if f.blocks.len() > 48 || f.values.len() > 512 {
            continue;
        }
        for inst in f.blocks.iter().flat_map(|b| &b.instructions) {
            if let Instruction::Call { callee, .. } = inst {
                pending[i] += 1;
                callers.entry(*callee).or_default().push(i);
            }
        }
        if pending[i] == 0 {
            ready.push(i);
        }
    }
    let mut plans = HashMap::new();
    while let Some(i) = ready.pop() {
        let f = &p.functions[i];
        let Some(plan) = analyze(f).or_else(|| compose(f, &plans)) else {
            continue;
        };
        plans.insert(f.def_id, plan);
        for &caller in callers.get(&f.def_id).into_iter().flatten() {
            pending[caller] -= 1;
            if pending[caller] == 0 {
                ready.push(caller);
            }
        }
    }
    plans
}

fn compose(f: &MirFunction, plans: &HashMap<DefId, Plan>) -> Option<Plan> {
    let [block] = f.blocks.as_slice() else {
        return None;
    };
    let mut a = setup(f)?;
    let mut calls = 8usize;
    for inst in &block.instructions {
        if let Instruction::Call {
            callee,
            arguments,
            dst: Some(dst),
            ..
        } = inst
        {
            calls = calls.checked_sub(1)?;
            let value = a.import(plans.get(callee)?, arguments)?;
            a.bind(*dst, value)?;
        } else {
            a.combine(inst, true)?;
        }
    }
    if calls == 8 {
        return None;
    }
    a.finish(block)
}

impl Analysis<'_> {
    fn intern(&mut self, node: Node) -> Option<Id> {
        let Sym::Expr(id) = self.node(node)? else {
            return None;
        };
        Some(id)
    }

    fn sum(&mut self, slice: usize, initial: i32, term: Id, subtract: bool) -> Option<Sym> {
        if self.checked.is_empty() {
            self.checked.push(slice);
        }
        if self.checked != [slice] {
            return None;
        }
        let term = if subtract {
            let zero = self.intern(Node::Const(0))?;
            self.intern(Node::Binary(Op::Subtract, zero, term))?
        } else {
            term
        };
        Some(Sym::Sum { initial, term })
    }

    // Remap formal arguments to actual values. Import only live nodes,
    // interning common loads and arithmetic across calls. Never substitute a
    // reduction result as a per-element value in another reduction.
    fn import(&mut self, p: &Plan, args: &[ValueId]) -> Option<Sym> {
        let (root, reduction) = match p.action {
            Action::Scalar(id) if p.checked.is_empty() => (id, None),
            Action::Vector { term, subtract } => {
                let Limit::Len(i) = p.limit? else { return None };
                let Sym::Slice(slice) = self.get(*args.get(i)?)? else {
                    return None;
                };
                if p.checked != [i] {
                    return None;
                }
                let Node::Const(initial) = p.nodes[p.initial?] else {
                    return None;
                };
                (term, Some((slice, initial, subtract)))
            }
            _ => return None,
        };
        let mut live = vec![false; root + 1];
        live[root] = true;
        for i in (0..=root).rev() {
            if !live[i] {
                continue;
            }
            match p.nodes[i] {
                Node::Binary(_, x, y) => {
                    live[x] = true;
                    live[y] = true;
                }
                Node::Select(c, x, y) => {
                    live[c] = true;
                    live[x] = true;
                    live[y] = true;
                }
                _ => {}
            }
        }
        let mut ids = vec![None; live.len()];
        for (i, used) in live.into_iter().enumerate() {
            if !used {
                continue;
            }
            ids[i] = Some(match p.nodes[i] {
                Node::Arg(n) => {
                    let Sym::Expr(v) = self.get(*args.get(n)?)? else {
                        return None;
                    };
                    v
                }
                Node::Const(v) => self.intern(Node::Const(v))?,
                Node::Read(n) if p.checked == [n] => self.intern(Node::Read(reduction?.0))?,
                Node::Binary(op, x, y) => self.intern(Node::Binary(op, ids[x]?, ids[y]?))?,
                Node::Select(c, x, y) => self.intern(Node::Select(ids[c]?, ids[x]?, ids[y]?))?,
                _ => return None,
            });
        }
        if let Some((slice, init, subtract)) = reduction {
            self.sum(slice, init, ids[root]?, subtract)
        } else {
            Some(Sym::Expr(ids[root]?))
        }
    }

    // Node identities already include actual parameter substitutions. The
    // descriptor checks live outside this DAG and survive cancellation.
    fn linear(&mut self, op: Op, x: Id, y: Id) -> Option<Id> {
        match (op, &self.nodes[x], &self.nodes[y]) {
            (_, _, Node::Const(0)) => Some(x),
            (Op::Add, Node::Const(0), _) => Some(y),
            (Op::Subtract, _, _) if x == y => self.intern(Node::Const(0)),
            (Op::Subtract, Node::Binary(Op::Add, a, b), _) if *a == y => Some(*b),
            (Op::Subtract, Node::Binary(Op::Add, a, b), _) if *b == y => Some(*a),
            (Op::Add, Node::Binary(Op::Subtract, a, b), _) if *b == y => Some(*a),
            (Op::Add, _, Node::Binary(Op::Subtract, a, b)) if *b == x => Some(*a),
            _ => self.intern(Node::Binary(op, x, y)),
        }
    }

    fn combine(&mut self, inst: &Instruction, entry: bool) -> Option<()> {
        if let Instruction::BinaryOp {
            dst,
            left,
            right,
            operator: op @ (Op::Add | Op::Subtract | Op::Multiply),
            ..
        } = *inst
        {
            let l = self.get(left)?;
            let r = self.get(right)?;
            if matches!(l, Sym::Sum { .. }) || matches!(r, Sym::Sum { .. }) {
                if op == Op::Multiply {
                    let (Sym::Sum { initial, term }, Sym::Expr(i)) =
                        (if matches!(l, Sym::Sum { .. }) {
                            (l, r)
                        } else {
                            (r, l)
                        })
                    else {
                        return None;
                    };
                    let Node::Const(factor) = self.nodes[i] else {
                        return None;
                    };
                    let term = self.intern(Node::Binary(Op::Multiply, term, i))?;
                    return self.bind(
                        dst,
                        Sym::Sum {
                            initial: initial.wrapping_mul(factor),
                            term,
                        },
                    );
                }
                let mut parts = |s| match s {
                    Sym::Sum { initial, term } => Some((initial, term)),
                    Sym::Expr(i) => {
                        let Node::Const(n) = self.nodes[i] else {
                            return None;
                        };
                        Some((n, self.intern(Node::Const(0))?))
                    }
                    _ => None,
                };
                let (a, x) = parts(l)?;
                let (b, y) = parts(r)?;
                let initial = if op == Op::Add {
                    a.wrapping_add(b)
                } else {
                    a.wrapping_sub(b)
                };
                let term = self.linear(op, x, y)?;
                return self.bind(dst, Sym::Sum { initial, term });
            }
        }
        self.instruction(inst, entry)
    }

    fn finish(mut self, block: &BasicBlock) -> Option<Plan> {
        let Terminator::Return(Some(result)) = block.terminator else {
            return None;
        };
        let (action, initial, limit) = match self.get(result)? {
            Sym::Sum { initial, term } => (
                Action::Vector {
                    term,
                    subtract: false,
                },
                Some(self.intern(Node::Const(initial))?),
                Some(Limit::Len(*self.checked.first()?)),
            ),
            Sym::Expr(id) if self.checked.is_empty() => (Action::Scalar(id), None, None),
            _ => return None,
        };
        Some(Plan {
            nodes: self.nodes,
            action,
            hot_len: None,
            initial,
            limit,
            checked: self.checked,
            period: 1,
        })
    }
}

// Prove both loops separately. The second header may carry the first sum
// unchanged, but arithmetic in walk() cannot use it. Only the exit combines
// the results, modulo 2^32. No second descriptor or changed bound is allowed.
pub(super) fn adjacent(f: &MirFunction) -> Option<Plan> {
    let mut a = setup(f)?;
    a.instructions(f.entry, true)?;
    let bridge = a.reduction(f.entry, None)?;
    let slice = *a.checked.first()?;
    a.instructions(bridge, false)?;
    let exit = a.reduction(bridge, Some(slice))?;
    let block = f.blocks.get(exit.0 as usize)?;
    for inst in &block.instructions {
        a.combine(inst, false)?;
    }
    a.finish(block)
}

impl Analysis<'_> {
    fn reduction(&mut self, before: BlockId, previous: Option<usize>) -> Option<BlockId> {
        let Terminator::Goto { target, arguments } =
            &self.f.blocks.get(before.0 as usize)?.terminator
        else {
            return None;
        };
        let h = self.f.blocks.get(target.0 as usize)?;
        if h.parameters.len() != 2 + usize::from(previous.is_some()) {
            return None;
        }
        let prior = self.symbols.clone();
        self.edge(*target, arguments)?;
        let mut idx = None;
        let mut init = None;
        for (i, &param) in h.parameters.iter().enumerate() {
            match self.get(param)? {
                Sym::Limit(Limit::Fixed(0)) => idx = Some(i),
                Sym::Expr(v) if self.f.values[param.0 as usize] == Type::I32 => {
                    let Node::Const(n) = self.nodes[v] else {
                        return None;
                    };
                    init = Some((i, n));
                }
                sum @ Sym::Sum { .. } if previous.is_some() => self.carried = Some((i, sum)),
                _ => return None,
            }
        }
        if self.carried.is_some() != previous.is_some() {
            return None;
        }
        let (pos, initial) = init?;
        self.header = Some(*target);
        self.index_pos = idx?;
        self.acc_pos = pos;
        self.checked.clear();
        self.branches = 0;
        let acc = self.intern(Node::Acc)?;
        self.bind(h.parameters[idx?], Sym::Index)?;
        self.bind(h.parameters[pos], Sym::Expr(acc))?;
        self.instructions(*target, false)?;
        let Terminator::Branch {
            condition,
            then_block,
            then_arguments,
            else_block,
            else_arguments,
        } = &h.terminator
        else {
            return None;
        };
        let Sym::Check(Limit::Len(slice)) = self.get(*condition)? else {
            return None;
        };
        if previous.is_some_and(|s| s != slice) {
            return None;
        }
        self.edge(*then_block, then_arguments)?;
        let root = self.walk(*then_block, false)?;
        let Node::Binary(op @ (Op::Add | Op::Subtract), l, term) = self.nodes[root] else {
            return None;
        };
        if l != acc || self.checked != [slice] {
            return None;
        }
        let mut dep = Vec::new();
        for n in &self.nodes {
            dep.push(match *n {
                Node::Acc | Node::Cycle(_) => true,
                Node::Binary(_, x, y) => dep[x] || dep[y],
                Node::Select(c, x, y) => dep[c] || dep[x] || dep[y],
                _ => false,
            });
        }
        if dep[term] {
            return None;
        }
        // Drop every transient SSA binding (including the old index), then
        // export only the final sum and any unchanged carried value.
        self.symbols = prior;
        let sum = self.sum(slice, initial, term, op == Op::Subtract)?;
        self.bind(h.parameters[pos], sum)?;
        if let Some((i, v)) = self.carried {
            self.bind(h.parameters[i], v)?;
        }
        self.edge(*else_block, else_arguments)?;
        Some(*else_block)
    }
}
