# Steel MIR specification

MIR is the typed control-flow representation produced after name resolution and type checking. It combines single-assignment values with explicit stack storage for mutable, address-taken and aggregate values.

## Functions and blocks

Each function contains a value arena and a sequence of basic blocks. Every block has parameters, zero or more instructions and one terminator. Each SSA value is defined once. Function parameters are the entry block parameters. Edges supply values to destination block parameters, which serve as joins.

```text
fn @sum(%a: i32, %b: i32) -> i32 {
bb0:
  %v0: i32 = add %a, %b
  return %v0
}
```

`if` creates then, else and merge blocks. A result-producing branch passes its value to the merge block. `while` and `loop` create header, body and exit blocks. `continue` jumps to the header and `break` jumps to the exit, supplying a result for a value-producing `loop`. Short-circuit `&&` and `||` use conditional edges.

Capability types (`FsReadCap`, `FsWriteCap`, `NetCap`, `EnvCap`, `ClockCap`) appear in typed HIR/MIR signatures but are zero-sized authority markers. MIR verification disallows capability storage and return. Both backends erase capability parameters and call arguments when assigning physical ABI indices. The WASI lowering uses the declared intrinsic identity to emit `fd_write` or `clock_time_get` without a runtime capability value.

A variant constructor allocates an enum slot, writes the declaration-order tag at offset zero and stores an optional payload at the shared aligned offset. Both addresses use `FieldAddr`. A `match` lowers to tests in source order. An enum test loads the tag and branches before reading its payload. Successful arms pass their result to a common block parameter. Diverging arms have no outgoing edge to that join. An impossible residual case terminates in `Unreachable`.

## Instructions

| Instruction | Meaning |
| --- | --- |
| `Constant` | Produce a typed literal |
| `Assign` | Copy an SSA value |
| `BinaryOp`, `UnaryOp` | Compute a typed operation |
| `Call` | Call a resolved function with typed arguments |
| `StackSlot` | Allocate storage with the recorded type, size and alignment |
| `FieldAddr` | Address a field, enum tag, payload or literal element at a static offset |
| `IndexCast` | Convert a nonnegative signed index to the target word width |
| `CountCast` | Convert a repetition count from `usize` to the accumulator's width, keeping the low bits on narrowing and zero-extending on widening |
| `IndexAddr` | Compute the checked address of element `i` using the element stride |
| `SliceLen` | Read the second word of a slice |
| `SliceInit` | Write the advanced data address and count of a checked subrange |
| `AddressOf` | Form a typed reference to a place |
| `Load` | Read a value from a place |
| `Store` | Write a value to a writable place |

Aggregates use their layout when copied. Field addresses retain their base and offset in MIR, so the verifier can check them against the recorded layout. See [memory model](memory-model.md) for representation and ABI details.

## Terminators

- `Return` exits with an optional result matching the function signature.
- `Goto` transfers control to a block with arguments.
- `Branch` selects an edge using a boolean condition and supplies its arguments.
- `Unreachable` traps if executed.

## Verification and optimization

The verifier checks block and value IDs, unique definitions, dominance, edge argument types, function calls, returns, stack layouts, field offsets and memory operation types. Stores and mutable references require writable address provenance.

Dynamic indexing uses an unsigned `i < len` branch. Signed inputs first require `i >= 0`. Subranges check `start <= end` and `end <= len`. Failure leads to `Unreachable`. Verification reconstructs the required comparisons from exclusive predecessor edges or checks a static proof. The element type and stride must agree with the base. For example, an unsigned remainder by a known positive integer at most the fixed array length proves an index is in range. Signed remainders and unknown divisors retain guards. Missing evidence or an invalid stride produces `E3128`.

Dominance uses immediate dominators in reverse postorder and subtree intervals. A scalar slot used solely by direct loads and stores may be promoted to SSA at optimization time. Backward liveness determines block arguments and all incoming edges supply the current value. Address-taken variables and aggregates retain their slots.

