//! Target layouts shared by HIR checking, MIR verification and both ABIs.
use super::*;
use std::collections::VecDeque;

pub fn align_up(n: u32, align: u32) -> Option<u32> {
    if !align.is_power_of_two() || align > 8 {
        return None;
    }
    n.checked_add(align - 1).map(|n| n & !(align - 1))
}

pub fn layout_of(
    mut ty: Type,
    width: PointerWidth,
    structs: &[StructLayout],
    enums: &[EnumLayout],
    arrays: &[Type],
) -> Option<(u32, u32)> {
    let mut count = 1_u32;
    // A valid interned array can only refer to an earlier entry.
    let mut ceiling = arrays.len();
    while let Type::Array { elem, len } = ty {
        count = count.checked_mul(u32::try_from(len).ok()?)?;
        if let ElementId::Array(i) = elem {
            if i as usize >= ceiling {
                return None;
            }
            ceiling = i as usize;
        }
        ty = elem.resolve(arrays)?;
    }
    let word = width.bytes();
    let (size, align) = match ty {
        Type::Bool | Type::U8 => (1, 1),
        Type::I32 => (4, 4),
        Type::I64 | Type::F64 => (8, 8),
        Type::Usize | Type::Ref { .. } => (word, word),
        Type::Capability(_) => (0, 1),
        Type::Slice { .. } => (2 * word, word),
        Type::Struct(id) => {
            let l = structs.get(id.0 as usize)?;
            (l.size, l.align)
        }
        Type::Enum(id) => {
            let l = enums.get(id.0 as usize)?;
            (l.size, l.align)
        }
        _ => return None,
    };
    Some((size.checked_mul(count)?, align))
}

pub fn enum_layout(
    payloads: impl ExactSizeIterator<Item = Option<Type>>,
    layout: impl Fn(Type) -> Option<(u32, u32)>,
) -> Option<EnumLayout> {
    let tag_size: u32 = if payloads.len() <= 256 { 1 } else { 4 };
    let mut variants = Vec::new();
    let mut bytes = 0;
    let mut alignment = 1;
    for (tag, payload) in payloads.enumerate() {
        if let Some(ty) = payload {
            if !ty.is_owned_data() {
                return None;
            }
            let (size, align) = layout(ty)?;
            bytes = bytes.max(size);
            alignment = alignment.max(align);
        }
        variants.push(EnumVariantLayout {
            tag: u32::try_from(tag).ok()?,
            payload,
        });
    }
    let align = alignment.max(tag_size);
    let payload_offset = align_up(tag_size, alignment)?;
    let size = align_up(payload_offset.checked_add(bytes)?, align)?;
    Some(EnumLayout {
        size,
        align,
        tag_size,
        payload_offset,
        variants,
    })
}

/// Topological layout order. An array still depends on its element, even at length zero.
pub fn layout_order(
    struct_count: usize,
    members: &[Vec<Type>],
    arrays: &[Type],
) -> Result<Vec<usize>, usize> {
    let mut pending = vec![0; members.len()];
    let mut dependents = vec![Vec::new(); members.len()];
    for (i, fields) in members.iter().enumerate() {
        for &field in fields {
            let mut ty = field;
            let mut ceiling = arrays.len();
            while let Type::Array { elem, .. } = ty {
                if let ElementId::Array(n) = elem {
                    if n as usize >= ceiling {
                        return Err(i);
                    }
                    ceiling = n as usize;
                }
                ty = elem.resolve(arrays).ok_or(i)?;
            }
            let index = match ty {
                Type::Enum(id) => struct_count.checked_add(id.0 as usize).ok_or(i)?,
                Type::Struct(id) if (id.0 as usize) < struct_count => id.0 as usize,
                Type::Struct(_) => return Err(i),
                _ => continue,
            };
            dependents.get_mut(index).ok_or(i)?.push(i);
            pending[i] += 1;
        }
    }
    let mut queue: VecDeque<_> = pending
        .iter()
        .enumerate()
        .filter_map(|(i, &n)| (n == 0).then_some(i))
        .collect();
    let mut order = Vec::new();
    while let Some(i) = queue.pop_front() {
        order.push(i);
        for &dependent in &dependents[i] {
            pending[dependent] -= 1;
            if pending[dependent] == 0 {
                queue.push_back(dependent);
            }
        }
    }
    match pending.iter().position(|&n| n != 0) {
        Some(i) => Err(i),
        None => Ok(order),
    }
}

impl Checker<'_> {
    pub(super) fn compute_layouts(&mut self) -> (Vec<StructLayout>, Vec<EnumLayout>) {
        let n = self.struct_fields.len();
        let mut structs = vec![
            StructLayout {
                size: 0,
                align: 1,
                fields: vec![]
            };
            n
        ];
        let mut enums = vec![
            EnumLayout {
                size: 0,
                align: 1,
                tag_size: 1,
                payload_offset: 1,
                variants: vec![]
            };
            self.enum_payloads.len()
        ];
        let members: Vec<Vec<Type>> = self
            .struct_fields
            .iter()
            .map(|fields| fields.iter().map(|f| f.1).collect())
            .chain(
                self.enum_payloads
                    .iter()
                    .map(|variants| variants.iter().filter_map(|v| v.1).collect()),
            )
            .collect();
        let span_for = |i: usize| {
            if i < n {
                self.hir.structs.get(i).map(|s| s.span)
            } else {
                self.hir.enums.get(i - n).map(|e| e.span)
            }
        };
        let order = match layout_order(n, &members, &self.arrays) {
            Ok(order) => order,
            Err(i) => {
                self.diagnostics.push(Diagnostic::error(
                    "E2019",
                    "recursive aggregate contains itself by value",
                    span_for(i).unwrap_or_default(),
                ));
                return (structs, enums);
            }
        };
        for node in order {
            let layout = |ty| layout_of(ty, self.pointer_width, &structs, &enums, &self.arrays);
            if node < n {
                let mut result = StructLayout {
                    size: 0,
                    align: 1,
                    fields: Vec::new(),
                };
                let checked = self.struct_fields[node]
                    .iter()
                    .try_for_each(|&(name, ty, _)| {
                        let (size, align) = layout(ty)?;
                        let offset = align_up(result.size, align)?;
                        result.fields.push(FieldLayout { name, ty, offset });
                        result.size = offset.checked_add(size)?;
                        result.align = result.align.max(align);
                        Some(())
                    });
                if let Some(size) = checked.and_then(|_| align_up(result.size, result.align)) {
                    result.size = size;
                    structs[node] = result;
                    continue;
                }
            } else {
                let id = node - n;
                if let Some(result) =
                    enum_layout(self.enum_payloads[id].iter().map(|v| v.1), layout)
                {
                    enums[id] = result;
                    continue;
                }
            }
            self.diagnostics.push(Diagnostic::error(
                "E2019",
                "aggregate has no valid target layout or exceeds 32-bit storage",
                span_for(node).unwrap_or_default(),
            ));
        }
        (structs, enums)
    }
}
