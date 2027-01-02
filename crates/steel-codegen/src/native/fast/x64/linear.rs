//! Strength reduction for wrapping scalar expressions. Walk the bounded
//! DAG backwards so two uses of a shared value accumulate before its visit.
use super::*;

#[derive(PartialEq, Eq)]
pub(super) struct Form {
    pub(super) bias: i32,
    coeffs: [i32; INT.len()],
}

impl Form {
    pub(super) fn collect(p: &Plan, root: Id) -> Option<Self> {
        let weights = super::super::linear_weights(&p.nodes, root)?;
        Self::from_weights(p, weights)
    }

    // An inlined expression can include multiple selections on the same
    // inputs. Calculate the entire affine expression for each outcome.
    // Only scalar, total DAGs get here. Any unresolved condition or
    // nonlinear term with a nonzero weight rejects the transformation.
    pub(super) fn conditional(p: &Plan, root: Id) -> Option<(Id, Self, Self)> {
        let nodes = &p.nodes;
        let weights = super::super::linear_weights(nodes, root)?;
        // Prefer the non-extremum predicate. For min/max only, the choice
        // at equality is immaterial, even for reversed operands.
        let c = weights
            .iter()
            .enumerate()
            .filter_map(|(id, &w)| {
                if w == 0 {
                    return None;
                }
                let Node::Select(c, t, f) = nodes[id] else {
                    return None;
                };
                Some((super::super::ordered_operands(nodes, c, t, f).is_some(), c))
            })
            .min()?
            .1;
        let Node::Binary(op, l, r) = nodes[c] else {
            return None;
        };
        let arm = |taken: bool| {
            let weights = super::super::linear_weights_with(nodes, root, |other, t, f| {
                if other == c {
                    return Some(if taken { t } else { f });
                }
                let (order, a, b) = super::super::ordered_operands(nodes, other, t, f)?;
                if (a, b) != (l, r) && (a, b) != (r, l) {
                    return None;
                }
                let left_lower = match op {
                    Op::Less | Op::LessEqual => taken,
                    Op::Greater | Op::GreaterEqual => !taken,
                    _ => return None,
                };
                Some(if left_lower == (order == Op::Less) {
                    l
                } else {
                    r
                })
            })?;
            Self::from_weights(p, weights)
        };
        Some((c, arm(true)?, arm(false)?))
    }

    fn from_weights(p: &Plan, weights: [i32; super::super::MAX_NODES]) -> Option<Self> {
        let mut result = Self {
            bias: 0,
            coeffs: [0; INT.len()],
        };
        for (node, k) in p.nodes.iter().zip(weights) {
            if k == 0 {
                continue;
            }
            match *node {
                Node::Const(n) => result.bias = result.bias.wrapping_add(k.wrapping_mul(n)),
                Node::Arg(j) => {
                    let slot = result.coeffs.get_mut(j)?;
                    *slot = slot.wrapping_add(k);
                }
                _ => return None,
            }
        }
        Some(result)
    }

    pub(super) fn pair(&self, x: usize, y: usize) -> Option<(i32, i32)> {
        if self
            .coeffs
            .iter()
            .enumerate()
            .any(|(i, &v)| v != 0 && i != x && i != y)
        {
            return None;
        }
        Some((*self.coeffs.get(x)?, *self.coeffs.get(y)?))
    }

    // LEA only uses the low 32 bits of the address result. All operands
    // stay in registers and no address is dereferenced.
    pub(super) fn emit(&self, a: &mut CodeAssembler, out: AsmRegister32) -> Encoded<bool> {
        let mut args = self
            .coeffs
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, k)| *k != 0);
        let d = self.bias;
        match (args.next(), args.next(), args.next()) {
            (None, _, _) if d == 0 => a.xor(out, out)?,
            (None, _, _) => a.mov(out, d)?,
            (Some((x, 1)), None, _) if d == 0 => a.mov(out, INT[x])?,
            (Some((x, 1)), None, _) => a.lea(out, ptr(WIDE[x] + d))?,
            (Some((x, k @ (2 | 3 | 5 | 9))), None, _) => {
                let factor = if k == 2 { 1 } else { k - 1 };
                a.lea(out, ptr(WIDE[x] + WIDE[x] * factor + d))?;
            }
            (Some((x, -1)), None, _) => {
                if d == 0 {
                    a.xor(out, out)?;
                } else {
                    a.mov(out, d)?;
                }
                a.sub(out, INT[x])?;
            }
            (Some((x, k @ (4 | 8))), None, _) => a.lea(out, ptr(WIDE[x] * k + d))?,
            (Some((x, k)), None, _) => {
                a.imul_3(out, INT[x], k)?;
                if d != 0 {
                    a.add(out, d)?;
                }
            }
            (Some((x, 1)), Some((y, k @ (1 | 2 | 4 | 8))), None)
            | (Some((y, k @ (2 | 4 | 8))), Some((x, 1)), None) => {
                a.lea(out, ptr(WIDE[x] + WIDE[y] * k + d))?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