`steel_mir::optimize` folds safe constant operations, simplifies constant branches and removes unreachable blocks. It retains operations whose folding would remove a runtime trap. Memory operations remain observable. `PrettyPrinter` prints deterministic block IDs, offsets and memory operations for `stl emit-mir` and snapshot tests.

## Periodic loop reductions

After scalar promotion, folding and removal of unreachable blocks, the optimizer checks a two-parameter loop header with an induction variable initialized to zero, comparison `i < n` against an invariant limit, and a unit increment. It tracks the accumulator separately from the index through block arguments. The supported body has a single path and no calls, allocations or writes. It cannot expose an intermediate counter or accumulator. The pass skips unsupported shapes, including still-guarded accesses and floating-point reductions.

A term independent of the state has period one. An index remainder `i % k` contributes the positive constant period `k`. Pure combinations of repeating terms have a common period given by the least common multiple. Inference stops above 65536 or if arithmetic overflows. A data-dependent branch keeps the original CFG.

For integer sums or differences, only residues `0 <= i < min(n, p)` execute. Each occurs `1 + (n - 1 - i) / p` times. Multiplying by this count preserves wrapping arithmetic in the accumulator's width. A zero or negative limit skips the body and the count expression entirely. The number of iterations is bounded by the period.

For `x = a*x + term(i)` or subtraction with constant multiplier and a fixed-width integer accumulator, the first period runs normally. The whole period maps `x` to `A*x + B` where `A = a^p` and `B = x_after - A*x_initial`. Composing a transformation with itself gives `(A*A, A*B+B)`. A loop halves the remaining whole-period count and applies the current transformation for each odd count. The original body handles the final partial period. This preserves order even when the multiplier is zero or even. For fewer than one period the original body completes directly.

The new blocks are ordinary checked MIR and use the same Wasm dispatcher budget. The optimizer can change the number of charged block entries. Structural MIR verification checks types, dominance, edges and bounds evidence. Equivalence of the transformation is tested against unoptimized execution and reference calculations.

## Native inlining

After scalar promotion, native `-O3` runs [automatic inlining](../crates/steel-mir/src/inline.rs) before instruction selection. MIR verification runs before substitution and again after any changes. This pass does not run for WebAssembly or `--agent`. The portable `emit-mir --opt` view retains call boundaries.

Only small call-free functions with a scalar result and forward control-flow edges qualify. Eligible operations are assignments, constants, unary operations and nontrapping scalar binary operations on integer or boolean values. Memory operations, capabilities, intrinsics, division, remainder and recursion stay out of the expansion. The caller evaluates each argument once. Parameters reuse its SSA values. Local definitions and block arguments receive fresh IDs. Straight-line bodies occupy the call site. Conditional helpers keep their branches and pass the return value to the original destination through a new continuation block. Splits must preserve the success edges used to verify accesses.

A helper may have at most six parameters, six blocks and 64 value IDs. The cost counts blocks, block parameters and instructions. The limits are 24 units per callee, 96 expanded units per caller and 16,384 across the module. Each of four rounds can expose another call-free helper. Calls exceeding a limit stay in the graph, and exported function signatures do not change.

## Native x86-64 selection

For native `-O3`, the selector examines verified, simplified SSA before the portable periodic rewrite. `emit-mir --opt` still prints the portable graph. All variants retain the original signature. The selector works on complete functions returning `i32` with parameters drawn from `i32`, `usize` and shared `&[i32]`. The analysis limits functions to 48 blocks, 512 value IDs, 96 expression nodes and a bounded walk. Unsupported or over-budget functions use ordinary lowering.

### Reduction fusion

The [module selector](../crates/steel-codegen/src/native/fast/fusion.rs) visits callees before callers using a worklist. Each call site adds one dependency. A rejected callee or a recursive component leaves dependent functions on the regular path. A straight-line wrapper can import up to eight summaries. The compiler remaps formal to actual arguments, imports only live expression nodes and interns identical loads and operators. The node budget applies to the entire composed expression.

