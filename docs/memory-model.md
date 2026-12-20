# Steel memory model

## Current representation

Steel stores struct fields in declaration order. Each field starts at the next offset aligned to its own alignment. Struct alignment is the maximum field alignment, or 1 for an empty struct. The final size is rounded up to that alignment. Nested structs use their computed layouts. Recursive by-value definitions are rejected.

| Type | Size in bytes | Alignment in bytes |
| --- | --- | --- |
| `u8`, `bool` | 1 | 1 |
| `i32` | 4 | 4 |
| `i64`, `f64` | 8 | 8 |
| `[T; N]` | `size(T) * N` | `align(T)` |
| `&[T]` | Two pointer-sized words | One pointer-sized word |
| `usize`, `&T`, `&mut T` | Target pointer width / 8 | Target pointer width / 8 |
| `FsReadCap`, `FsWriteCap`, `NetCap`, `EnvCap`, `ClockCap` | 0 | 1 |

The type checker computes layouts for the target pointer width. Native builds use the host width and Wasm uses 32 bits. Field offsets and sizes travel with MIR and are checked before code generation. This layout is a Steel layout and has no public C ABI guarantee.

## Enums and sequences

An enum's zero-based tag starts at offset zero. Up to 256 variants use a one-byte tag, larger enums use four bytes. The payload starts after the tag rounded up to the maximum payload alignment. All variants share that storage. The enum alignment is the maximum of the tag and payload alignments. The size includes the largest payload and final padding to the enum alignment. For example, `enum E { A, B(i64) }` occupies 16 bytes with its payload at offset 8. Only a matching arm can access the active payload. Padding and inactive payload bytes have no language-level value.

Arrays store elements consecutively. Empty arrays have size zero and retain element alignment. An addressable zero-size slot reserves at least one byte before frame rounding. Capabilities never receive slots. Slices contain a data address and element count, in that order. Passing a slice copies these two words. The elements remain in the original allocation. Slicing uses half-open bounds with defaults of zero and the current length. A slice of a slice advances the data address by `start * size(T)` and sets the count to `end - start`. A one-past-the-end empty slice is valid.

Indexing accepts `usize` and `i32`. Negative signed indices trap before conversion. A read or write requires `index < len`. A range requires `start <= end <= len`. The compiler emits guards before computing element addresses. Optimizations may discharge a guard with a verified constant or unsigned remainder bound. Failure traps on both targets. Slices are read-only and follow lexical escape checks, including slices of local array literals. Slices cannot be returned or stored inside aggregates. Arrays, enum payloads and slices reject capability elements with `E0402`.

## Values and references

Struct, array and enum assignment, argument passing and return use value-copy semantics. Mutating a copied struct leaves the original unchanged. A reference contains the address of an initialized place. `&mut` requires a mutable place, and writing through `&T` is rejected. Field access through a reference addresses the corresponding field.

The current reference checker tracks lexical origins to reject references escaping their local scope. References can be passed to functions. Reference return types, reference fields and nested reference types are currently rejected. The checker does not implement a complete exclusive-borrow or non-lexical lifetime analysis.

Mutable bindings and address-taken locals occupy MIR stack slots. Scalar values that do not need storage remain SSA values. Aggregates occupy addressable storage. Optimization may promote private scalar slots to SSA. MIR verification checks memory operation types and address mutability.

## Capabilities

Capability types are zero-sized authority tokens, with size 0 and alignment 1. A capability can enter a function only through an immutable parameter (or a future explicitly authorized intrinsic signature). It may be forwarded directly to another function, but source code cannot construct one from a literal or a type name, bind one with `let`, put one in a struct or global, mutate it, or return it. This is a restricted scoped-borrow model: passing a parameter does not consume it, while each callee must declare the authority it needs. `wasi_write_byte` requires `FsWriteCap`; `wasi_clock_now` requires `ClockCap`. An unauthorized intrinsic call is a type error (`E0401`); attempts to manufacture or store a capability are rejected with `E0402`.

Backends erase capability parameters completely: they occupy no local, stack slot, native ABI argument, or Wasm parameter. The Wasm `steel.manifest` records the exact capabilities declared by `main`, so a host can grant or reject that module before execution. The manifest and static shadow-stack limit are described in [the MIR specification](ir-spec.md).

## Native

Cranelift creates aligned stack slots. Field addresses add the computed offset to the base pointer. Scalar loads and stores use aligned memory operations. Aggregate copies transfer the layout's bytes. References use native pointers. Aggregate arguments and results use addresses with a hidden result destination for aggregate returns.

## WebAssembly

In WASI mode, Wasm references and addresses are `i32` offsets into exported linear memory. A mutable global shadow stack pointer starts at 1 MiB and grows down. Each function reserves an aligned frame for its slots and restores the pointer on normal return. A frame larger than the stack is rejected during emission. Exhausting the stack at runtime traps.

Wasm locals hold SSA values and CFG block arguments. A structured dispatcher implements block transitions. Aggregate copies use `memory.copy`, including copies to the hidden result destination. The generated module uses WASI Preview 1 for the process exit code. `wasi_write_byte` writes one byte to standard output through `fd_write`; `wasi_clock_now` returns the real-time clock in nanoseconds through `clock_time_get`. Only the imports actually used by the module are emitted.

In [agent mode](agent-profile.md), linear memory is private with a fixed minimum and maximum of `ceil(max_stack_bytes / 65536)` pages. The shadow stack starts at the exact statically computed bound. A zero-frame computation can have zero pages. The 1 MiB ceiling applies to linear memory in this profile. The engine's native call stack, Wasm locals, code and compiler memory are separate resources. Discard the instance on any trap, since a trap can interrupt normal frame restoration.
