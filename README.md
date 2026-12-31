# Steel

Steel is a systems-language compiler. The Rust Stage 0 workspace compiles functions, structured control flow, structs, enums, exhaustive matches, arrays, shared slices and basic references to native objects, executables and WebAssembly.

```steel
fn main() -> i32 {
    let answer: i32 = 40 + 2;
    answer
}
```

## Running agent-generated code

The host can require a WebAssembly module with no imports, a single integer interface, fixed private memory and an execution budget. The example takes the input `2` and prints `42`. For small domains the host can also check every input against an independent policy and retain a data table for deployment.

```powershell
cargo build --release -p steel-cli
node scripts/run-agent.mjs examples/agent.stl --max-stack-bytes=65536 2
node scripts/run-agent.mjs examples/agent.stl --table examples/agent.policy.json
node --test scripts/agent.test.mjs
```

Read the [host requirements and limits](docs/agent-profile.md) before using untrusted source. The [performance report](docs/performance.md) includes reproducible compiler and runtime benchmarks.

The release build includes `steel-verify`. The runner requires this independent binary to validate the Wasm module, metering and stack requirements before instantiation.

## Performance

On x86-64, native `-O3` can [fuse independent reductions](examples/fusion.stl) over a shared slice, including calls through intermediate functions. Optional [profile feedback](docs/performance.md#training-a-native-object) specializes frequent loop lengths. The host records training observations. Generated code checks the actual length before taking a specialized path.

Native `-O3` inlines small pure integer helpers. On x86-64 it can vectorize checked `i32` slice reductions, including [squared differences, deviations and weighted sums](examples/kernels.stl). Optimized builds also combine repeating sums and affine recurrences. Other patterns keep the regular compiler path. The restricted agent profile continues to run in metered WebAssembly.

Build and compare the [slice examples](examples/simd.stl) and periodic loops against optimized Rust, including controls with the same mathematical transformations.

```sh
cargo build --release -p steel-cli
node scripts/bench-simd.mjs
node scripts/bench-suite.mjs
```

On Windows and Linux x86-64 the default `--cpu=generic` keeps the 128-bit baseline. Use `--cpu=native` at `-O3` for AVX2 when the host supports it. Use `--cpu=avx2` to require that support. Run AVX2 objects only on compatible systems. The option applies to native builds only.

```sh
target/release/stl build examples/simd.stl -O3 --cpu=native --emit=obj -o simd.o
node scripts/bench-report.mjs --avx2
node scripts/bench-report.mjs docs/benchmarks/periods1-windows.txt
node scripts/bench-kernels.mjs --avx2
node scripts/bench-fusion.mjs --avx2
node scripts/bench-leaves.mjs
node scripts/bench-streams.mjs
node scripts/bench-consistency.mjs docs/benchmarks/periods1-windows.txt docs/benchmarks/periods2-windows.txt docs/benchmarks/periods3-windows.txt
```

The 40-case report enables AVX2 for both Steel and Rust. The [leaf benchmark](scripts/bench-leaves.mjs) also checks [composed scalar expressions](examples/scalars.stl) against Rust compiled from the same source. The separate [stream benchmark](scripts/bench-streams.mjs) compares multi-function Steel programs with manually fused Rust formulas. Pass two Steel compiler paths to compare builds. See [measurements and limitations](docs/performance.md) for timings, short [leaf functions](examples/small.stl) and the cases Rust wins. The [recurrence benchmark](scripts/bench-recurrences.mjs) accepts two compiler paths and gives Rust the same cycle skipping and five-bit tables as Steel.

One example sums the product of two repeating signals. A billion requested samples produce `1999999997`. The optimizer evaluates only one 15-element period. The host requires zero bytes of shadow stack.

```powershell
node scripts/run-agent.mjs examples/periodic.stl --max-stack-bytes=0 1000000000
```

## Build and use

```powershell
cargo run -p steel-cli -- check program.stl
cargo run -p steel-cli -- emit-mir program.stl --opt
cargo run -p steel-cli -- build program.stl -o program.obj --emit=obj
cargo run -p steel-cli -- build program.stl -o program.wasm --target wasm32-wasip1 -O2
cargo test --workspace
cargo fmt --all -- --check
```

Native executable builds require a system linker. Use `--emit=obj` to produce a relocatable object. See [architecture](docs/architecture.md) for target behavior and [bootstrapping](docs/bootstrapping.md) for the self-hosting plan.