A composable slice summary has the form `initial + weight * sum(term(i), 0 <= i < n)` modulo 2^32. The initial value and weight are compile-time i32 constants. The domain is the exact bound after substitution of actual arguments. It can be a slice length, a `usize` parameter or a fixed count. For example, a callee taking `n` can join a loop bounded by `a.len()` when the caller passes that length. Two unrelated lengths stay distinct even if they match at runtime.

Each loop proves its own unconditional accesses. The caller retains the union of up to four checked slice arguments even if some calls or terms cancel. Aliases passed as the same argument share one guard. When the weight is zero the implementation still validates the lengths and returns the initial value without loading data pointers. When only part cancels, only the remaining inputs need data pointers. A short input still traps. This movement of checks is valid only for total read-only bodies with no intervening effects or traps. Products of two reduction results, data-dependent reads, division, opaque calls and writes prevent composition.

A reverse pass over the expression graph accumulates wrapping coefficients through addition, subtraction and multiplication by a constant. A lone coefficient moves past the horizontal reduction and scalar tail. Factoring common products happens after all callers have imported their summaries so earlier factoring cannot hide cancellations. For example, the [stream pipeline](../examples/streams.stl) reduces to `13 + sum(x*(x+y+y))`. Reversing the order of two checked reads in a product leaves that product unchanged. A sum of complementary signed minima and maxima becomes the sum of the same two operands.

Up to eight adjacent loops can share one traversal. Each must start at zero, step by one and use the same bound. Every earlier result carried by a later header must survive all backedges unchanged. Earlier partial values and indices cannot participate in later updates. Temporary SSA bindings are discarded at each exit. Empty inputs retain the combined initial value. The [single-input examples](../examples/fusion.stl) and [multi-input examples](../examples/streams.stl) exercise local and cross-function fusion.

### Guarded length specialization

A histogram can nominate one trip count per function. No profile entry supplies a proof. The x86-64 emitter compares the full runtime length against a nonnegative signed 32-bit immediate. Unequal inputs execute the normal path. For AVX2 the comparison follows all required slice checks. The specialized path unrolls complete vectors of eight i32 values, up to 64 elements for simple terms and 32 for scheduled expressions. Other counts keep the standard loop and its checked tail. For eligible periodic polynomials, binary composition precomputes the full periods and applies the remaining prefix at compilation time. Runtime scalar inputs still participate in evaluating the polynomial. The general path handles every other count.

### Arithmetic in a scalar selection

For a pure scalar `i32` expression, the x86-64 selector uses the same reverse pass as reduction fusion. Each shared node receives the sum of all its coefficients before it is visited. Constants contribute to the bias and each register argument has its own coefficient. A remaining nonlinear term or a register combination that does not fit the encoding keeps the ordinary expression path. In the [scalar examples](../examples/scalars.stl), `(3*x + 8*y + 17) - 2*x` becomes `x + 8*y + 17`. One `lea` computes the low 32 bits without dereferencing memory. All coefficient and bias arithmetic wraps modulo 2^32.

A scalar selection can share arithmetic with its signed comparison. Suppose one arm computes `x - k*y` for `k` equal to 1 or 2 and the other computes `a*x + b*y + d`. Both arms must be independent of every other argument. The selector checks that the inputs occupy distinct caller-saved registers and that `a*x + (b+k-1)*y + d` fits one or two `lea` instructions. When `a = 1+s` and `b+k-1 = s*t`, the compiler can use `x + s*(x + t*y) + d` for `s,t` in `{1,2,4,8}`. The two address calculations cover a second coefficient up to 64. After the last use of the original `x`, it subtracts `y` from `x`. If only the scaled `y` and bias remain to be added in the other arm, that `lea` can run between the subtraction and conditional move because it preserves the flags. That subtraction supplies the difference and the same flags as `cmp x,y`. A conditional move selects the right intermediate, including after signed overflow. A final subtraction of `y` for `k = 2` restores the original result modulo 2^32. The selector may overwrite `x` only after its last read. On the way down the left side of an expression, a remaining argument on the right keeps that register live. A complex right operand keeps both input registers live. The two arms of an ordinary select also preserve the inputs for their comparison. Aliased operands use the non-destructive path.

