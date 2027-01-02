//! Native selection on verified, promoted SSA. The recognized sublanguage is
//! deliberately total: no opaque calls, observable writes, arbitrary pointers, division
//! or speculative loads through a conditional. Anything else uses ordinary MIR.
use super::*;
use BinaryOperator as Op;
use steel_types::{ElementId, TypeId};
mod emit;
mod fusion;
mod prefix;
#[cfg(test)]
mod tests;
#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
mod x64;

type Id = usize;
const MAX_NODES: usize = 96;

// Push coefficients through wrapping i32 arithmetic once, backwards in
// definition order. Each shared value receives all uses before its turn.
// Nonlinear terms stay opaque. Checked inputs are tracked independently.
fn linear_weights(nodes: &[Node], root: Id) -> Option<[i32; MAX_NODES]> {
    linear_weights_with(nodes, root, |_, _, _| None)
}

fn linear_weights_with(
    nodes: &[Node],
    root: Id,
    select: impl Fn(Id, Id, Id) -> Option<Id>,
) -> Option<[i32; MAX_NODES]> {
    let nodes = nodes.get(..=root)?;
    let mut weights = [0i32; MAX_NODES];
    *weights.get_mut(root)? = 1;
    for id in (0..=root).rev() {
        let w = weights[id];
        if w == 0 {
            continue;
        }
        match nodes[id] {
            Node::Binary(op @ (Op::Add | Op::Subtract), x, y) => {
                weights[x] = weights[x].wrapping_add(w);
                let delta = if op == Op::Add { w } else { w.wrapping_neg() };
                weights[y] = weights[y].wrapping_add(delta);
            }
            Node::Binary(Op::Multiply, x, y) => {
                let (v, k) = match (&nodes[x], &nodes[y]) {
                    (Node::Const(k), _) => (y, *k),
                    (_, Node::Const(k)) => (x, *k),
                    _ => continue,
                };
                weights[v] = weights[v].wrapping_add(w.wrapping_mul(k));
            }
            Node::Select(c, t, f) => {
                let Some(arm) = select(c, t, f) else { continue };
                weights[arm] = weights[arm].wrapping_add(w);
            }
            Node::Const(0) => {}
            _ => continue,
        }
        weights[id] = 0;
    }
    Some(weights)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Limit {
    Arg(usize),
    Len(usize),
    Fixed(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sym {
    Expr(Id),
    Sum { initial: i32, term: Id },
    Index,
    Next,
    Mod(usize),
    Limit(Limit),
    Check(Limit),
    Slot(usize),
    Field(usize, usize),
    Array(usize),
    Slice(usize),
    Element(Id),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Arg(usize),
    Const(i32),
    Acc,
    Read(usize),
    Cycle(Vec<Id>),
    Binary(Op, Id, Id),
    Select(Id, Id, Id),
}

// Normalize a signed min/max even when the operands or arms were
// swapped. At equality both possible results have identical bits.
fn extremum(nodes: &[Node], id: Id) -> Option<(Op, Id, Id)> {
    let Node::Select(c, t, f) = nodes[id] else {
        return None;
    };
    ordered_operands(nodes, c, t, f)
}

fn ordered_operands(nodes: &[Node], c: Id, t: Id, f: Id) -> Option<(Op, Id, Id)> {
    let Node::Binary(op, l, r) = nodes[c] else {
        return None;
    };
    let lower = match op {
        Op::Less | Op::LessEqual => true,
        Op::Greater | Op::GreaterEqual => false,
        _ => return None,
    };
    let min = if (t, f) == (l, r) {
        lower
    } else if (t, f) == (r, l) {
        !lower
    } else {
        return None;
    };
    Some((if min { Op::Less } else { Op::Greater }, l, r))
}

#[derive(Clone, Copy, Debug)]
enum Action {
    Scalar(Id),
    Vector {
        term: Id,
        // initial + weight * sum(term), wrapping at every operation.
        weight: i32,
    },
    Periodic {
        term: Id,
        subtract: bool,
        multiplier: i32,
    },
    Stateful(Id),
}

pub(crate) struct Plan {
    nodes: Vec<Node>,
    action: Action,
    hot_len: Option<i32>,
    initial: Option<Id>,
    limit: Option<Limit>,
    checked: Vec<usize>,
    period: usize,
}

impl Plan {
    pub(crate) fn specialize(&mut self, count: Option<i32>) {
        self.hot_len = count;
    }

    pub(super) fn probe(&self) -> Option<(usize, bool)> {
        match (self.action, self.limit?) {
            (Action::Vector { .. }, Limit::Len(i)) => Some((i, true)),
            (Action::Vector { .. } | Action::Periodic { .. }, Limit::Arg(i)) => Some((i, false)),
            _ => None,
        }
    }
    pub(super) fn leaf(&self, avx2: bool, span: Span) -> Result<Option<Vec<u8>>, Vec<Diagnostic>> {
        #[cfg(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            any(windows, target_os = "linux")
        ))]
        {
            x64::encode(self, avx2).map_err(|e| {
                vec![backend_error(
                    "E4017",
                    format!("cannot encode native leaf: {e}"),
                    span,
                )]
            })
        }
        #[cfg(not(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            any(windows, target_os = "linux")
        )))]
        {
            let _ = (avx2, span);
            Ok(None)
        }
    }
}

