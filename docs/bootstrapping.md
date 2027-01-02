# Steel bootstrapping plan

The compiler is intended to move from the Rust Stage 0 implementation to a self-hosted Stage 1 and then Stage 2. Stage 0 currently builds the core language subset through `steel-cli` and `steel-codegen`, including native and WASI output. The procedure below defines the future self-hosting workflow.

## Running the first Stage 1 component

[The lexer](../bootstrap/steel/lexer.stl) uses [Steel Core](core.md) to read its own UTF-8 source. The production frontend still runs the [Rust lexer](../crates/steel-lexer/src/lib.rs). The following commands build the host tools, check the lexer itself, list the tokens of one source file and run the differential tests. They require Node for Wasm execution.

```sh
cargo build --release -p steel-cli
node scripts/bootstrap.mjs check
node scripts/bootstrap.mjs lex examples/core.stl
cargo test -p steel-cli --test bootstrap
node --test scripts/bootstrap.test.mjs
node scripts/bench-bootstrap.mjs
```

The [host](../scripts/bootstrap.mjs) compiles the trusted repository lexer once per invocation and supplies named files as data. Only the lexer is executed. With no filenames the input is the lexer source. Place `--stl path` immediately after the mode to select another trusted Stage 0 compiler. The two modes operate on regular files of up to 1 MiB each.

- `lex` prints JSONL events with `file`, `kind`, `start` and `end`. Ranges are zero-based, half-open byte offsets. The last event is `Eof`. Token spellings remain in the input.
- `check` scans the complete file inside Wasm, reports individual lexical errors if present and prints a summary with byte length, non-EOF event count and error count. Syntax and types remain the responsibility of `stl check`.
- Exit status 0 means lexical success, 1 signals errors in the input and 2 signals a host, usage or compiler failure. The scanner resumes after unexpected characters (`E0001`), unterminated comments (`E0002`), unterminated text (`E0003`) and invalid escapes (`E0004`). Malformed UTF-8 is rejected before scanning, including inside comments. `InvalidUtf8` marks the first byte of the invalid sequence.

### Host interface

The Wasm module has no imports or requested capabilities. The host grows memory above the complete 1 MiB shadow stack and reserves a single reusable area for a slice descriptor, a result and the source bytes. The descriptor holds a little-endian 32-bit address and length. Aggregate results take a hidden destination pointer. `lex_next` returns a 12-byte `Token` containing a one-byte enum tag at offset 0 and two 32-bit offsets at 4 and 8. `lex_stats` returns two 32-bit counts. The JS mapping and the Steel enum must stay in declaration order. These details belong to the current wasm32 bootstrap interface.

The host validates token offsets, progress and tags. Replacing a source invalidates active iterators. The normal WASI shadow stack guard still applies to exported functions. The manifest reports the bound from `main` and does not certify calls made directly to other exports. Use trusted compiler and lexer sources. The scanner does not grant a source file any execution privileges.

### Remaining milestones

1. Build a parser over the token cursor. Give syntax nodes and diagnostics bounded storage, use indices and test recovery on malformed and deeply nested input.
2. Define how to compose multiple source files and how a compiler process reads arguments and opens input and output files under explicit permissions. Keep file access outside the pure frontend.
3. Port type checking, lowering and one target. Compare diagnostics and program behavior with Stage 0. Measure compilation time, peak memory and emitted code on these programs alongside the kernel benchmarks.
4. Implement deterministic output and the compiler entry point, then run the stage comparisons below. Identical compiler binaries alone cannot establish source-level correctness.

## Stages

1. **Stage 0 (`stl0`)** is the Rust compiler. Its future bootstrap role is to compile the Steel sources in `bootstrap/steel/` into a native `stl1` executable.
2. **Stage 1 (`stl1`)** is that output binary. Its complete compiler implementation must use only the documented Steel v0.1 subset and the bootstrap runtime subset. It compiles the same sources to create `stl2`.
3. **Stage 2 (`stl2`)** is the Stage 1 output. It recompiles the same compiler sources into `stl3` for a second-generation self-host check.

The first reproducibility gate compares SHA-256 of `stl1` and `stl2` produced from the same sources, target, compiler options, standard library, and deterministic build configuration. A successful comparison is evidence of reproducibility for that configuration; it is not by itself proof that the compiler is correct or free from a compromised Stage 0.

## Required deterministic build conditions

- Pin target triple, optimization level, runtime/stdlib sources, and compiler flags for every stage.
- Sort filesystem/module discovery and symbol emission consistently; do not depend on hash-map iteration order.
- Exclude build timestamps, absolute source paths, and environment-specific metadata from executable content. Normalize debug paths when debug info is enabled.
- Make codegen and linker options explicit. Record tool versions and target linker identity alongside the hash report.
- Use byte-for-byte output comparison; do not compare only program behavior or file metadata.

## PowerShell driver

The driver is checked in as [`scripts/bootstrap.ps1`](../scripts/bootstrap.ps1) and names the future CLI contract. The self-hosted compiler sources and the `--deterministic` option remain planned.

```powershell
param(
    [string]$Stl0 = "target/release/stl.exe",
    [string]$Source = "bootstrap/steel/main.stl",
    [string]$OutputDirectory = "build/bootstrap"
)

$ErrorActionPreference = "Stop"
$Stl0 = [System.IO.Path]::GetFullPath($Stl0)
$Source = [System.IO.Path]::GetFullPath($Source)
$OutputDirectory = [System.IO.Path]::GetFullPath($OutputDirectory)
$Stl1 = Join-Path $OutputDirectory "stl1.exe"
$Stl2 = Join-Path $OutputDirectory "stl2.exe"
$Stl3 = Join-Path $OutputDirectory "stl3.exe"

if (-not (Test-Path -LiteralPath $Stl0 -PathType Leaf)) { throw "Stage 0 compiler not found: $Stl0" }
if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) { throw "Bootstrap source not found: $Source" }
New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null

& $Stl0 build $Source --target native -O2 --deterministic -o $Stl1
if ($LASTEXITCODE -ne 0) { throw "Stage 0 failed to produce Stage 1 (exit $LASTEXITCODE)" }
& $Stl1 build $Source --target native -O2 --deterministic -o $Stl2
if ($LASTEXITCODE -ne 0) { throw "Stage 1 failed to produce Stage 2 (exit $LASTEXITCODE)" }
& $Stl2 build $Source --target native -O2 --deterministic -o $Stl3
if ($LASTEXITCODE -ne 0) { throw "Stage 2 failed to produce Stage 3 (exit $LASTEXITCODE)" }

$Hash1 = (Get-FileHash -LiteralPath $Stl1 -Algorithm SHA256).Hash
$Hash2 = (Get-FileHash -LiteralPath $Stl2 -Algorithm SHA256).Hash
$Hash3 = (Get-FileHash -LiteralPath $Stl3 -Algorithm SHA256).Hash
"stl1  $Hash1"
"stl2  $Hash2"
"stl3  $Hash3"
if ($Hash1 -ne $Hash2) { throw "Stage 1 and Stage 2 differ: determinism gate failed" }
if ($Hash2 -ne $Hash3) { throw "Stage 2 and Stage 3 differ: steady-state gate failed" }
"Bootstrap determinism verified."
```

The lexer and initial Core modules are available. The complete compiler entry point and deterministic CLI option are still missing, so the PowerShell driver cannot run the self-hosting sequence yet.

## Current verification

`cargo test --workspace` verifies the Stage 0 frontend, MIR, native object generation and WASI module generation. The end-to-end tests exercise native linking and Wasm execution when the corresponding tools are available. Full Stage 1 and Stage 2 compilers remain pending.