A pure scalar operation that doubles or squares the same selected value can evaluate the selection once and use its result register for both operands. Commutative arithmetic and signed extrema can put a computed operand in the destination and leave a plain argument in its incoming register. The liveness check applies after reordering and ordinary subtraction keeps its source order.

The x86-64 emitter can also collect a complete affine expression twice, once per outcome of a signed comparison. Selections with that exact predicate follow the corresponding edge. An extremum on the same two values in either order can use the implied order because its two answers agree at equality. Equality and inequality predicates alone cannot order two distinct values. Any unresolved selection with nonzero weight, unrelated operand or nonlinear result prevents this combination.

For the [small functions](../examples/small.stl), `add(score(x,y),smaller(x,y))` therefore selects between `4*x+y` and `x-y`. One `lea` computes the former, one `sub` produces the latter and the signed flags, and one `cmovge` selects the result. No comparison is made on the wrapped difference itself. Two identical extrema can reuse one result, and multiplying a minimum by its complementary maximum is equivalent to multiplying the original operands. A difference of opposite extrema must preserve its order.

When an inlined scalar function returns a signed minimum or maximum, the selector evaluates each operand once and uses a register comparison and a conditional move. It compares the actual wrapped operands. For example, `min(x+z,y+z)` must compare the two sums because adding the same number can reverse signed order. The selector can share an outer operation across two paths if both paths apply that operation to the same extra operand. For subtraction the common operand must be on the right. This lets `min(score(x,y),limit)` compute the score before the cap. For identical operand pairs in either order, `min(x,y)+max(x,y)` reduces to `x+y` modulo 2^32. These rewrites apply to the existing bounded, pure expression subset.

### Predication and SIMD

An eligible conditional has two paths that return a value or feed the loop header. Comparisons use signed `i32` ordering. The selector may evaluate both sides only for total expressions using wrapping addition, subtraction, multiplication, comparisons and selection. Calls, observable writes, variable division and conditional slice reads prevent this transformation. A shared addition or subtraction can be factored out of a selection. When the comparison depends on the accumulator, updates stay ordered. Short periodic conditional loops can unroll one period and select each remaining update in order.

Slice reductions start at index zero, use `i < n` with an invariant unsigned limit and advance by one. Every accepted slice read uses that exact index and an unconditional bounds check. A native descriptor points to the data and records the length in elements. For each input the backend proves the limit is its length or checks `n <= len` once before reading elements. An undersized input traps. This can move the trap earlier because there are no intervening external effects or other traps. Native callers must supply valid, live descriptors and backing storage.

The baseline Cranelift vector loop uses four independent `i32x4` accumulators for groups of 16 elements. A second loop takes complete groups of four. Both round their upper limit down before loading, so a vector never extends past the checked range. Loads require no SIMD alignment. Two lane shuffles and additions combine the partial sums. Zero to three final elements execute as scalars. Reassociation is valid modulo 2^32 for independent additive terms, including a dot product. Floating point and general loop-carried state are excluded. Predication is a performance choice and makes no constant-time guarantee.

### AVX2 reductions and register use

The ordinary dot product keeps two independent absolute cursors. For each pair of products, the loop reads two vectors from one stream and multiplies by vectors at the same displacements from the second cursor. All loads use base plus displacement. Both cursors advance by 256 bytes after a full batch and return from the midpoint to the first unconsumed element before the tail. The difference between addresses is used only to detect and handle overlap. No ordering, alignment or disjointness of the two input slices is assumed.