pub(crate) fn plans(p: &MirProgram) -> HashMap<steel_hir::DefId, Plan> {
    if !cfg!(target_arch = "x86_64") {
        return HashMap::new();
    }
    fusion::module_plans(p)
}

#[derive(Clone)]
enum Slot {
    Array(Vec<Option<Id>>),
    Slice(Option<usize>),
}

struct Analysis<'a> {
    f: &'a MirFunction,
    symbols: Vec<Option<Sym>>,
    slots: Vec<Slot>,
    nodes: Vec<Node>,
    header: Option<BlockId>,
    index_pos: usize,
    acc_pos: usize,
    carried: Vec<(usize, Sym)>,
    domain: Option<Limit>,
    checked: Vec<usize>,
    period: usize,
    steps: usize,
    branches: usize,
}

impl Analysis<'_> {
    fn get(&self, id: ValueId) -> Option<Sym> {
        self.symbols.get(id.0 as usize).copied().flatten()
    }
    fn bind(&mut self, id: ValueId, v: Sym) -> Option<()> {
        *self.symbols.get_mut(id.0 as usize)? = Some(v);
        Some(())
    }
    fn node(&mut self, n: Node) -> Option<Sym> {
        // Canonicalize products of checked reads after slice substitution.
        // Reversed arguments can identify the same per-element product.
        let n = match n {
            Node::Binary(Op::Multiply, x, y)
                if x > y
                    && matches!(self.nodes[x], Node::Read(_))
                    && matches!(self.nodes[y], Node::Read(_)) =>
            {
                Node::Binary(Op::Multiply, y, x)
            }
            _ => n,
        };
        if let Some(i) = self.nodes.iter().position(|v| *v == n) {
            return Some(Sym::Expr(i));
        }
        if self.nodes.len() >= MAX_NODES {
            return None;
        }
        let i = self.nodes.len();
        self.nodes.push(n);
        Some(Sym::Expr(i))
    }
    // Walking both arms through an inlined continuation can duplicate
    // its final operation. Pull it back out of the diamond for scalars.
    // The comparison stays on the original operands, including on overflow.
    fn scalar_join(&mut self, c: Id, t: Id, f: Id) -> Option<Id> {
        let outer = |id: Id| match self.nodes[id] {
            Node::Binary(op @ (Op::Add | Op::Multiply | Op::Subtract), x, y) => Some((op, x, y)),
            _ => extremum(&self.nodes, id),
        };
        let (op, a, b) = outer(t)?;
        let (other, x, y) = outer(f)?;
        if op != other {
            return None;
        }
        // The continuation may consume the same selected value twice,
        // for example to double or square the result of an inlined call.
        // Keep one select and let the backend reuse its result register.
        if a == b && x == y && matches!(op, Op::Add | Op::Multiply) {
            let Sym::Expr(value) = self.node(Node::Select(c, a, x))? else {
                return None;
            };
            let Sym::Expr(id) = self.node(Node::Binary(op, value, value))? else {
                return None;
            };
            return Some(id);
        }
        let (yes, no, common) = if b == y {
            (a, x, b)
        } else if op == Op::Subtract {
            return None;
        } else if a == y {
            (b, x, a)
        } else if b == x {
            (a, y, b)
        } else if a == x {
            (b, y, a)
        } else {
            return None;
        };
        let left = if yes == no {
            yes
        } else {
            let Sym::Expr(v) = self.node(Node::Select(c, yes, no))? else {
                return None;
            };
            v
        };
        // Two extrema over the same pair either select the same
        // value or permute the operands, even when their sum wraps.
        let result = if let Some((first, u, v)) = extremum(&self.nodes, left)
            && let Some((second, p, q)) = extremum(&self.nodes, common)
            && ((u, v) == (p, q) || (u, v) == (q, p))
            && matches!(op, Op::Add | Op::Multiply | Op::Subtract)
            && (first == second || op != Op::Subtract)
        {
            if first == second {
                Node::Binary(op, left, left)
            } else {
                Node::Binary(op, u, v)
            }
        } else if matches!(op, Op::Less | Op::Greater) {
            let Sym::Expr(cmp) = self.node(Node::Binary(op, left, common))? else {
                return None;
            };
            Node::Select(cmp, left, common)
        } else {
            Node::Binary(op, left, common)
        };
        let Sym::Expr(id) = self.node(result)? else {
            return None;
        };
        Some(id)
    }
    // A join feeding a common addition is seen twice by walk. Factor the
    // accumulator back out of the select so the lanes can sum independently.
    fn choose(&mut self, c: Id, t: Id, f: Id) -> Option<Id> {
        if t == f {
            return Some(t);
        }
        if self.header.is_none() {
            // Keep a direct min/max recognizable even when both operands
            // contain a common term. The ordering is on the wrapped results.
            if ordered_operands(&self.nodes, c, t, f).is_some() {
                let Sym::Expr(id) = self.node(Node::Select(c, t, f))? else {
                    return None;
                };
                return Some(id);
            }
            if let Some(result) = self.scalar_join(c, t, f) {
                return Some(result);
            }
        }
        let zero = |this: &mut Self| match this.node(Node::Const(0))? {
            Sym::Expr(id) => Some(id),
            _ => None,
        };
        let common = match (&self.nodes[t], &self.nodes[f]) {
            (&Node::Binary(op @ (Op::Add | Op::Subtract), a, x), &Node::Binary(other, b, y))
                if op == other && a == b =>
            {
                Some((op, a, x, y))
            }
            (&Node::Binary(op @ (Op::Add | Op::Subtract), a, x), _) if a == f => {
                Some((op, a, x, zero(self)?))
            }
            (_, &Node::Binary(op @ (Op::Add | Op::Subtract), a, y)) if a == t => {
                Some((op, a, zero(self)?, y))
            }
            _ => None,
        };
        let node = if let Some((op, base, x, y)) = common {
            let Sym::Expr(value) = self.node(Node::Select(c, x, y))? else {
                return None;
            };
            Node::Binary(op, base, value)
        } else {
            Node::Select(c, t, f)
        };
        let Sym::Expr(result) = self.node(node)? else {
            return None;
        };
        Some(result)
    }
    fn edge(&mut self, target: BlockId, arguments: &[ValueId]) -> Option<()> {
        let args = arguments
            .iter()
            .map(|&v| self.get(v))
            .collect::<Option<Vec<_>>>()?;
        let params = &self.f.blocks.get(target.0 as usize)?.parameters;
        if params.len() != args.len() {
            return None;
        }
        for (&id, arg) in params.iter().zip(args) {
            self.bind(id, arg)?;
        }
        Some(())
    }
    fn instructions(&mut self, block: BlockId, entry: bool) -> Option<()> {
        for inst in &self.f.blocks.get(block.0 as usize)?.instructions {
            self.instruction(inst, entry)?;
        }
        Some(())
    }

    fn instruction(&mut self, inst: &Instruction, entry: bool) -> Option<()> {
        self.steps = self.steps.checked_sub(1)?;
        if let Instruction::Store { ptr, value, .. } = *inst {
            if !entry {
                return None;
            }
            match (self.get(ptr)?, self.get(value)?) {
                (Sym::Field(s, i), Sym::Expr(v)) => {
                    let Slot::Array(items) = self.slots.get_mut(s)? else {
                        return None;
                    };
                    *items.get_mut(i)? = Some(v);
                }
                (Sym::Slot(s), Sym::Slice(v)) => {
                    let Slot::Slice(slot) = self.slots.get_mut(s)? else {
                        return None;
                    };
                    *slot = Some(v);
                }
                (Sym::Slot(s), Sym::Array(src)) => {
                    let copy = self.slots.get(src)?.clone();
                    *self.slots.get_mut(s)? = copy;
                }
                _ => return None,
            }
        } else {
            let dst = inst.result()?;
            let v = self.eval(inst, entry)?;
            self.bind(dst, v)?;
        }
        Some(())
    }

    fn eval(&mut self, inst: &Instruction, entry: bool) -> Option<Sym> {
        use Sym::*;
        match *inst {
            Instruction::StackSlot { ty, .. } if entry => {
                let slot = match ty {
                    Type::Slice {
                        elem: ElementId::Value(TypeId::I32),
                    } => self::Slot::Slice(None),
                    Type::Array {
                        elem: ElementId::Value(TypeId::I32),
                        len,
                    } if len <= 32 => self::Slot::Array(vec![None; len]),
                    _ => return None,
                };
                self.slots.push(slot);
                Some(Slot(self.slots.len() - 1))
            }
            Instruction::FieldAddr {
                base,
                offset,
                ty: Type::I32,
                ..
            } if entry && offset % 4 == 0 => {
                let Slot(s) = self.get(base)? else {
                    return None;
                };
                Some(Field(s, (offset / 4) as usize))
            }
            Instruction::Assign { source, .. } => self.get(source),
            Instruction::Constant {
                dst,
                value: Constant::Integer(n),
                ..
            } => match self.f.values.get(dst.0 as usize)? {
                Type::Usize => Some(Limit(self::Limit::Fixed(u32::try_from(n).ok()?))),
                Type::I32 => self.node(Node::Const(i32::try_from(n).ok()?)),
                _ => None,
            },
            Instruction::Constant {
                value: Constant::Boolean(v),
                ..
            } => self.node(Node::Const(i32::from(v))),
            Instruction::Load { ptr, .. } => match self.get(ptr)? {
                Slot(s) => match self.slots.get(s)? {
                    self::Slot::Slice(Some(arg)) => Some(Slice(*arg)),
                    self::Slot::Array(items) if entry => {
                        self.slots.push(self::Slot::Array(items.clone()));
                        Some(Array(self.slots.len() - 1))
                    }
                    _ => None,
                },
                Element(v) => Some(Expr(v)),
                _ => None,
            },
            Instruction::SliceLen { base, .. } => {
                let Slice(arg) = self.get(base)? else {
                    return None;
                };
                Some(Limit(self::Limit::Len(arg)))
            }
            Instruction::IndexAddr {
                base,
                index,
                ty: Type::I32,
                elem_size: 4,
                ..
            } if !entry => {
                let node = match (self.get(base)?, self.get(index)?) {
                    (Slice(arg), Index) if self.checked.contains(&arg) && self.branches == 0 => {
                        Node::Read(arg)
                    }
                    (Slot(s) | Array(s), Mod(k)) => {
                        let self::Slot::Array(items) = self.slots.get(s)? else {
                            return None;
                        };
                        let values = items
                            .get(..k)?
                            .iter()
                            .copied()
                            .collect::<Option<Vec<_>>>()?;
                        self.period = (1..=16).find(|n| n % self.period == 0 && n % k == 0)?;
                        Node::Cycle(values)
                    }
                    _ => return None,
                };
                let Expr(id) = self.node(node)? else {
                    return None;
                };
                Some(Element(id))
            }
            Instruction::BinaryOp {
                left,
                right,
                operator,
                ..
            } => match (self.get(left)?, operator, self.get(right)?) {
                (Index, Op::Less, Limit(bound)) => Some(Check(bound)),
                (Index, Op::Add, Limit(self::Limit::Fixed(1))) => Some(Next),
                (Index, Op::Remainder, Limit(self::Limit::Fixed(n))) if n > 0 => {
                    Some(Mod(n as usize))
                }
                (
                    Expr(l),
                    Op::Add
                    | Op::Subtract
                    | Op::Multiply
                    | Op::Less
                    | Op::Greater
                    | Op::LessEqual
                    | Op::GreaterEqual
                    | Op::Equal
                    | Op::NotEqual,
                    Expr(r),
                ) if self.f.values.get(left.0 as usize) == Some(&Type::I32) => {
                    self.node(Node::Binary(operator, l, r))
                }
                _ => None,
            },
            _ => None,
        }
    }

    // Both sides of a diamond must finish normally at the same loop header
    // or return an i32. Only total operations may be evaluated eagerly.
    fn walk(&mut self, mut at: BlockId, mut ready: bool) -> Option<Id> {
        use Sym::*;
        loop {
            self.steps = self.steps.checked_sub(1)?;
            if !ready {
                self.instructions(at, false)?;
            }
            ready = false;
            match &self.f.blocks.get(at.0 as usize)?.terminator {
                Terminator::Return(Some(v)) if self.header.is_none() => {
                    let Expr(x) = self.get(*v)? else { return None };
                    return Some(x);
                }
                Terminator::Goto { target, arguments } => {
                    if Some(*target) == self.header {
                        if self.get(*arguments.get(self.index_pos)?)? != Next {
                            return None;
                        }
                        for &(i, expected) in &self.carried {
                            if self.get(*arguments.get(i)?)? != expected {
                                return None;
                            }
                        }
                        let Expr(x) = self.get(*arguments.get(self.acc_pos)?)? else {
                            return None;
                        };
                        return Some(x);
                    }
                    self.edge(*target, arguments)?;
                    at = *target;
                }
                Terminator::Branch {
                    condition,
                    then_block,
                    else_block,
                    then_arguments,
                    else_arguments,
                } => match self.get(*condition)? {
                    Check(self::Limit::Len(arg)) if self.branches == 0 => {
                        let fail = self.f.blocks.get(else_block.0 as usize)?;
                        if !fail.instructions.is_empty()
                            || fail.terminator != Terminator::Unreachable
                        {
                            return None;
                        }
                        if !self.checked.contains(&arg) {
                            self.checked.push(arg);
                        }
                        self.edge(*then_block, then_arguments)?;
                        at = *then_block;
                    }
                    Expr(cond)
                        if self.branches < 3
                            && matches!(
                                self.nodes.get(cond),
                                Some(Node::Binary(
                                    Op::Less
                                        | Op::Greater
                                        | Op::LessEqual
                                        | Op::GreaterEqual
                                        | Op::Equal
                                        | Op::NotEqual,
                                    ..
                                ))
                            ) =>
                    {
                        self.branches += 1;
                        self.edge(*then_block, then_arguments)?;
                        let yes = self.walk(*then_block, false)?;
                        self.edge(*else_block, else_arguments)?;
                        let no = self.walk(*else_block, false)?;
                        return self.choose(cond, yes, no);
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }
    }
}

fn setup(f: &MirFunction) -> Option<Analysis<'_>> {
    use Sym::*;
    if f.return_type != Type::I32
        || f.intrinsic.is_some()
        || f.blocks.len() > 48
        || f.values.len() > 512
    {
        return None;
    }
    let mut a = Analysis {
        f,
        symbols: vec![None; f.values.len()],
        slots: vec![],
        nodes: vec![],
        header: None,
        index_pos: 0,
        acc_pos: 1,
        carried: vec![],
        domain: None,
        checked: vec![],
        period: 1,
        steps: 384,
        branches: 0,
    };
    for (i, &p) in f.parameters.iter().enumerate() {
        let v = match f.values.get(p.0 as usize)? {
            Type::I32 => a.node(Node::Arg(i))?,
            Type::Usize => Limit(self::Limit::Arg(i)),
            Type::Slice {
                elem: ElementId::Value(TypeId::I32),
            } => Slice(i),
            _ => return None,
        };
        a.bind(p, v)?;
    }
    Some(a)
}

fn analyze(f: &MirFunction) -> Option<Plan> {
    use Sym::*;
    let mut a = setup(f)?;
    let entry = f.blocks.get(f.entry.0 as usize)?;
    a.instructions(f.entry, true)?;
    if matches!(
        entry.terminator,
        Terminator::Branch { .. } | Terminator::Return(Some(_))
    ) {
        let value = a.walk(f.entry, true)?;
        if !a.checked.is_empty() {
            return None;
        }
        return Some(Plan {
            nodes: a.nodes,
            action: Action::Scalar(value),
            hot_len: None,
            initial: None,
            limit: None,
            checked: vec![],
            period: 1,
        });
    }
    let Terminator::Goto { target, arguments } = &entry.terminator else {
        return None;
    };
    let h = f.blocks.get(target.0 as usize)?;
    if h.parameters.len() != 2 || arguments.len() != 2 {
        return None;
    }
    let pos = h
        .parameters
        .iter()
        .position(|p| f.values.get(p.0 as usize) == Some(&Type::Usize))?;
    if f.values.get(h.parameters[1 - pos].0 as usize) != Some(&Type::I32)
        || a.get(arguments[pos])? != Limit(self::Limit::Fixed(0))
    {
        return None;
    }
    let Expr(initial) = a.get(arguments[1 - pos])? else {
        return None;
    };
    let Expr(acc) = a.node(Node::Acc)? else {
        return None;
    };
    a.index_pos = pos;
    a.acc_pos = 1 - pos;
    a.header = Some(*target);
    a.bind(h.parameters[pos], Index)?;
    a.bind(h.parameters[1 - pos], Expr(acc))?;
    a.instructions(*target, false)?;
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
    let Check(limit) = a.get(*condition)? else {
        return None;
    };
    a.edge(*else_block, else_arguments)?;
    let exit = f.blocks.get(else_block.0 as usize)?;
    if matches!(exit.terminator, Terminator::Goto { .. }) {
        return fusion::adjacent(f);
    }
    if !exit
        .instructions
        .iter()
        .all(|i| matches!(i, Instruction::Assign { .. }))
    {
        return None;
    }
    a.instructions(*else_block, false)?;
    let Terminator::Return(Some(result)) = exit.terminator else {
        return None;
    };
    if a.get(result)? != Expr(acc) {
        return None;
    }
    a.edge(*then_block, then_arguments)?;
    let root = a.walk(*then_block, false)?;
    let mut dependent = Vec::new();
    for node in &a.nodes {
        dependent.push(match *node {
            Node::Acc => true,
            Node::Binary(_, l, r) => dependent[l] || dependent[r],
            Node::Select(c, l, r) => dependent[c] || dependent[l] || dependent[r],
            _ => false,
        });
    }
    let mut action = None;
    if let Node::Binary(op @ (Op::Add | Op::Subtract), mut l, mut r) = a.nodes[root] {
        if op == Op::Add && !dependent[l] {
            std::mem::swap(&mut l, &mut r);
        }
        let multiplier = match a.nodes[l] {
            Node::Acc => Some(1),
            Node::Binary(Op::Multiply, x, y) if x == acc || y == acc => {
                match a.nodes[if x == acc { y } else { x }] {
                    Node::Const(n) => Some(n),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(m) = multiplier
            && !dependent[r]
        {
            let subtract = op == Op::Subtract;
            if !a.checked.is_empty()
                && m == 1
                && a.period == 1
                && !a.nodes.iter().any(|n| matches!(n, Node::Cycle(_)))
            {
                action = Some(Action::Vector {
                    term: r,
                    weight: if subtract { -1 } else { 1 },
                });
            } else if a.checked.is_empty() && a.period > 1 {
                action = Some(Action::Periodic {
                    term: r,
                    subtract,
                    multiplier: m,
                });
            }
        }
    }
    if action.is_none() && a.checked.is_empty() && a.period > 1 && a.period <= 8 && a.branches != 0
    {
        action = Some(Action::Stateful(root));
    }
    // Bound code growth even if generated source contains a large expression.
    if a.period * a.nodes.len() > 640 || a.checked.len() > 4 {
        return None;
    }
    Some(Plan {
        nodes: a.nodes,
        action: action?,
        hot_len: None,
        initial: Some(initial),
        limit: Some(limit),
        checked: a.checked,
        period: a.period,
    })
}
