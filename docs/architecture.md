# Steel Stage 0 architecture

The workspace implements the Stage 0 compiler for the current Steel subset. It emits native objects and executables and WebAssembly modules for either WASI Preview 1 or the [restricted agent profile](agent-profile.md).

## Pipeline

```mermaid
flowchart LR
    S[Steel source] --> L[steel-lexer]
    L --> A[steel-parser and steel-ast]
    A --> H[steel-hir]
    H --> T[steel-types]
    T --> M[steel-mir]
    M --> O[Optional MIR optimization]
    M --> C[steel-codegen]
    O --> C
    C --> N[Cranelift native object]
    N --> K[System linker]
    K --> E[Native executable]
    C --> W[Wasm module]
    W --> R[WASI runtime]
    W --> I[Isolated computation with no imports]
```

`steel-span` supplies source locations, interned symbols and structured diagnostics. The frontend does not depend on either backend.

The type system also recognizes `FsReadCap`, `FsWriteCap`, `NetCap`, `EnvCap` and `ClockCap`. These are zero-sized authority parameters: source code cannot construct them, store them in locals or struct fields, make them mutable, or return them. A function can forward a capability it received as a parameter. Calls to `wasi_write_byte` and `wasi_clock_now` require `FsWriteCap` and `ClockCap`, respectively; missing authority is reported as `E0401` and invalid capability use as `E0402`. Backends erase these parameters from physical function signatures.

| Crate | Responsibility |
| --- | --- |
| `steel-lexer` | Borrowed tokens and lexical diagnostics |
| `steel-ast` | Syntax nodes and visitors |
| `steel-parser` | Functions, structs, enums, patterns, sequences and control flow |
| `steel-hir` | Indexed HIR, lexical scopes, name resolution and loop-context checks |
| `steel-types` | Type checking, local inference, return-flow analysis and target layouts |
| `steel-mir` | Typed CFG, SSA values, memory operations, verification, optimization and printing |
| `steel-codegen` | Native Cranelift, WASI and restricted Wasm emission |
| `steel-verify` | Independent agent-v1 verifier over Wasm bytes using wasmparser |
| `steel-cli` | The `stl` driver and the standalone `steel-verify` executable |

## Frontend and layouts

[Steel Core](core.md) is bundled as Steel source in the parser. A bounded prefix of explicit `use core::...` declarations selects from four embedded modules before parsing the combined token stream. Module lexemes retain their static storage and the caller's tokens keep their original byte offsets. UTF-8 literals lower to a typed byte array borrowed as a shared slice. They use the existing MIR array initializer, guard and lifetime rules on both targets.

The parser supports `if` with chained `else if`, `while`, `loop`, `break` with an optional value, `continue`, mutable bindings and parameters, named struct literals, field access, references and assignment. Struct literals in conditions can be parenthesized to distinguish them from the following block.

Enums support unit variants and one typed payload per variant. `match` evaluates its input once. Each arm introduces a fresh binding scope and can produce a value or diverge. All returning arms agree on a type. Enums require all variants, booleans require both literals, and a catch-all binding or `_` covers every remaining case. Integer matches require a catch-all. Uncovered variants produce `E2025` with their names. Patterns after a catch-all and repeated literals or variants are rejected.

Fixed arrays use `[T; N]` and literals such as `[10, 20, 30]`. Shared slices use `&[T]`. Expressions can chain fields, indices and half-open ranges. The parser reports `E1005` when recursive syntax exceeds 40 levels or expression construction exceeds 64 levels. Array lengths, fields and payloads participate in the same by-value dependency analysis. Cycles and layout overflow are errors. See the [grammar](grammar.ebnf).

HIR uses IDs for functions, structs, enums, variants, locals, statements and expressions. Type checking resolves field indices, checks mutable places, requires boolean conditions, and checks return paths and loop result types. A diverging loop can satisfy a non-void return path.

Struct fields retain declaration order. The type checker computes size, alignment and offsets for the selected pointer width and passes these layouts to MIR and both backends. See [memory model](memory-model.md) for details and current reference restrictions.

## MIR and code generation

Structured expressions become basic blocks connected by `Branch` and `Goto`. Block parameters carry expression results at joins and loop exits. Mutable and address-taken values use stack slots. [The MIR specification](ir-spec.md) describes verification and optimization.

The native backend emits a relocatable object with the host ABI using Cranelift. Aggregate arguments are passed by address with value-copy semantics and aggregate results use a hidden destination pointer. The CLI can link the object with the system toolchain or write it directly with `--emit=obj`.

The Wasm backend emits a structured CFG dispatcher with `wasm-encoder`. Linear memory holds addressable values and a mutable global tracks the shadow stack. Aggregate copies and result destinations use linear-memory addresses. The normal WASI module exports `memory`, `main` and `_start`. An `i32` result is passed to the WASI Preview 1 `proc_exit` import. The capability-aware WASI intrinsics use `fd_write` and `clock_time_get` imports as needed. Every module carries a deterministic JSON custom section named `steel.manifest` with ABI version `0.1`, capabilities declared by `main`, and the maximum reachable call-path frame size or `"unbounded"` when the call graph recurses. The manifest schema and stack accounting are specified in [the MIR specification](ir-spec.md).

With `--agent`, the host fixes a closed Wasm interface. The compiler rejects capabilities, recursive reachability from `main`, and non-i32 interfaces. It exports only `main`, keeps memory private and meters every block dispatch. `check --agent` runs the same policy and Wasm emission checks without writing a module. [Host policy and limitations](agent-profile.md) describes how to run a fresh instance.