On supported x86-64 hosts, `--cpu=native` and `--cpu=avx2` permit eight-lane integer reductions. Both implementations read slice descriptors in the first two integer ABI positions. Products use the low 32 bits of each lane. Comparisons use signed order. A specialized path handles sums, products and selection of an input or zero. A second path schedules expressions over multiple operands.

Before the first data load, all required lengths are checked. A failed comparison branches to `ud2`. In the specialized path, inputs shorter than eight use scalar loads. At 256 elements or more, the first stream can be aligned by consuming zero to seven elements. A full, in-bounds load starts at the original pointer. Only the prefix leading up to the next vector boundary is counted. Each distinct cursor advances by that count, including when squaring a single input. The remaining length decreases by the same amount.

A full batch consumes eight consecutive vectors per stream, or 256 bytes. A midpoint cursor keeps displacements between −128 and +96. The batch count is the remaining length divided by 64, rounded down. Single-stream reductions and ordinary two-stream reductions process two batches per iteration. An odd count enters directly at the second batch. After subtracting two from the count, unsigned `ja` repeats only if both the carry and zero flags are clear. The overlapping window below processes one or two batches per iteration depending on the separation.

A sum or difference of two checked reads uses the same cursor and batch rules. Each accumulator adds the first memory operand and adds or subtracts the second directly. The cursors advance together even when the slices alias. Subtraction keeps the original input order. Only products can use the overlapping window.

With at least eight full batches (512 elements) after alignment, the dot product checks for equal addresses or a separation of one or two vectors in either direction. Equal addresses permit squaring. For a separation of `d` vectors, multiplication is commutative, so the lower address can be processed first. The first `d` vectors are loaded from the lower stream. The upper vector at index `i` is also the lower vector at `i+d`, so alternating registers can supply the next products without reading ahead. Each batch loads eight upper vectors. With a one-vector separation the last upper vector becomes the carry in YMM4 for the next batch. Two batches share a backedge and an odd number of batches enters at the second half. Equal inputs or a two-vector separation use one batch per iteration. At length 4096 with aligned inputs one vector apart, the loop needs 513 vector loads including the initial lower vector, compared with 1024 for two independent streams. Both original lengths have already passed the checks. The tail resumes at the upper cursor and the corresponding lower address.

The specialized path then consumes up to seven whole vectors. For a nonempty remainder of `r < 8` elements, a vector load covers exactly `[n-8,n)` in each stream. The original length is at least eight on this path. A lane mask clears the first `8-r` terms, which have already contributed to the sum. Shorter inputs use only individually guarded scalar loads. The high and low halves combine before two in-register shuffles. `vzeroupper` runs on leaving the vector path.

The specialized loop carries independent sums in YMM0 through YMM3. YMM4 and YMM5 are scratch registers. With a two-vector separation, YMM2 and YMM3 hold inputs and only YMM0 and YMM1 accumulate products. The [expression scheduler](../crates/steel-codegen/src/native/fast/x64/mixed.rs) uses YMM0 and YMM1 as accumulators and four registers for the expression. It traverses the DAG in reverse to determine last uses. Constants and scalar inputs are broadcast once. Shared nodes are computed once per vector, and a register can be reused after its final read. Addition, subtraction, multiplication, comparisons and selects have lane-wise semantics. A step budget of 16 or a shortage of volatile registers triggers Cranelift fallback.

The scheduler can combine a read with the following binary instruction when it is the right operand, the two source registers are distinct and this is the final use of the read. It checks consecutive live steps, ignoring discarded nodes. Thus `x*(x+y)` can load `y` inside the add, while `(x-y)*y` must keep `y` available. A memory operand replaces one explicit load instruction and still reads the same 32 bytes. For fewer than eight elements the emitter restores the individual four-byte load into the original temporary.

