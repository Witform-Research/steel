//! Specialize periodic sums in a single i32 input. Row r holds coefficients
//! of the first r weighted terms in Z/(2^32)[x]. Never interpolate or truncate a
//! higher-degree expression. If a product does not fit, use ordinary prefixes.
use super::*;

type Poly = [i32; 3];

fn product(a: Poly, b: Poly) -> Option<Poly> {
    let mut out = [0i32; 3];
    for (i, l) in a.into_iter().enumerate() {
        for (j, r) in b.into_iter().enumerate() {
            let c = l.wrapping_mul(r);
            if c != 0 {
                let v = out.get_mut(i + j)?;
                *v = v.wrapping_add(c);
            }
        }
    }
    Some(out)
}

pub(super) struct Prefixes {
    pub arg: Option<usize>,
    pub rows: Vec<Poly>,
    pub full: Poly,
}

impl Prefixes {
    pub fn build(plan: &Plan, term: Id, subtract: bool, multiplier: i32) -> Option<Self> {
        if plan.period < 2 {
            return None;
        }
        let mut arg = None;
        let mut rows = Vec::with_capacity(plan.period);
        let mut full = [0i32; 3];
        let mut values: Vec<Option<Poly>> = Vec::with_capacity(term + 1);
        for i in 0..plan.period {
            values.clear();
            for node in plan.nodes.get(..=term)? {
                let poly = match *node {
                    Node::Const(c) => Some([c, 0, 0]),
                    Node::Arg(j) if *arg.get_or_insert(j) == j => Some([0, 1, 0]),
                    Node::Cycle(ref items) => values[items[i % items.len()]],
                    Node::Binary(op, l, r) => {
                        values[l].zip(values[r]).and_then(|(a, b)| match op {
                            Op::Add => Some(std::array::from_fn(|k| a[k].wrapping_add(b[k]))),
                            Op::Subtract => Some(std::array::from_fn(|k| a[k].wrapping_sub(b[k]))),
                            Op::Multiply => product(a, b),
                            _ => None,
                        })
                    }
                    _ => None,
                };
                values.push(poly);
            }
            rows.push(full);
            let value = values[term]?;
            for (c, v) in full.iter_mut().zip(value) {
                let scaled = c.wrapping_mul(multiplier);
                *c = if subtract {
                    scaled.wrapping_sub(v)
                } else {
                    scaled.wrapping_add(v)
                };
            }
        }
        Some(Self { arg, rows, full })
    }

    pub fn table(&self, multiplier: i32) -> Vec<u8> {
        let mut scale = 1i32;
        self.rows
            .iter()
            .flat_map(|&[a, b, c]| {
                let row = [a, b, c, scale];
                scale = scale.wrapping_mul(multiplier);
                row
            })
            .flat_map(i32::to_le_bytes)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_high_degrees_and_preserves_wrapping() {
        assert_eq!(product([1, 2, 0], [1, 2, 0]), Some([1, 4, 4]));
        assert_eq!(product([0, 1, 0], [0, 0, 1]), None);
        assert_eq!(
            product([0, i32::MAX, 0], [0, 3, 0]),
            Some([0, 0, i32::MAX.wrapping_mul(3)])
        );
    }
}
