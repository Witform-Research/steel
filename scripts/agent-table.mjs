// Pure data at the point of use. This module has no compiler or Wasm dependency.
const isI32 = n => Number.isInteger(n) && n >= -2147483648 && n <= 2147483647;
const format = 'steel.table.v1';

function ranges(policy) {
    if (!Array.isArray(policy) || !policy.length) throw Error('Expected nonempty policy');
    let next = policy[0]?.from;
    const result = [];
    for (const rule of policy) {
        if (!rule || Object.keys(rule).sort().join(',') !== 'allow,from,to' ||
            !isI32(rule.from) || !isI32(rule.to) || rule.from !== next || rule.to < rule.from ||
            !Array.isArray(rule.allow) || !rule.allow.length || !rule.allow.every(isI32)) {
            throw Error('Expected contiguous inclusive i32 intervals with allowed results');
        }
        next = rule.to + 1;
        if (next - policy[0].from > 4096) throw Error('Policy exceeds 4096 inputs');
        result.push({ ...rule, allow: new Set(rule.allow) });
    }
    return result;
}

// Return only after checking the entire domain. Each invocation must be isolated.
export function materialize(policy, invoke) {
    const values = [];
    for (const { from, to, allow } of ranges(policy)) {
        for (let x = from; x <= to; x++) {
            const y = invoke(x);
            if (!allow.has(y)) throw Error('Policy rejected input ' + x);
            values.push(y);
        }
    }
    return { format, first: policy[0].from, values };
}

// Validate the serialized table again against the host's own policy, then
// close over a private copy. Guest code is absent from the lookup path.
export function checkedLookup(policy, table) {
    const rules = ranges(policy);
    if (table?.format !== format || table.first !== rules[0].from ||
        !Array.isArray(table.values) || table.values.length !== rules.at(-1).to - table.first + 1) {
        throw Error('Table does not cover the policy domain');
    }
    const { first, values } = materialize(policy, x => table.values[x - table.first]);
    return x => {
        if (!isI32(x) || x < first || x >= first + values.length) throw RangeError('Input outside policy');
        return values[x - first];
    };
}
