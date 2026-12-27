//! Bottom-up summaries for total, read-only functions. A Sum is an i32
//! constant plus a pointwise term reduced over one particular [0, n).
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
    // Preserve expanded terms until every caller has had the chance
    // to cancel or combine them. Factor only the final local schedules.
    for plan in plans.values_mut() {
        plan.simplify_reduction();
    }
    plans
}

impl Plan {
    fn live_nodes(&self, root: Id) -> Vec<bool> {
        let mut live = vec![false; root + 1];
        live[root] = true;
        for i in (0..=root).rev() {
            if !live[i] {
                continue;
            }
            match self.nodes[i] {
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
        live
    }

    // Bounds checks include all original reads. Materialize data pointers
    // only for operands still needed by the final expression.
    pub(super) fn data_inputs(&self, term: Id) -> impl Iterator<Item = usize> + '_ {
        let live = self.live_nodes(term);
        self.checked.iter().copied().filter(move |&arg| {
            self.nodes
                .iter()
                .zip(&live)
                .any(|(node, &used)| used && *node == Node::Read(arg))
        })
    }

    // x*y +/- x*z = x*(y +/- z). A doubled product introduced while
    // collecting coefficients can double the other operand instead.
    fn simplify_reduction(&mut self) {
        let Action::Vector { term, .. } = &mut self.action else {
            return;
        };
        let Node::Binary(op @ (Op::Add | Op::Subtract), l, r) = self.nodes[*term] else {
            return;
        };
        if op == Op::Add
            && let Some((first, x, y)) = extremum(&self.nodes, l)
            && let Some((second, p, q)) = extremum(&self.nodes, r)
            && first != second
            && ((x, y) == (p, q) || (x, y) == (q, p))
            && self.nodes.len() < 96
        {
            *term = self.nodes.len();
            self.nodes.push(Node::Binary(Op::Add, x, y));
            return;
        }
        let product = |id: Id| {
            let (id, double) = match self.nodes[id] {
                Node::Binary(Op::Add, x, y) if x == y => (x, true),
                _ => (id, false),
            };
            match self.nodes[id] {
                Node::Binary(Op::Multiply, x, y) => Some((x, y, double)),
                _ => None,
            }
        };
        let (Some((a, b, d1)), Some((u, v, d2))) = (product(l), product(r)) else {
            return;
        };
        let (shared, left, right) = if a == u {
            (a, b, v)
        } else if a == v {
            (a, b, u)
        } else if b == u {
            (b, a, v)
        } else if b == v {
            (b, a, u)
        } else {
            return;
        };
        if self.nodes.len() + 2 + usize::from(d1) + usize::from(d2) > 96 {
            return;
        }
        let mut push = |op, x, y| {
            let id = self.nodes.len();
            self.nodes.push(Node::Binary(op, x, y));
            id
        };
        let left = if d1 { push(Op::Add, left, left) } else { left };
        let right = if d2 {
            push(Op::Add, right, right)
        } else {
            right
        };
        let combined = push(op, left, right);
        *term = push(Op::Multiply, shared, combined);
    }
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

    // The trip count and the guarded inputs are independent facts.
    // Every access must still be checked, including dead/cancelled calls.
    fn require(&mut self, domain: Limit, checked: &[usize]) -> Option<()> {
        if self.domain.is_some_and(|prior| prior != domain) || checked.is_empty() {
            return None;
        }
        self.domain = Some(domain);
        for &arg in checked {
            if !self.checked.contains(&arg) {
                if self.checked.len() >= 4 {
                    return None;
                }
                self.checked.push(arg);
            }
        }
        Some(())
    }

    fn scaled(&mut self, term: Id, factor: i32) -> Option<Id> {
        match factor {
            0 => self.intern(Node::Const(0)),
            1 => Some(term),
            2 => self.intern(Node::Binary(Op::Add, term, term)),
            _ => {
                let k = self.intern(Node::Const(factor))?;
                self.intern(Node::Binary(Op::Multiply, term, k))
            }
        }
    }

    fn slice_arg(&self, args: &[ValueId], i: usize) -> Option<usize> {
        let Sym::Slice(s) = self.get(*args.get(i)?)? else {
            return None;
        };
        Some(s)
    }

    // Remap formal arguments to actual values. Import only live nodes,
    // interning common loads and arithmetic across calls. Never substitute a
    // reduction result as a per-element value in another reduction.
    fn import(&mut self, p: &Plan, args: &[ValueId]) -> Option<Sym> {
        let (root, reduction) = match p.action {
            Action::Scalar(id) if p.checked.is_empty() => (id, None),
            Action::Vector { term, weight } => {
                let domain = match p.limit? {
                    Limit::Len(i) => Limit::Len(self.slice_arg(args, i)?),
                    Limit::Arg(i) => {
                        let Sym::Limit(n) = self.get(*args.get(i)?)? else {
                            return None;
                        };
                        n
                    }
                    n @ Limit::Fixed(_) => n,
                };
                let checked = p
                    .checked
                    .iter()
                    .map(|&i| self.slice_arg(args, i))
                    .collect::<Option<Vec<_>>>()?;
                self.require(domain, &checked)?;
                let Node::Const(initial) = p.nodes[p.initial?] else {
                    return None;
                };
                (term, Some((initial, weight)))
            }
            _ => return None,
        };
        let live = p.live_nodes(root);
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
                Node::Read(n) if p.checked.contains(&n) => {
                    let slice = self.slice_arg(args, n)?;
                    self.intern(Node::Read(slice))?
                }
                Node::Binary(op, x, y) => self.intern(Node::Binary(op, ids[x]?, ids[y]?))?,
                Node::Select(c, x, y) => self.intern(Node::Select(ids[c]?, ids[x]?, ids[y]?))?,
                _ => return None,
            });
        }
        if let Some((initial, weight)) = reduction {
            Some(Sym::Sum {
                initial,
                term: self.scaled(ids[root]?, weight)?,
            })
        } else {
            Some(Sym::Expr(ids[root]?))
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
                    let term = self.scaled(term, factor)?;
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
                let term = self.intern(Node::Binary(op, x, y))?;
                return self.bind(dst, Sym::Sum { initial, term });
            }
        }
        self.instruction(inst, entry)
    }

    // Propagate coefficients once in reverse definition order. Each live
    // node is visited once even for deeply shared subexpressions. Only
    // distribute through linear operations on wrapping i32 values.
    fn collect_terms(&mut self, root: Id) -> Option<(Id, i32)> {
        let mut weights = vec![0i32; self.nodes.len()];
        weights[root] = 1;
        for id in (0..=root).rev() {
            let w = weights[id];
            if w == 0 {
                continue;
            }
            match self.nodes[id] {
                Node::Binary(op @ (Op::Add | Op::Subtract), x, y) => {
                    weights[x] = weights[x].wrapping_add(w);
                    let delta = if op == Op::Add { w } else { w.wrapping_neg() };
                    weights[y] = weights[y].wrapping_add(delta);
                }
                Node::Binary(Op::Multiply, x, y) => {
                    let (v, k) = match (&self.nodes[x], &self.nodes[y]) {
                        (Node::Const(k), _) => (y, *k),
                        (_, Node::Const(k)) => (x, *k),
                        _ => continue,
                    };
                    weights[v] = weights[v].wrapping_add(w.wrapping_mul(k));
                }
                Node::Const(0) => {}
                _ => continue,
            }
            weights[id] = 0;
        }
        let mut terms = weights
            .into_iter()
            .enumerate()
            .filter(|&(_, w)| w != 0)
            .peekable();
        let Some((first, scale)) = terms.next() else {
            return Some((self.intern(Node::Const(0))?, 0));
        };
        if terms.peek().is_none() {
            return Some((first, scale));
        }
        let mut result = self.scaled(first, scale)?;
        for (id, w) in terms {
            let (op, rhs) = if w == -1 {
                (Op::Subtract, id)
            } else {
                (Op::Add, self.scaled(id, w)?)
            };
            result = self.intern(Node::Binary(op, result, rhs))?;
        }
        Some((result, 1))
    }

    fn finish(mut self, block: &BasicBlock) -> Option<Plan> {
        let Terminator::Return(Some(result)) = block.terminator else {
            return None;
        };
        let (action, initial, limit) = match self.get(result)? {
            Sym::Sum { initial, term } => {
                let (term, weight) = self.collect_terms(term)?;
                (
                    Action::Vector { term, weight },
                    Some(self.intern(Node::Const(initial))?),
                    Some(self.domain?),
                )
            }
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

// Prove every loop separately. Prior results may pass through the
// next header unchanged, but may not enter the per-element expression.
pub(super) fn adjacent(f: &MirFunction) -> Option<Plan> {
    let mut a = setup(f)?;
    a.instructions(f.entry, true)?;
    let mut before = f.entry;
    for _ in 0..8 {
        let exit = a.reduction(before)?;
        let block = f.blocks.get(exit.0 as usize)?;
        if matches!(block.terminator, Terminator::Goto { .. }) {
            a.instructions(exit, false)?;
            before = exit;
        } else {
            for inst in &block.instructions {
                a.combine(inst, false)?;
            }
            return a.finish(block);
        }
    }
    None
}

impl Analysis<'_> {
    fn reduction(&mut self, before: BlockId) -> Option<BlockId> {
        let Terminator::Goto { target, arguments } =
            &self.f.blocks.get(before.0 as usize)?.terminator
        else {
            return None;
        };
        let h = self.f.blocks.get(target.0 as usize)?;
        self.carried.clear();
        let prior = self.symbols.clone();
        self.edge(*target, arguments)?;
        let mut idx = None;
        let mut init = None;
        for (i, &param) in h.parameters.iter().enumerate() {
            match self.get(param)? {
                Sym::Limit(Limit::Fixed(0)) if idx.is_none() => idx = Some(i),
                Sym::Expr(v) if init.is_none() && self.f.values[param.0 as usize] == Type::I32 => {
                    let Node::Const(n) = self.nodes[v] else {
                        return None;
                    };
                    init = Some((i, n));
                }
                sum @ Sym::Sum { .. } => self.carried.push((i, sum)),
                _ => return None,
            }
        }
        let (pos, initial) = init?;
        self.header = Some(*target);
        self.index_pos = idx?;
        self.acc_pos = pos;
        // Each loop has to establish its own guard for each read.
        let earlier = std::mem::take(&mut self.checked);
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
        let Sym::Check(domain) = self.get(*condition)? else {
            return None;
        };
        self.edge(*then_block, then_arguments)?;
        let root = self.walk(*then_block, false)?;
        let Node::Binary(op @ (Op::Add | Op::Subtract), l, term) = self.nodes[root] else {
            return None;
        };
        if l != acc {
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
        let checked = std::mem::replace(&mut self.checked, earlier);
        self.require(domain, &checked)?;
        let term = self.scaled(term, if op == Op::Subtract { -1 } else { 1 })?;
        self.bind(h.parameters[pos], Sym::Sum { initial, term })?;
        for (i, v) in std::mem::take(&mut self.carried) {
            self.bind(h.parameters[i], v)?;
        }
        self.edge(*else_block, else_arguments)?;
        Some(*else_block)
    }
}