For schedules of at most eight steps the main loop handles 64 elements at a time. Let `end = n & ~63`. Each batch starts at `b` with `b + 64 <= end`. An index of `b + 32` and byte displacements from −128 to +96 access exactly the eight vectors of this batch. The next midpoint advances by 64 and stays below `end` only if another whole batch fits. The tail resumes at `end`. The compact loop handles remaining pairs of vectors, or all pairs for larger schedules, followed by at most one full vector. A signed minimum or maximum of the compared operands uses one lane-wise instruction. Other selections use a comparison and blend. For a partial tail after at least one complete vector, each stream reloads `[n-8,n)`. The mask discards previously counted lanes **after** the last operation. Masking the inputs first would count a constant bias again in each discarded lane. For `n < 8` only individual elements are loaded and only the low result lane contributes. Empty inputs perform no element loads. [Examples](../examples/kernels.stl) include squared differences, conditional deviations and weighted sums.

The general expression emitter preserves live argument registers and uses EAX, R10D and R11D for results and temporaries. It recognizes a bounded tree of pure arithmetic and selects. Deeper trees use Cranelift. Simple additions and small constant multiples can use `lea` on any integer argument passed in a register. The selection rule above can reuse a dead argument in a nested expression. These templates never change the stack pointer or issue calls.

For short state-dependent loops the selector may recognize a comparison of the accumulator against a fixed input choosing between adding and subtracting the same periodic term. Two candidate values are computed with `lea`, preserving comparison flags for `cmov`. A countdown executes whole periods and any remaining updates in order.

For periods of one to four steps the native x86-64 leaf can test for a cycle. At each pair of whole periods, the only changing state that affects the next update is the accumulator. The phase has returned to zero and the comparison operand and steps are invariant. If the 32-bit accumulator matches its saved value exactly, repeating the same pair any number of times leaves it unchanged. The emitter reduces the **remaining** count modulo twice the period, then runs the residual updates in order. A six-step pair uses a full-width reciprocal quotient before computing the remainder. Power-of-two pairs use a mask. Without a match the loop keeps stepping, with linear worst-case time. This rule does not move effects, loads, traps or floating-point operations. It gives no constant-time guarantee.

### Periodic specialization

For short periods `p` from 2 through 16, the backend can evaluate one period and a prefix using `q = n / p` and `r = n % p`. When terms reduce to polynomials in one integer input of degree at most two, the compiler computes coefficients by wrapping arithmetic. It rejects products requiring higher degrees. A constant coefficient across all iterations can be multiplied directly by `n`. Otherwise the compiler combines the full-period contribution with the prefix for `r`. An affine prefix row contains three little-endian i32 coefficients and a scale. The remainder bounds the row index. Unsupported polynomials use ordinary runtime expressions.

For sums, the default x86-64 table stores three coefficients and padding in 4, 8 or 16 bytes per row. All coefficients must fit the selected signed width. Narrow entries are sign-extended to i32 before arithmetic. If the constant part is a shifted length with at most one downward step per period, the compiler can replace the table with a shift and a carry adjustment. It verifies the full-period increment and every residue before doing so.

For additive periods, let `n = q*d + r` and let `P(x)` denote the full-period sum. When the magnitude of the quadratic coefficient of `P` is 1, 2, 4 or 8, the emitter evaluates `q*P(x)` independently of `prefix[r](x)`. For a non-power-of-two period, an unsigned full-width test for `n < d` lets the prefix use `r = n` and a zero whole-period contribution. A negative leading coefficient is handled by negating all three coefficients modulo 2^32 and subtracting the product. Only the quotient used in the product may be truncated to 32 bits.

For these independent evaluations, prefixes that fit signed bytes retain the four-byte rows. Larger coefficients occupy three dense columns of `d` signed 32-bit words each. The address of field `k` uses byte offset `4*(k*d+r)`. With `0 <= r < d` and `0 <= k < 3`, even the final four-byte load fits the `12*d` bytes of local data. This layout lets multiply and add read coefficients as memory operands.

