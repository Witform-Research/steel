# Steel bootstrapping plan

The compiler is intended to move from the Rust Stage 0 implementation to a self-hosted Stage 1 and then Stage 2. Stage 0 currently builds the core language subset through `steel-cli` and `steel-codegen`. The procedure below defines the future self-hosting workflow.

## Stages

1. **Stage 0 (`stl0`)** is the Rust compiler. It compiles the Steel compiler sources in `bootstrap/steel/` into a native `stl1` executable. The same stage will later be able to emit `wasm32-wasip1` modules.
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

The compiler source and required core library are still pending, so the driver cannot run yet.

## Current verification

`cargo test --workspace` verifies the Stage 0 frontend, MIR, native object generation and WASI module generation. The end-to-end tests exercise native linking and Wasm execution when the corresponding tools are available. Stage 1 and Stage 2 remain pending.