`-O0` leaves MIR unoptimized. Levels `-O1` through `-O3` enable scalar promotion, folding, CFG simplification and periodic reduction analysis. All three request Cranelift's speed setting for native objects.

Native `-O3` runs [bounded scalar inlining](ir-spec.md#native-inlining) on verified SSA before portable loop rewriting. It preserves the original function definitions and evaluates arguments exactly once. The inliner verifies the graph again after substitution. Small helpers inside a reduction can therefore participate in vectorization. Wasm uses the portable optimizer and keeps its call boundaries.

On x86-64 the [native selector](../crates/steel-codegen/src/native/fast.rs) can emit checked integer reductions, branchless selects and specialized periodic calculations. Selection is per function. A bounded register scheduler handles combinations of arithmetic, comparisons and selection. If it cannot keep the expression in volatile registers, the backend retains the Cranelift path. The [IR specification](ir-spec.md#native-x86-64-selection) describes the accepted operations and bounds proof.

On Windows and Linux x86-64 a [leaf emitter](../crates/steel-codegen/src/native/fast/x64.rs) uses the iced-x86 assembler for a small set of proven shapes. Cranelift's object module places these bytes under the original function symbol. The leaf emitter preserves the platform ABI without using the stack or calling any other function. The generic SIMD path and functions outside these templates use the regular Cranelift pipeline. The leaf emitter and the assembler are part of the native compiler's trusted code. Native machine code does not pass through the Wasm verifier.

| Native build option | Behavior at `-O3` |
| --- | --- |
| `--cpu=generic` (default) | Use the baseline architecture, including 128-bit SIMD on x86-64 |
| `--cpu=native` | Use AVX2 for supported reductions if the build host and OS support it, otherwise use the baseline |
| `--cpu=avx2` | Require host AVX2 support, report `E4016` if unavailable |

Feature detection uses Rust's runtime x86 feature detection at compilation. Generated objects contain no runtime CPU dispatch. Copy an AVX2 build only to a compatible machine. Selecting AVX2 allows instructions for eligible functions and leaves other code at the baseline. Use `compile_for_cpu` to opt in from the library. The existing `compile` API remains portable. Encoding failure produces `E4017`. Wasm and agent builds reject the CLI CPU option.

Wasm, including `--agent`, continues to use the portable graph. The native optimizer does not participate in Wasm metering, the capability policy or binary verification. Native code assumes trusted callers and valid slice descriptors. Use the [agent profile](agent-profile.md) to isolate generated computations.

The agent runner checks the final bytes with a separate `steel-verify` process. Its library has no dependencies on the compiler crates or a Wasm execution engine. It checks each function's dispatch loop, allowed instructions, frame reservation and direct call graph, then compares its results with the manifest. The runner passes the checked buffer to Node without reopening the file.

## Module analysis and profile feedback

At native x86-64 `-O3`, the selector builds a reverse call graph over the verified module. [Bottom-up analysis](../crates/steel-codegen/src/native/fast/fusion.rs) propagates summaries of pure scalar functions and compatible slice reductions into callers. It can replace up to eight adjacent loops or a chain of wrappers with one vector loop over the same range. It tracks the original length checks separately from the loads that remain after cancellation. In [streams.stl](../examples/streams.stl), two calls to a helper and another reduction become one traversal of two slices. All exported function definitions remain available. [Fusion rules](ir-spec.md#reduction-fusion) describe the dependence and bounds checks.

The library entry point `compile_profiled` accepts `Pgo::Off`, `Pgo::Generate` or `Pgo::Use(text)`. With generation enabled, Cranelift emits a call to a trusted host recorder at the entry of each eligible reduction. The recorder receives the function name and actual trip count. To measure nested invocations the instrumented functions keep their calls. Normal and feedback builds have no recorder dependency. The host controls collection, storage and reuse of the [histogram](performance.md#training-a-native-object). Names and lengths may reveal workload information.

Feedback can select a guarded fast path for a frequent length. It cannot add a capability, grant memory access, enable CPU features, change the ABI or disable MIR verification. The compiler never executes the training object. Both profile flags are restricted to native x86-64 `-O3` on Windows and Linux. Wasm and agent compilation exclude instrumentation and feedback.

## Commands and verification

```text
stl check program.stl
stl check program.stl --message-format=json
stl check examples/agent.stl --agent --message-format=json
stl build examples/agent.stl --agent -O2 -o computation.wasm
steel-verify computation.wasm --max-stack-bytes=65536
stl emit-mir program.stl --opt
stl build program.stl -o program.obj --target native --emit=obj
stl build program.stl -o program --target native -O2
stl build program.stl -o program.wasm --target wasm32-wasip1 -O2 --message-format=json
```

Exit status 0 indicates success, 1 indicates compilation, I/O or linking failure, and 2 indicates invalid arguments.

`cargo test --workspace` covers frontend diagnostics and snapshots, MIR verification and optimization, native object parsing, Wasm validation with `wasmparser`, and end-to-end execution when MSVC or another system linker and Node are available. `cargo fmt --all -- --check` checks formatting.

For reproducible compilation and execution measurements see [benchmarks](performance.md).

The first [bootstrap component](bootstrapping.md) is an import-free lexer written in Steel and compiled to Wasm by Stage 0. The production compiler still uses its Rust frontend.