For a shift `s` and a downward step at residue `cut`, the constant contribution is `initial + (n >> s) - [residue >= cut]`. The emitter can add `(initial - 1) * 2^s` before the shift, then add the linear term and the carry from `residue < cut` in one `adc`. With no downward step the bias is simply the initial value. A wrapping 64-bit addition changes the quotient by a multiple of 2^32 because the shift is at most four. Displacements outside the signed 32-bit range use a separate wrapping addition. The original full-width length remains available until both the product and quotient have consumed it.

In the Cranelift path for an affine whole-period update `x -> A*x + B`, table row `j` and digit `d` encode the coefficients of `d * 16^j` repetitions in the form `m*x + k*B`. Composition uses only wrapping multiplication and addition. Each lookup masks the digit to four bits, indexing one of 16 read-only pairs. At most 16 rows cover the full 64-bit quotient. Higher rows may be omitted when the next transformation is the identity for every offset. The partial period is applied last, preserving the order of the recurrence.

The x86-64 affine leaf uses five-bit digits and at most 13 rows of 32 pairs. For a whole-period map `F(x) = A*x + B`, define `S(0) = 0` and `S(q) = 1 + A + ... + A^(q-1)` for positive `q`. Then `F^q(x) = x + S(q)*((A-1)*x + B)` modulo 2^32. Each pair is `(A^k, S(k))` for `k = d * 32^j`, so the digit update is `S <- A^k*S + S(k)`. The emitter computes the initial difference once and multiplies by it after processing the digits. This identity needs no division and includes zero and even multipliers. A zero remainder returns directly. Other remainders select the original checked prefix table. See the [recurrence examples](../examples/recurrences.stl).

An x86-64 leaf can evaluate a supported polynomial with a constant initial state directly in volatile registers. Power-of-two periods use shifts and masks. For another period `d`, define `k = 64 + floor(log2(d))` and `m = ceil(2^k / d)`. The selector uses the high word of the product only if `m*d - 2^k <= 2^(k-64)`. This bounds the error below `1/d` over the full unsigned 64-bit domain, so the truncated quotient is exact. The remainder indexes a local table after the function return. All rows use constant sizes, and unsupported cases retain the existing code generator.

## Shadow-stack accounting and Wasm manifest

`steel_mir::shadow_stack::frame_layout` lays out each function's `StackSlot` values including array, enum and slice storage, plus aggregate call-result destinations, aligning each slot and rounding the frame to 16 bytes. WASI intrinsic wrappers reserve one 16-byte frame. `shadow_stack::analyze(program, main)` follows reachable CFG edges and calls. For an acyclic call graph it returns the exact largest sum of simultaneously active frames along any path from `main`; if a reachable cycle exists it returns `Unbounded`. Unreachable functions and unreachable blocks do not contribute. The Wasm backend rejects a statically bounded path whose frames exceed its 1 MiB shadow-stack limit.

Each Wasm module includes a deterministic UTF-8 JSON custom section named `steel.manifest`, with this schema:

```json
{"abi_version":"0.1","capabilities":["FsWriteCap"],"max_stack_bytes":64}
```

`capabilities` is the sorted, duplicate-free list of capability parameters on `main`. `max_stack_bytes` is an integer for an acyclic reachable call graph or the string `"unbounded"` for recursion. The section is metadata and does not change Wasm execution semantics.

For a closed computation, the compiler adds three fields. A module with a 48-byte frame and no calls can produce the following section.

```json
{"abi_version":"0.1","capabilities":[],"max_stack_bytes":48,"profile":"agent-v1","block_budget":1000000,"memory_pages":1}
```

The budget counts MIR block entries across all calls in an instance. A private global is checked and decremented at each dispatcher iteration. A zero budget traps before the next block runs. `memory_pages` is the fixed page count. [Agent profile](agent-profile.md) gives the host-side checks and trust assumptions.

The CLI's `--message-format=json` option emits one JSON object per diagnostic line. Each record has `code`, `severity`, `message`, `file`, `line_start`, `col_start`, `line_end`, `col_end` and `suggestion`; source columns are one-based Unicode scalar positions, and unavailable locations are JSON `null`.
