# Steel performance measurements

Compilation latency, generated code speed, and the cost of running a restricted agent are different measurements. [Rattle's README](https://github.com/anthropics/rattle/blob/main/README.md) describes a goal of ten times faster debug builds and sub-100 ms incremental builds. Steel Stage 0 performs a fresh compilation per CLI call. None of the following numbers measure Rattle or incremental compilation.

## Reproduce

From the repository root, with Node, Rust and the system linker available, run

```sh
cargo build --release -p steel-cli
node scripts/bench-native.mjs
node scripts/bench-suite.mjs
node scripts/bench-simd.mjs
cargo build -p steel-cli
node scripts/bench-check.mjs target/debug/stl
```

Use `target/debug/stl.exe` on Windows. The native benchmark can take an optional path to an earlier release build of `stl` as its first argument. The check benchmark accepts one or more compiler paths in the same build profile. Both scripts rotate invocation order, discard warmup and print raw samples. Run on an otherwise idle machine. Treat cross-run comparisons cautiously as system load and CPU frequency varied substantially here.

## Stage 1 lexer throughput

Run `cargo build --release -p steel-cli`, then `node scripts/bench-bootstrap.mjs` and `node scripts/bench-bootstrap.mjs --reverse`. The streaming path materializes every token in JavaScript. The batch path returns counts from the same Steel lexer in Wasm and lets the host request detailed spans on errors. Both timings include copying the input and validating UTF-8. The benchmark checks event counts and rejects errors, excludes compilation and file I/O, and measures valid input only. Each run alternates order and reports median time per file over 14 passes after four warmups.

On Windows x64, Node v24.16.0, i5-12450HX pinned to logical CPU 2, Wasm `-O3`, the reduction in elapsed time relative to streaming was as follows.

| Input | Bytes | [Stream first](benchmarks/lexer1-windows.txt) | [Batch first](benchmarks/lexer2-windows.txt) |
| --- | ---: | ---: | ---: |
| Lexer source | 8,217 | 3.5% | 28.6% |
| Core modules | 5,357 | 5.3% | -6.8% |
| Lexer source × 32 | 262,944 | 18.5% | 13.0% |
| Unicode and comments | 102,400 | 5.5% | 15.2% |

These runs measure the cost of crossing the host boundary for each token. The small Core input changed direction between runs. The largest file took 13.0–18.5% less time in batch mode. This experiment makes no comparison with the Rust lexer or with the 40 generated-code benchmarks. Source byte counts can vary with checkout line endings.

## Combined comparisons and periodic prefixes

The [scalar selector](ir-spec.md#arithmetic-in-a-scalar-selection) follows one comparison through an inlined arithmetic expression. In the Windows x86-64 object, `add(score(x,y),smaller(x,y))` fell from 12 instructions (32 bytes) to four (9 bytes) including the return. The final body computes `4*x+y` and `x-y`, selecting the latter from the signed flags of the subtraction. A reversed minimum uses the same lowering. The native tests check the instruction sequences and compare exported functions with wrapping arithmetic on extreme and pseudorandom inputs.

Standalone `add` still has identical machine code in both compilers (`8d 04 11 c3`). Steel now compares the two register arguments before the move in `smaller`. Both compilers use four instructions. Standalone `score` retains its previous six instructions. These indirect-call timings include the caller and are sensitive to code placement. An isolated win for identical bytes cannot establish a compiler advantage.

For `mixed`, counts below one period bypass the entire full-period polynomial. Three coefficient columns let the prefix use memory operands for multiply and add. The 15-residue table grows from 120 to 180 bytes. The original full-width quotient, remainder and slice guards are unchanged. Exploratory trials of an extra reciprocal path for small counts and six AVX2 accumulators for sums showed no consistent advantage and were dropped.

### Original matrix

Three consecutive invocations of `node scripts/bench-report.mjs --avx2` ran on logical CPU 2 of an Intel Core i5-12450HX, Windows x86-64, Rust 1.99.0. The previous Steel build was `7b09443`. The matrix inputs, Rust implementations, timing loops and scoring are unchanged. Steel used `-O3 --cpu=avx2` without a profile. Rust used `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`.

| Run | Steel lower median | Rust lower median | Steel lower all three rounds |
| --- | ---: | ---: | ---: |
| [1](benchmarks/selection1-windows.txt) | 38 | 2 | 34 |
| [2](benchmarks/selection2-windows.txt) | 39 | 1 | 35 |
| [3](benchmarks/selection3-windows.txt) | 36 | 4 | 34 |

The [consistency check](../scripts/bench-consistency.mjs) reports **35/40** cases with a lower Steel median in every run, **32/40** with a lower time in all nine rounds and **333/360** individual wins. The [preceding series](#recurrence-cycles-and-scalar-results) recorded 33, 27 and 317. Both aligned sums, `cycle4 4096` and `mixed 65536` regained all three medians. Aligned `dot 4096` and `positive 4096` lost that distinction. Code for the SIMD reductions and `cycle4` was unchanged. The table gives median percentage of time saved relative to Rust. Negative values favor Rust.

| Case | Run 1 | Run 2 | Run 3 | Steel medians | Steel rounds |
| --- | ---: | ---: | ---: | ---: | ---: |
| `sum 4096 aligned` | 2.3% | 7.5% | 6.1% | 3/3 | 7/9 |
| `sum 65536 aligned` | 6.5% | 3.2% | 8.2% | 3/3 | 8/9 |
| `dot 4096 aligned` | -1.7% | 0.3% | -4.1% | 1/3 | 4/9 |
| `positive 4096 aligned` | 7.5% | 8.4% | -1.5% | 2/3 | 5/9 |
| `cycle4 4096` | 12.3% | 12.0% | 24.7% | 3/3 | 9/9 |
| `mixed 65536` | 11.4% | 10.0% | 7.9% | 3/3 | 9/9 |
| `add` | 3.3% | 4.2% | -8.2% | 2/3 | 5/9 |
| `smaller` | -7.4% | 8.4% | -0.5% | 1/3 | 3/9 |
| `score` | 9.0% | -18.5% | 0.8% | 2/3 | 5/9 |

### Same-process comparison

The expanded [leaf driver](../scripts/bench-leaves.mjs) adds four scalar compositions and six mixed-period workloads. It rotates two Steel builds and Rust through the same indirect calls and checks returned values before timing. The Rust mixed control uses the same polynomial identity with three coefficients per row. The matrix retains its separate Rust implementation with padded rows. These additional measurements are excluded from the 40 cases.

Each cell shows median nanoseconds per call in [original](benchmarks/selection-pair1-windows.txt) / [reversed](benchmarks/selection-pair2-windows.txt) Steel link order.

| Case | Steel `7b09443` | New Steel | Rust |
| --- | ---: | ---: | ---: |
| `add ramp` | 1.190 / 1.602 | 1.187 / 1.431 | 1.160 / 1.440 |
| `smaller ramp` | 0.958 / 1.226 | 0.937 / 1.157 | 1.015 / 1.162 |
| `score ramp` | 0.988 / 0.925 | 0.971 / 0.928 | 1.291 / 0.962 |
| `credit` | 1.395 / 1.222 | 1.187 / 1.210 | 1.133 / 1.173 |
| `reverse_credit` | 2.093 / 1.546 | 1.328 / 1.552 | 1.391 / 1.421 |
| `mixed 4096` | 1.764 / 1.734 | 1.648 / 1.609 | 1.714 / 1.686 |
| `mixed 65536` | 1.636 / 1.720 | 1.821 / 1.781 | 1.818 / 1.885 |

Steel won 75/112 comparisons against Rust and 55/112 against the previous compiler across the full supplemental set. The shorter `credit` beat previous Steel in both orders but trailed Rust in both. The four mixed sizes in the original matrix won 36/36 rounds. In the supplemental driver `mixed 65536` was slower than previous Steel in both orders and split its wins against Rust. The separate measurements limit what can be inferred from the matrix alone.

To repeat the supplemental comparison, preserve the previous compiler as `baseline.exe`, build the current release and run both orders. On Linux omit the executable suffix.

```sh
node scripts/bench-leaves.mjs baseline.exe target/release/stl.exe
node scripts/bench-leaves.mjs target/release/stl.exe baseline.exe
node scripts/bench-consistency.mjs docs/benchmarks/selection1-windows.txt docs/benchmarks/selection2-windows.txt docs/benchmarks/selection3-windows.txt
```

## Recurrence cycles and scalar results

The [new native lowering](ir-spec.md#avx2-reductions-and-register-use) recognizes when a conditional accumulator returns to exactly the same state after two complete periods. It skips only further complete pairs and executes the remainder. A loop that never repeats still takes linear time. For [affine feedback](../examples/recurrences.stl), the x86-64 emitter accumulates a geometric sum with five-bit digits, multiplies by the whole-period difference once and bypasses an empty tail. For the four-step example this trades a 1024-byte digit table for a 1792-byte one.

The runs below used Windows x86-64 on logical CPU 2 of an Intel Core i5-12450HX with Steel `-O3 --cpu=avx2` without a profile and Rust 1.99.0 with `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`. The baseline was `fa0ea8a`. The original matrix, inputs and Rust controls were unchanged. Separate exploratory timings compared four- and five-bit digits on other lengths. Those timings are excluded from the counts.

### Original matrix

| Run | Steel lower median | Rust lower median | Tie | Steel lower all rounds | Feedback 65536 time saved | Branch 64 time saved |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [1](benchmarks/periods1-windows.txt) | 36 | 4 | 0 | 31 | 31.8% | 75.4% |
| [2](benchmarks/periods2-windows.txt) | 36 | 3 | 1 | 29 | 32.0% | 76.3% |
| [3](benchmarks/periods3-windows.txt) | 36 | 4 | 0 | 31 | 32.7% | 75.6% |

The [consistency check](../scripts/bench-consistency.mjs) gives **33/40** strict median wins in all three reports, **27/40** wins across all nine rounds and **317/360** individual wins. The [preceding series](#overlapping-dot-products-and-fused-vector-loads) had 35, 21 and 313 respectively. Both targeted loops won nine rounds each. The scalar totals were 6/9 for `add`, 4/9 for `smaller` and 2/9 for `score`. None of the three won every median. The other inconsistent medians were aligned `sum` at 4096 and 65536, `cycle4 4096` and `mixed 65536`.

The matrix's Rust branch control unrolls a period and executes every update. Its feedback control uses four-bit tables. The reported branch savings largely reflect early repetition for seeds between −15 and 15. The displayed 100.0% at 65536 is rounding. The calls still take time. For a comparison with the same shortcuts in both compilers use the following supplemental runs.

### Matched recurrence and scalar measurements

The [recurrence driver](../scripts/bench-recurrences.mjs) gives Rust explicit two-period skipping, a five-bit geometric sum table and a direct return for complete periods. Both Steel compilers receive the same source loops. All three implementations link into a single process with the same C ABI. A direct source computation checks results before timing. The driver checks timed checksums, calibrates repetitions, rotates calls and discards a warmup rotation. The two figures per cell are medians in nanoseconds per call in [forward](benchmarks/periods-pair1-windows.txt) / [reverse](benchmarks/periods-pair2-windows.txt) Steel link order. The small seed sequence matches the original branch sequence. The wide sequence takes successive wrapping multiples of 1640531513.

| Workload | Steel fa0ea8a | New Steel | Hand-optimized Rust |
| --- | ---: | ---: | ---: |
| `feedback 65535` | 3.144 / 3.845 | 2.422 / 2.458 | 2.173 / 2.330 |
| `feedback 65536` | 3.177 / 3.846 | 1.708 / 2.297 | 2.148 / 2.968 |
| `feedback 65537` | 3.091 / 2.957 | 2.168 / 2.169 | 2.164 / 2.130 |
| `feedback varying` | 3.540 / 4.018 | 2.345 / 2.546 | 2.606 / 2.843 |
| `swing small 64` | 37.989 / 31.547 | 9.874 / 7.995 | 11.389 / 9.673 |
| `swing wide 64` | 35.639 / 27.075 | 14.769 / 12.361 | 20.082 / 14.565 |
| `swing small 65536` | 37899.414 / 35932.812 | 8.064 / 8.286 | 9.519 / 9.558 |
| `swing wide 65536` | 35867.773 / 36045.703 | 30.571 / 32.645 | 34.718 / 37.216 |
| `reverse_cap` | 1.209 / 1.147 | 1.141 / 1.140 | 1.176 / 1.143 |
| `reverse_add` | 1.141 / 1.174 | 1.144 / 1.139 | 1.162 / 1.168 |
| `double_score` | 1.777 / 1.183 | 1.162 / 1.227 | 1.172 / 1.219 |

Across all 18 supplemental cases and both link orders, Steel beat Rust in 29/36 comparisons and previous Steel in 30/36. Compared with Rust using the same identities, the time saved was **20–23%** for `feedback 65536` and **13–17%** for `swing small 64`. Rust led in both orders for the neighboring counts 65535 and 65537. At 63, the new compiler was slower than previous Steel in both runs. The results are specific to these inputs and this machine.

The [leaf runs](benchmarks/periods-leaves1-windows.txt) in [both orders](benchmarks/periods-leaves2-windows.txt) include ramp and varying inputs. The standalone addition is already one `lea` and a return in both compilers. Steel can now reuse one selected value for a double or square and keep an argument in place when it appears before a more complex commutative operand. Wins of a few picoseconds for isolated calls are sensitive to placement and timing variation.

To repeat the paired tests, save the previous release as `target/baseline.exe` before rebuilding. Run the following commands, then reverse the two paths for each script. Omit the executable suffix on Linux.

```sh
node scripts/bench-recurrences.mjs target/baseline.exe target/release/stl.exe
node scripts/bench-leaves.mjs target/baseline.exe target/release/stl.exe
```

## Overlapping dot products and fused vector loads

The [dot benchmark](../scripts/bench-simd.mjs) uses two views of one array in the aligned case. Their starts are eight `i32` elements apart. The [whole programs](../examples/streams.stl) also exercise fusion across function calls and adjacent loops, with inputs from separate allocations. The original 40 cases, the Rust implementations, the input layouts and all timing scripts stayed unchanged.

These measurements used logical CPU 2 of an Intel Core i5-12450HX on Windows x86-64. Steel used `-O3 --cpu=avx2` without a profile. Rust 1.99.0 used `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`. Other build activity on the machine overlapped parts of this experiment. Absolute times varied substantially. Compare implementations within one process and treat small differences cautiously.

### Reusing checked reads

The [AVX2 emitter](ir-spec.md#avx2-reductions-and-register-use) tests for overlap after at least eight complete 64-element batches remain. Both descriptors must cover the full range. For 4096 aligned elements one vector apart the first vector is loaded once, then each of 512 new vectors supplies one product and remains available for the next. This takes 513 vector loads instead of 1024. Each batch finishes with the carry in the same register. Two batches share a loop branch, with a direct entry into the second half for odd counts. Non-overlapping inputs retain independent cursors.

The [tests](../crates/steel-codegen/src/native/fast/tests.rs) decode all three window loops and check the bounds guard, the odd entry, the addresses and the number of loads and products. The [execution fixture](../crates/steel-cli/tests/fixtures/leaf_abi.rs) checks both address orders, alignment prefixes, every remainder near the new threshold, separate buffers and short-input traps.

### Evaluation method

The baseline is `eb250c5`. For the paired measurements, save its release executable as `target/before-window.exe` and rebuild the current release. Run each command twice, reversing the two paths for the second run.

```sh
node scripts/bench-leaves.mjs target/before-window.exe target/release/stl.exe
node scripts/bench-streams.mjs target/before-window.exe target/release/stl.exe
```

The first implementation reused loads with one batch per branch. It won only 4/9 rounds for aligned dot at 4096, despite halving the number of loads. The [first](benchmarks/window1-windows.txt), [second](benchmarks/window2-windows.txt) and [third](benchmarks/window3-windows.txt) reports, [leaf runs](benchmarks/window-leaves1-windows.txt) in [both orders](benchmarks/window-leaves2-windows.txt) and [stream runs](benchmarks/window-streams1-windows.txt) in [both orders](benchmarks/window-streams2-windows.txt) retain those observations. We then compared issuing two independent products at a time with sharing a branch across two batches on lengths from 512 to 32768 excluding 4096. The paired batches won more often across these lengths. All final numbers below come from fresh runs. Since the original matrix informed this iteration, they measure repeatability on this machine and do not establish performance on unseen workloads.

### Final measurements

Each paired table reports median nanoseconds per call with the previous Steel object linked first / second. The [leaf driver](../scripts/bench-leaves.mjs) checks inputs from the same allocation and from independent allocations. A lag of 8 means that the second slice begins eight elements after the first. See the [forward](benchmarks/window-final-leaves1-windows.txt) and [reverse](benchmarks/window-final-leaves2-windows.txt) runs for every offset.

| Workload | Steel eb250c5 | New Steel | Rust |
| --- | ---: | ---: | ---: |
| `dot 4096 lag 0` | 136.499 / 164.575 | 139.526 / 160.718 | 139.917 / 166.174 |
| `dot 4096 lag 1` | 161.914 / 179.028 | 162.842 / 179.639 | 161.462 / 181.567 |
| `dot 4096 lag 8` | 136.609 / 158.191 | 136.865 / 157.703 | 136.719 / 158.203 |
| `dot 4096 lag -8` | 136.902 / 150.415 | 138.416 / 151.929 | 137.634 / 152.100 |
| `dot 4096 lag 16` | 140.710 / 147.888 | 141.553 / 150.610 | 138.098 / 168.140 |
| `dot 4096 lag 24` | 140.820 / 158.899 | 140.369 / 157.556 | 142.773 / 159.485 |
| `dot 4096 lag 8192` | 138.403 / 200.977 | 136.816 / 210.986 | 141.089 / 230.005 |
| `dot split 4096 +0B` | 140.088 / 157.031 | 140.320 / 157.056 | 143.762 / 156.458 |
| `dot split 4096 +4B` | 163.586 / 170.056 | 163.721 / 173.035 | 164.685 / 176.050 |

Across these 18 comparisons, Steel beat Rust in 13 and the previous compiler in five. At lag 8 the difference from Rust was under 0.4% in both orders, with a different winner in each. The 64-byte aligned start in this driver and the 32-byte alignment requested by the original matrix can produce different placements. The lower load count is verifiable, but the timing advantage for this size does not generalize across drivers.

### Complete programs

In [these programs](../examples/streams.stl), short expression schedules process eight vectors per iteration. A single-use read can become the right memory operand of the following instruction. In `features`, a batch of 64 elements uses eight explicit loads and eight adds with memory operands. The number of elements read stays the same. In `pipeline` and `stages` both operands are reused, so the compiler keeps them in registers.

The [stream driver](../scripts/bench-streams.mjs) checks full program results against hand-fused Rust and rotates timing order. See the [forward](benchmarks/window-final-streams1-windows.txt) and [reverse](benchmarks/window-final-streams2-windows.txt) runs for all 18 inputs in each order.

| Workload | Steel eb250c5 | New Steel | Rust |
| --- | ---: | ---: | ---: |
| `pipeline 4096` | 212.488 / 209.534 | 203.149 / 208.655 | 206.299 / 209.534 |
| `pipeline 65536` | 4085.938 / 4105.859 | 3840.234 / 4176.172 | 4328.516 / 4117.969 |
| `stages 4096` | 211.462 / 214.734 | 205.164 / 205.237 | 203.528 / 208.716 |
| `stages 65536` | 4244.922 / 4088.672 | 3873.438 / 3991.016 | 4153.125 / 4069.141 |
| `features 4096` | 170.667 / 174.683 | 166.199 / 170.544 | 175.354 / 173.364 |
| `features 65536` | 4033.594 / 3986.719 | 3640.234 / 3718.164 | 4010.938 / 3976.953 |
| `weighted 4096` | 160.742 / 166.602 | 164.221 / 159.204 | 163.940 / 161.731 |
| `weighted 65536` | 3715.625 / 3703.516 | 3834.180 / 3697.852 | 4032.812 / 3909.766 |
| `envelope 4096` | 183.960 / 180.701 | 187.354 / 180.786 | 183.105 / 182.458 |
| `envelope 65536` | 4050.000 / 4027.734 | 4055.469 / 4022.656 | 4580.469 / 4503.125 |

Across all six programs, three sizes and two link orders, the new compiler beat Rust in **30/36** comparisons, tied once at the reported precision and beat previous Steel in 24/36. `pipeline` and `features` at 4096 beat both alternatives in both orders. At 65536, `features` used 6.5–9.2% less time than Rust. The winner against Rust varied with link order for `stages`, `weighted` and `envelope` at 4096 and for `pipeline` at 65536.

### Original matrix after pairing batches

The [consistency script](../scripts/bench-consistency.mjs) recomputes strict wins from the unrounded ratios of the raw times. Each run has three rounds. The additional whole-program and leaf measurements do not contribute cases to the matrix. The last column gives the median percentage of time saved relative to Rust for aligned `dot 4096`.

| Report | Steel lower median | Rust lower median | Tied | Steel lower every round | Aligned dot 4096 |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Run 1](benchmarks/window-final1-windows.txt) | 37 | 3 | 0 | 25 | 2.5% |
| [Run 2](benchmarks/window-final2-windows.txt) | 36 | 4 | 0 | 28 | 7.4% |
| [Run 3](benchmarks/window-final3-windows.txt) | 38 | 2 | 0 | 31 | 1.8% |

Steel led all three medians in **35/40** cases, including all 21 SIMD cases, and won **21/40** in all nine rounds. It won **313/360** individual comparisons. The [previous series](#scalar-expressions-and-checked-avx2-tails) recorded 31, 14 and 298 respectively. Aligned dot at 4096 won eight of nine rounds, up from two in the previous series. The five cases without a repeatable median win were `feedback 65536`, `branch 64`, `add`, `smaller` and `score`. The scalar and periodic code paths did not change, so their fluctuations should not be attributed to this optimization.

## Scalar expressions and checked AVX2 tails

This revision targets pure expressions built from shared values and the last few elements of fused reductions. The [selector rules](ir-spec.md#arithmetic-in-a-scalar-selection) apply to wrapping `i32` arithmetic. The [machine-code tests](../crates/steel-codegen/src/native/fast/tests.rs) check the emitted instructions, including the addresses of the last vector loads. The execution tests cover signed extremes, live third arguments, short descriptors, identical and overlapping slices, and a nonzero bias in every lane.

The following measurements used Windows x86-64 on logical CPU 2 of an Intel Core i5-12450HX. Steel used `-O3 --cpu=avx2` without a profile. Rust 1.99.0 used `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`. To repeat the paired runs, save the previous release compiler from `80ef6ef` before rebuilding. Pass both compiler paths to each script, then repeat in reverse order. The logs call the saved executable `before-lanes.exe` and the measured release `lanes-v3.exe`. The paired tables give median ns/call in forward / reverse Steel link order. Compare columns within each run. Different harnesses and runs have different overhead and CPU frequency.

### Composed scalar functions

The [leaf driver](../scripts/bench-leaves.mjs) now compiles [four more functions](../examples/scalars.stl) from the same source in both languages and checks 65,536 varying input pairs before timing. These are supplemental measurements. See [forward](benchmarks/lanes-leaves1-windows.txt) and [reverse](benchmarks/lanes-leaves2-windows.txt) for all results.

| Workload | Steel 80ef6ef | New Steel | Rust |
| --- | ---: | ---: | ---: |
| `stride` | 3.067 / 3.079 | 2.833 / 2.835 | 2.851 / 2.831 |
| `shared` | 3.000 / 2.939 | 2.789 / 2.827 | 2.821 / 2.830 |
| `rank` | 2.907 / 2.904 | 2.862 / 2.885 | 4.348 / 4.305 |
| `wrap_scale` | 3.019 / 2.865 | 2.851 / 2.841 | 2.799 / 2.811 |

Steel reduced `stride` from six instructions before the return to one, and `shared` from eight to one. Both now use a single `lea`. The `wrap_scale` coefficient cancels modulo 2^32, leaving a register copy. Steel beat its previous version in all eight comparisons and Rust in five. Only `rank` had a large repeatable margin over Rust, about 33–34%. It compares the original arguments, reuses the subtraction flags and restores the factored term after the conditional move. Differences of a few picoseconds in the other cases are too small to establish an advantage.

### Whole programs with two inputs

The unchanged [stream driver](../scripts/bench-streams.mjs) compares [multi-function programs](../examples/streams.stl) with hand-fused Rust. See [forward](benchmarks/lanes-pair1-windows.txt) and [reverse](benchmarks/lanes-pair2-windows.txt) for all 18 inputs in each order.

| Workload | Steel 80ef6ef | New Steel | Rust |
| --- | ---: | ---: | ---: |
| `pipeline 31` | 16.062 / 18.035 | 10.387 / 10.322 | 23.379 / 19.057 |
| `pipeline 4096` | 646.289 / 643.604 | 639.746 / 640.234 | 637.939 / 640.430 |
| `pipeline 65536` | 12189.062 / 12250.000 | 12252.344 / 12246.094 | 12481.250 / 12410.156 |
| `stages 31` | 18.016 / 16.364 | 10.304 / 10.395 | 20.155 / 24.290 |
| `features 4096` | 526.660 / 517.090 | 519.873 / 524.365 | 519.678 / 514.844 |
| `envelope 31` | 12.710 / 17.299 | 10.133 / 9.672 | 20.408 / 19.085 |
| `envelope 4096` | 584.375 / 583.301 | 568.896 / 569.336 | 577.173 / 572.119 |
| `envelope 65536` | 14837.500 / 14719.531 | 12851.562 / 12701.172 | 14257.031 / 14115.625 |

Steel had a lower time than the previous build in 26/36 comparisons and than Rust in 26/36, with one tie against Rust at the printed precision. For 31 elements the scheduled loop now evaluates the final eight elements together and masks the one repeated result. This cut `pipeline` time by 35–43% relative to the previous compiler. For 65,536 elements `envelope` uses two memory operands per accumulator update and beat Rust by about 10% in both orders. Rust still led in both orders for `stages` and `features` at 4,096 elements.

### Unchanged 40-case matrix

The [report](../scripts/bench-report.mjs) uses three rounds per run and the matched math column for Rust. The [consistency script](../scripts/bench-consistency.mjs) counts strict wins across all nine rounds. The supplemental workloads above contribute no cases to this matrix.

| Report | Steel lower median | Rust lower median | Steel lower every round |
| --- | ---: | ---: | ---: |
| [Run 1](benchmarks/lanes1-windows.txt) | 36 | 4 | 25 |
| [Run 2](benchmarks/lanes2-windows.txt) | 32 | 8 | 22 |
| [Run 3](benchmarks/lanes3-windows.txt) | 37 | 3 | 31 |

Steel won all three medians in **31/40** cases, all nine rounds in **14/40** and 298/360 individual comparisons. The [previous series](#whole-program-fusion-across-multiple-inputs) recorded 33, 20 and 307 respectively. Rust won all three medians for `add`, `smaller` and aligned `dot 4096`. Results varied for `score`, two other dot products, aligned `positive 4096`, `mixed 65536` and `feedback 65536`.

The Steel object bytes for [simple scalar functions](../examples/small.stl), [SIMD functions](../examples/simd.stl) and the four periodic kernels matched the previous compiler when compiled separately. These cases do not exercise the new expression and tail paths. In the Windows x64 objects, Steel and Rust both emit `8d 04 11 c3` for `add` (one `lea` and a return). Both versions of `smaller` contain a move, a comparison, a conditional move and a return, with opposite choices of the default register. Steel emits six instructions including the return for `score`, Rust eight. Timings include the call site, code placement and runtime variation. The matrix alone cannot attribute the changes between series to an optimizer change.

## Whole-program fusion across multiple inputs

The [stream programs](../examples/streams.stl) exercise nested calls, adjacent loops, shared products, signed minima and maxima, and cancellation across calls. The [selector](ir-spec.md#reduction-fusion) fuses compatible ranges, keeps the original length checks and drops unnecessary element loads. These programs are measured separately from the unchanged 40-case matrix.

### Whole-program measurements

The [driver](../scripts/bench-streams.mjs) links the previous compiler's output (`4c149ea`), the new objects and hand-fused Rust formulas into the same executable. All three implementations receive immutable slices of equal length from independent allocations. The driver calls through one indirect call site, checks results and timed checksums, calibrates batch sizes and discards a warmup rotation. Each cell below shows median nanoseconds per call in [forward](benchmarks/streams-pair1-windows.txt) / [reverse](benchmarks/streams-pair2-windows.txt) Steel link order. Absolute times shifted substantially. Compare values within the same run.

| Program and elements | Earlier Steel | Current Steel | Hand-fused Rust | Earlier / current Steel |
| --- | ---: | ---: | ---: | ---: |
| pipeline 4096 | 2180.273 / 1365.723 | 635.840 / 350.488 | 627.441 / 292.627 | 3.43× / 3.90× |
| pipeline 65536 | 42440.625 / 20915.625 | 12476.562 / 6061.719 | 12271.875 / 6050.781 | 3.40× / 3.45× |
| stages 4096 | 15292.969 / 7195.312 | 465.967 / 245.325 | 484.961 / 246.643 | 32.82× / 29.33× |
| features 4096 | 885.059 / 389.600 | 509.326 / 232.666 | 509.375 / 237.488 | 1.74× / 1.67× |
| weighted 4096 | 748.291 / 429.443 | 463.281 / 201.965 | 298.242 / 205.420 | 1.62× / 2.13× |
| envelope 4096 | 1648.242 / 722.705 | 580.859 / 241.455 | 539.502 / 245.337 | 2.84× / 2.99× |
| cancelled 4096 | 1489.062 / 592.188 | 3.558 / 1.394 | 3.561 / 1.435 | 418.51× / 424.81× |

Across six programs, three lengths and both link orders, the new compiler was faster than previous Steel in **36/36** comparisons and faster than hand-fused Rust in **23/36**. For 4096 elements, combining three adjacent loops in `stages` reduced time by a factor of 29–33 relative to earlier Steel. The nested `pipeline` gained 3.4–3.9× at this size, while Rust led in both orders. In `cancelled` both new Steel and Rust check the second length and return a constant. This removes work proportional to the input length, so the large ratio there does not describe general throughput.

[Machine-code tests](../crates/steel-codegen/src/native/fast/tests.rs) confirm that a full 32-element iteration of the fused product uses eight vector loads, four vector multiplications and no calls. [Native execution tests](../crates/steel-cli/tests/fixtures/streams.rs) compare against independent wrapping results and exercise short, overlapping, disjoint and aliased inputs. They require traps for insufficient lengths after partial or full cancellation, including for a count of 2^32.

### Original 40-case matrix

All measurements here used Windows x86-64 on logical CPU 2 of an Intel Core i5-12450HX. Steel used `-O3 --cpu=avx2` with no profile. Rust 1.99.0 used `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`. Periodic workloads still use the matched Rust column.

| Report | Steel lower median | Rust lower median | Steel lower every round |
| --- | ---: | ---: | ---: |
| [Run 1](benchmarks/streams1-windows.txt) | 34 | 6 | 26 |
| [Run 2](benchmarks/streams2-windows.txt) | 37 | 3 | 28 |
| [Run 3](benchmarks/streams3-windows.txt) | 36 | 4 | 29 |

Steel led all three medians in **33/40** cases, including all 21 SIMD cases. It won every round in **20/40** cases and 307 of 360 individual comparisons. The [previous series](#composed-arithmetic-and-separate-dot-product-inputs) measured 32, 23 and 314 respectively. The number of repeatable median wins increased by one, while round-level consistency fell. The three standalone scalar cases still favor Rust on every median. They call exported functions directly and do not exercise interprocedural fusion.

Each percentage is the median of three values of `100 * (1 - Steel time / Rust time)`. Negative values favor Rust. The table includes every case that lost a median.

| Case | Run 1 | Run 2 | Run 3 | Steel rounds won |
| --- | ---: | ---: | ---: | ---: |
| sum 65536 aligned | 5.3% | 1.9% | 3.6% | 7/9 |
| dot 4096 aligned | 1.4% | 3.9% | 0.3% | 6/9 |
| dot 65536 aligned | 28.1% | 22.8% | 17.9% | 8/9 |
| positive 4096 aligned | 1.3% | 0.3% | 1.4% | 7/9 |
| mixed 64 | −4.1% | 4.3% | 7.8% | 6/9 |
| mixed 4096 | −0.5% | 0.5% | 1.3% | 5/9 |
| feedback 65536 | −7.3% | 1.3% | 4.1% | 7/9 |
| branch 64 | 1.6% | 6.7% | −1.2% | 7/9 |
| add | −9.1% | −8.3% | −8.0% | 2/9 |
| smaller | −2.4% | −1.5% | −3.9% | 2/9 |
| score | −12.3% | −0.8% | −0.4% | 2/9 |

Build the release CLI and run the following commands on an AVX2 host. Pass paths to two compiler builds in either order to `bench-streams.mjs` to compare revisions. The last command checks the three saved matrix reports.

```sh
node scripts/bench-streams.mjs
node scripts/bench-report.mjs --avx2
node scripts/bench-consistency.mjs docs/benchmarks/streams1-windows.txt docs/benchmarks/streams2-windows.txt docs/benchmarks/streams3-windows.txt
```

## Composed arithmetic and separate dot-product inputs

The [native selector](ir-spec.md#arithmetic-in-a-scalar-selection) now keeps computed minima and maxima in registers, including sums formed by inlined calls. On Windows x86-64, `smaller(add(x,y),z)` went from eight instructions to four, with no frame setup. `smaller(score(x,y),z)` computes one score and applies one cap. The subtract that sets the signed flags may overwrite an argument only after its last use. For the same two operands, summing their minimum and maximum emits a single `lea` and `ret`.

The measurements below used logical CPU 2 of an Intel Core i5-12450HX on Windows x86-64. Steel used `-O3 --cpu=avx2` without a profile. Rust 1.99.0 used `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`. The [40-case matrix](../scripts/bench-report.mjs), including the Rust controls and scoring, is unchanged. Each percentage is the median of three values of `100 * (1 - Steel time / Rust time)`. Negative values favor Rust.

### Two batches per loop iteration

The ordinary dot product uses two absolute cursors with base-plus-displacement operands. This version processes two batches of 64 elements per iteration with an odd entry at the second half. The overlap path retains its separate window and the same bounds checks.

| Report | Steel lower median | Rust lower median | Steel lower every round |
| --- | ---: | ---: | ---: |
| [Run 1](benchmarks/composed1-windows.txt) | 36 | 4 | 30 |
| [Run 2](benchmarks/composed2-windows.txt) | 35 | 5 | 29 |
| [Run 3](benchmarks/composed3-windows.txt) | 35 | 5 | 32 |

Steel led all three medians for **32/40** cases, all nine rounds for **23/40** and 314 of 360 round comparisons. The [preceding series](#overlapping-dot-products-vector-tails-and-scalar-selections) recorded 34, 29 and 323 respectively. Consistency fell across these sessions. Substantial changes in timing also occurred for unchanged code, including `add` and `score`. Their stand-alone bodies still contain two and six instructions including the return. Differences for these indirect calls cannot be attributed to a shorter instruction sequence.

| Case | Run 1 | Run 2 | Run 3 | Steel rounds won |
| --- | ---: | ---: | ---: | ---: |
| score | 1.3% | 1.5% | −0.7% | 5/9 |
| add | 1.5% | −0.1% | −2.0% | 5/9 |
| smaller | −8.9% | −1.9% | −14.3% | 1/9 |
| dot 4096 | 13.2% | 14.4% | 15.1% | 9/9 |
| dot 65536 | 21.7% | 21.5% | 19.6% | 9/9 |
| dot 4096 aligned | 3.3% | 2.9% | −0.5% | 4/9 |
| dot 65536 aligned | 33.5% | 22.6% | 22.1% | 9/9 |
| positive 4096 aligned | −0.7% | −1.2% | 3.1% | 5/9 |
| sum 65536 aligned | −10.7% | −0.9% | 3.6% | 5/9 |
| mixed 4096 | −9.2% | 1.4% | −0.2% | 5/9 |
| mixed 65536 | 4.8% | −0.5% | 1.6% | 7/9 |

### Separate allocations and composed calls

The [additional benchmark](../scripts/bench-leaves.mjs) now includes two live allocations for `dot`, plus direct and composed calls to the small functions. It checks results before timing, rotates the implementations and compares checksums. Each cell shows nanoseconds per call, [forward](benchmarks/composed-pair1-windows.txt) / [reverse](benchmarks/composed-pair2-windows.txt). Reversing the order swaps the two Steel objects. Compare values within the same order because absolute times changed substantially. The first row uses disjoint regions of a single allocation. The split rows use separate allocations aligned to 64 bytes, with the indicated offset on the second input.

| Workload | Steel af7a733 | Two batches | Rust |
| --- | ---: | ---: | ---: |
| dot 65536 lag 131072 | 5482.812 / 4123.047 | 5359.375 / 4042.773 | 5828.320 / 4508.594 |
| dot split 4096 +0B | 330.493 / 172.314 | 348.499 / 173.438 | 314.124 / 179.736 |
| dot split 4096 +4B | 368.811 / 210.291 | 379.517 / 210.767 | 368.579 / 200.305 |
| dot split 16384 +0B | 1474.072 / 927.148 | 1445.898 / 959.375 | 1588.281 / 949.512 |
| dot split 16384 +4B | 1668.164 / 1217.041 | 1692.236 / 1122.217 | 1900.098 / 1288.281 |
| dot split 65536 +0B | 5485.742 / 4015.625 | 5913.867 / 3732.227 | 5924.023 / 3842.383 |
| dot split 65536 +4B | 5227.539 / 4600.000 | 4864.453 / 4514.062 | 5887.500 / 4987.109 |
| dot split 262144 +0B | 45230.469 / 31659.375 | 44357.031 / 31777.344 | 48471.875 / 34074.219 |
| dot split 262144 +4B | 25501.562 / 31057.031 | 27331.250 / 29405.469 | 32660.156 / 33356.250 |
| add ramp | 1.199 / 1.125 | 1.232 / 1.107 | 1.189 / 1.245 |
| smaller ramp | 1.232 / 1.305 | 1.274 / 1.251 | 1.289 / 1.296 |
| smaller varying | 1.229 / 1.200 | 1.141 / 1.214 | 1.136 / 1.200 |
| score ramp | 1.210 / 1.229 | 1.170 / 1.171 | 1.430 / 1.413 |
| smaller(add(x,y),z) | 1.264 / 1.102 | 1.223 / 1.149 | 1.062 / 1.140 |
| smaller(score(x,y),z) | 1.817 / 1.399 | 1.777 / 1.177 | 1.117 / 1.114 |
| add(min,max) | 1.409 / 1.300 | 1.159 / 1.192 | 1.199 / 1.196 |
| score varying | 1.242 / 1.159 | 1.196 / 1.208 | 1.519 / 1.432 |

For independent allocations, Steel led Rust in 12/16 comparisons and the earlier Steel version in 7/16. At 65536 elements it beat Rust in both orders for both offsets, with only a 0.17% margin in one case. At 4096 elements it beat Rust once in four comparisons and lost all four to earlier Steel. The direct `score` results also differ from the main driver. The two suites have different call sites, argument generation and code placement. These supplemental timings do not contribute to the 40-case count.

### Checking the short loop and comparison order

A second build restored the compact single-batch loop for products below 128 full batches and put the comparison before the register copy for a plain min/max. In the [forward](benchmarks/compare-compact1-windows.txt) and [reverse](benchmarks/compare-compact2-windows.txt) trials, `composed` is the retained build and `compact-test` is the alternative. Across nine dot products of length 4096, the compact loop won seven of eighteen comparisons. It lost both orders for the aligned eight-element separation. Moving the comparison first also cost 8.9% and 4.8% on varying inputs to `smaller`. The retained build avoids a separate short loop. No trial results are included in the main matrix above.

To reproduce, build the release CLI, run `node scripts/bench-report.mjs --avx2` three times and save the full output of each run. The following command recomputes consistency from the checked-in raw measurements.

```sh
node scripts/bench-consistency.mjs docs/benchmarks/composed1-windows.txt docs/benchmarks/composed2-windows.txt docs/benchmarks/composed3-windows.txt
```

Run `node scripts/bench-leaves.mjs` with the previous and current CLI paths in each order for the supplemental comparison. The [native ABI fixture](../crates/steel-cli/tests/fixtures/leaf_abi.rs) tests overflow, argument reuse, reversed comparisons, independent allocations, overlapping slices in both directions, vector tails and rejection of a short second slice. The [instruction tests](../crates/steel-codegen/src/native/fast/tests.rs) check that each batch accesses eight consecutive vectors on each cursor and advances both by 256 bytes.

## Overlapping dot products, vector tails and scalar selections

Three runs used the unchanged 40-case matrix on Windows x86-64, pinned to logical CPU 2 of an Intel Core i5-12450HX. Steel used `-O3 --cpu=avx2` without a profile. Rust 1.99.0 used `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`, with the matched formulas for periodic kernels.

| Report | Steel lower median | Rust lower median | Steel lower in all three rounds |
| --- | ---: | ---: | ---: |
| [Run 1](benchmarks/products1-windows.txt) | 35 | 5 | 32 |
| [Run 2](benchmarks/products2-windows.txt) | 37 | 3 | 32 |
| [Run 3](benchmarks/products3-windows.txt) | 37 | 3 | 35 |

Steel had a lower median in all three runs for **34 of 40** cases. It was faster in all nine rounds for **29 of 40** cases and in 323 of 360 individual comparisons. The [previous series](#aligned-sums-periodic-sums-and-conditional-arithmetic) recorded 32, 26 and 313 respectively. These separate sessions include host and code placement variation. An [intermediate build](benchmarks/before-split-windows.txt) before splitting the quadratic evaluation scored 33/40 in one run. The three final runs are reported together.

Each percentage below is the median of three values of `100 * (1 - Steel time / Rust time)`. Negative values favor Rust. The table includes both aligned dot products and every case where Steel lost a median.

| Case | Run 1 | Run 2 | Run 3 | Steel rounds won |
| --- | ---: | ---: | ---: | ---: |
| dot 4096 aligned | 0.4% | 2.1% | 5.0% | 7/9 |
| dot 65536 aligned | 22.2% | 20.2% | 23.8% | 9/9 |
| positive 4096 aligned | −4.2% | 6.1% | 2.2% | 7/9 |
| mixed 64 | 5.8% | −15.0% | 4.3% | 5/9 |
| feedback 65536 | −3.6% | 3.6% | 1.2% | 7/9 |
| add | −1.4% | −1.7% | −13.4% | 2/9 |
| smaller | −6.3% | −16.1% | −12.0% | 1/9 |
| score | −9.7% | 1.5% | −17.9% | 4/9 |

In the [SIMD harness](../scripts/bench-simd.mjs) the aligned inputs are views of the same array, eight elements apart. This matters because the [AVX2 loop](ir-spec.md#avx2-reductions-and-register-use) can reuse overlapping loads once at least 8192 elements remain after alignment. The 4096-element case uses the ordinary two-stream loop, which schedules pairs of independent products. The smaller gain there was sensitive to the run.

The scalar selector now factors more expressions into two address calculations. For `score`, the adjusted arm is `x + 2*(x+y)`. On this host the exported Steel function used six instructions in 14 bytes, versus eight in 20 bytes for Rust. The shorter sequence still lost two of three medians. The Windows object code for the bodies of `add` and `smaller` was byte-identical between Steel and Rust, including the returns. Differences on such small functions can reflect costs outside their bodies.

### Paired measurements of the slice and scalar changes

The [supplementary benchmark](../scripts/bench-leaves.mjs) runs the earlier compiler (`f881ac5`), the candidate and Rust through one indirect call site per workload. The [forward](benchmarks/paired-products1-windows.txt) run puts the earlier compiler first. The [reverse](benchmarks/paired-products2-windows.txt) run swaps the two Steel objects. This candidate predates the separate quadratic change, which the paired workloads do not exercise. Each cell contains forward / reverse nanoseconds per call. Lag is measured in i32 elements.

| Case | Earlier Steel | Candidate Steel | Rust |
| --- | ---: | ---: | ---: |
| dot 4096, lag 8 | 136.914 / 137.061 | 139.062 / 133.521 | 140.894 / 137.219 |
| dot 65536, lag 8 | 2703.906 / 2663.086 | 2164.453 / 2143.359 | 3015.430 / 3076.758 |
| dot 65536, disjoint | 3005.859 / 3028.320 | 3268.359 / 2968.750 | 2957.031 / 2959.766 |
| positive 127 | 5.918 / 5.545 | 5.219 / 5.221 | 8.075 / 8.529 |
| score ramp | 1.151 / 1.142 | 1.145 / 1.140 | 1.068 / 1.086 |

The long overlapping product took 19.5–20.0% less time than earlier Steel. With disjoint inputs the candidate regressed in the forward run, and Rust led in both orders. The paired `score` ramp showed little change between Steel versions. These results do not establish a general advantage on independent arrays or on other CPUs.

To reproduce the main series, run `node scripts/bench-report.mjs --avx2` three times after the release build and save each full output. The following command summarizes the checked-in reports.

```sh
node scripts/bench-consistency.mjs docs/benchmarks/products1-windows.txt docs/benchmarks/products2-windows.txt docs/benchmarks/products3-windows.txt
```

For the paired comparison pass both compiler paths to `node scripts/bench-leaves.mjs`, then reverse their order. The [native ABI test](../crates/steel-cli/tests/fixtures/leaf_abi.rs) compares the results against wrapping arithmetic for both address orders, different lengths, equal and disjoint inputs, short tails and full-width counts. A separate process checks that an undersized input still traps.

## Aligned sums, periodic sums and conditional arithmetic

The following measurements use the original 40-case matrix on Windows x86-64, logical CPU 2 of an Intel Core i5-12450HX. Both compilers target AVX2. Steel uses `-O3 --cpu=avx2`. rustc 1.99.0 uses `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`. The periodic controls use the matching Rust formulas. No profile was supplied. The existing matrix, inputs and scoring scripts are unchanged.

| Build | Steel lower | Rust lower | Tied | Steel lower every round |
| --- | ---: | ---: | ---: | ---: |
| [Before tuning, f3e84bb](benchmarks/before-leaves-windows.txt) | 33 | 7 | 0 | 29 |
| [Run 1](benchmarks/leaves1-windows.txt) | 35 | 5 | 0 | 32 |
| [Run 2](benchmarks/leaves2-windows.txt) | 36 | 4 | 0 | 28 |
| [Run 3](benchmarks/leaves3-windows.txt) | 36 | 3 | 1 | 31 |

Across these runs Steel had the lower median in all three runs for **32 of 40** cases and the lower time in all nine rounds for **26 of 40**. It won 313 of 360 paired round comparisons. The counts treat a tie as no win. A round uses the median of nine timed batches. These are measurements on one host without a statistical significance threshold.

| Case | Run 1 | Run 2 | Run 3 | Rounds won |
| --- | ---: | ---: | ---: | ---: |
| Aligned sum, 4096 | 3.3% | 3.6% | 5.7% | 9/9 |
| Aligned sum, 65536 | 2.3% | 2.6% | 2.1% | 8/9 |
| cycle4, 4 | 13.0% | 13.0% | 11.6% | 9/9 |
| cycle4, 64 | 13.2% | 12.3% | 13.2% | 9/9 |
| cycle4, 4096 | 13.0% | 13.5% | 13.2% | 9/9 |
| cycle4, 65536 | 14.0% | 13.2% | 12.5% | 9/9 |
| score | −5.9% | −8.0% | −7.7% | 0/9 |

Percentages are the median of three values of `100 * (1 - Steel time / Rust time)`. Negative values favor Rust. The other case with a lower Rust median on every run was the aligned dot product at 4096 elements. No broad performance claim follows from these microbenchmarks.

### Separate paired test

The [leaf benchmark](../scripts/bench-leaves.mjs) links the previous compiler's output, the candidate output and Rust into one process. The [forward](benchmarks/paired-leaves1-windows.txt) and [reverse](benchmarks/paired-leaves2-windows.txt) runs invert the Steel link order. The driver rotates calls through the same loop, checks results, discards one rotation and reports the median of four further rotations. Absolute timings varied substantially between runs. Compare the columns within a row.

| Workload | Earlier Steel, ns | Tuned Steel, ns | Rust, ns |
| --- | ---: | ---: | ---: |
| 65536 aligned on 64 bytes, forward | 2695.215 | 2540.234 | 2581.543 |
| 65536 aligned on 64 bytes, reverse | 6168.164 | 5925.391 | 6161.719 |
| score ramp, forward | 4.422 | 3.577 | 3.987 |
| score ramp, reverse | 4.023 | 3.379 | 3.527 |
| score varying, forward | 4.045 | 3.237 | 3.328 |
| score varying, reverse | 3.971 | 3.231 | 3.265 |

The tuned `score` used six instructions and 14 bytes on Windows, down from eight instructions and 20 bytes. The direct test measured 16–19% lower time for the ramp against earlier Steel. Its ranking against Rust changed between harnesses. Call overhead, code placement and clock variation matter at these durations. The paired test also showed small regressions at length 127 for `sum`. It is separate from the 40-case score.

I also tested moving the subtraction between the two address calculations. In the [first](benchmarks/schedule-pair1-windows.txt) and [reversed](benchmarks/schedule-pair2-windows.txt) trials the retained order is v1 and the alternative is v2 and v0 respectively. The alternative took 1.145 versus 1.124 ns on the first ramp and 1.153 versus 1.141 ns on the second. The varying input split the result. A [separate 40-case run](benchmarks/schedule-matrix-windows.txt) of the alternative scored 37/40, including wins on unchanged functions, while Rust still led on `score`. The alternate order did not show a repeatable improvement in the direct comparison. It was discarded and is excluded from the nine rounds above.

See [instruction selection](ir-spec.md#arithmetic-in-a-scalar-selection) for the wrapping and bounds arguments. The native ABI test exercises the exported functions directly with overflowing signed comparisons, full-width lengths, offsets and tails. To reproduce, build the release CLI and run

```sh
node scripts/bench-report.mjs --avx2
node scripts/bench-consistency.mjs docs/benchmarks/leaves1-windows.txt docs/benchmarks/leaves2-windows.txt docs/benchmarks/leaves3-windows.txt
node scripts/bench-leaves.mjs
```

Pass paths to two or more `stl` binaries to `bench-leaves.mjs` to compare versions. The first path is v0. Reverse the paths for the second run. The paired test requires AVX2. Use the same CPU affinity for all runs.

## Global summaries and loop fusion on Windows x86-64

The [40-case comparison](../scripts/bench-report.mjs) covers the same ten exported functions as before. It provides a regression check. None of these functions contains adjacent reductions or calls to another Steel function. Each run used logical CPU 2 on an Intel Core i5-12450HX with Steel `-O3 --cpu=avx2` and rustc 1.99.0 with `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`. Periodic cases use the Rust column with matching mathematics. A win means a lower median of the three paired round percentages. No threshold for statistical significance is applied.

| Run | Steel lower | Rust lower | Tied | Steel lower every round |
| --- | ---: | ---: | ---: | ---: |
| [Before module analysis](benchmarks/before-ipo-windows.txt) | 32 | 8 | 0 | 21 |
| [First build, run 1](benchmarks/ipo1-windows.txt) | 28 | 11 | 1 | 23 |
| [First build, run 2](benchmarks/ipo2-windows.txt) | 32 | 8 | 0 | 24 |
| [Final build, run 1](benchmarks/ipo3-windows.txt) | 32 | 8 | 0 | 22 |
| [Final build, run 2](benchmarks/ipo4-windows.txt) | 37 | 3 | 0 | 27 |

The final build uses one addition and one mask to recover the remainder from the quotient for periods of the form 2^k − 1. This affects `mixed` in this matrix. All four `mixed` lengths had lower Steel medians in both final runs. Rust was faster in both runs on aligned `sum` at 65,536 elements, `cycle4` at 4 and `score`. The other timings illustrate run-to-run variation. The two compilers emitted identical instructions for `add` and `smaller` in the Windows objects inspected. Small changes in their relative times do not establish a code generation advantage. The results do not establish a win in all 40 cases.

### Separate Steel experiment

The [training and fusion log](benchmarks/fusion-windows.txt) compares the compiler immediately before module analysis with normal and feedback builds. This example has no period of the form 2^k − 1. Numbers are nanoseconds per call in the two passes. This experiment measures changes within Steel. The Rust host checks expected values outside the timed region.

| Function and length | Earlier Steel | Module analysis | With feedback |
| --- | ---: | ---: | ---: |
| adjacent 4096 | 3354.10 / 3173.07 | 196.53 / 187.13 | 187.84 / 193.87 |
| combined 32 | 5.29 / 5.17 | 2.48 / 2.44 | 2.72 / 2.27 |
| nested 4096 | 270.61 / 262.13 | 151.95 / 132.50 | 133.50 / 133.50 |
| recurrence 32 | 1.69 / 1.45 | 1.61 / 1.45 | 0.82 / 0.73 |
| recurrence 4096 | 2.47 / 2.53 | 2.59 / 2.46 | 3.66 / 2.59 |

The largest change comes from replacing the two scalar loops in `adjacent` with one vector traversal, roughly 17× at length 4096. The earlier compiler already vectorized the two individual callees of `combined`. At length 32, fusion roughly halved call time for `combined` and the trained recurrence took about half the normal time. The extra guard can cost time on other lengths. Even at the trained length the vector results vary between passes. Recheck a representative workload before deploying feedback.

## Training a native object

Run `node scripts/bench-fusion.mjs --avx2` after building the release CLI. It compiles and trains [the example](../examples/fusion.stl), prints the histogram, recompiles with feedback and checks both paths against [a Rust reference](../examples/profile.rs). Omit `--avx2` to use baseline SIMD. Add `--previous=path/to/stl` for a third comparison. The example records 36 calls of length 32 and four of length 17 per top-level operation. Nested calls contribute their own samples. Timing uses separate executables and two passes in opposite order, each reporting the median of 11 batches in nanoseconds per call.

For manual use on Linux x86-64, after `cargo build --release -p steel-cli` run

```sh
target/release/stl build examples/fusion.stl -O3 --cpu=native --emit=obj --profile-generate -o train.o
rustc --edition=2024 -O --cfg training examples/profile.rs -C link-arg=train.o -o train
./train > training.pgo
target/release/stl build examples/fusion.stl -O3 --cpu=native --emit=obj --profile-use training.pgo -o guided.o
rustc --edition=2024 -O examples/profile.rs -C link-arg=guided.o -o guided
./guided --time
```

The instrumented object imports the C ABI function `void __steel_profile_v1(const uint8_t *name, size_t name_len, size_t trip_count)`. The first two arguments describe a static UTF-8 function name without a terminator. The third is a count in elements. Link only with a trusted recorder and run only trusted native code. Keep histograms private if lengths or names are sensitive. Use the Node script on Windows to avoid shell-dependent text encodings.

The file is UTF-8 with the header `steel-pgo-v1` and one whitespace-separated row per distinct function and length. Columns are name, unsigned 64-bit length and positive unsigned 64-bit frequency. For example

```text
steel-pgo-v1
combined 17 8
combined 32 72
```

A function needs at least 16 observations and a single count representing at least 80% of them. Files larger than 1 MiB, duplicate rows, overflow, unknown names and malformed data produce `E4018`. Incompatible CLI options return exit code 2. Profiles are keyed by name, so retrain after changes. A stale histogram can waste time or increase code size. Runtime guards remain mandatory. The [IR rules](ir-spec.md#guarded-length-specialization) list eligible loop shapes and length limits. The 40-case benchmark never passes a profile to either compiler.

## Inlining, cache use and vector expressions on Windows x86-64

The [original matrix](../scripts/bench-report.mjs) still compares 40 cases from ten functions. The compiler was built in release mode. Each run used the same Intel Core i5-12450HX logical CPU 2, Steel `-O3 --cpu=avx2`, rustc 1.99.0 with `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`, and the same input sizes, reference functions and timings. For periodic loops the comparator is Rust with the matched mathematical formulas. Each comparison is the median of three percentages, one per round, computed from the reported medians of nine batches. A tie indicates equal medians at the precision recorded in the log.

| Run | Lower Steel median | Lower Rust median | Tied | Steel lower in all three rounds |
| --- | ---: | ---: | ---: | ---: |
| [Pre-change build](benchmarks/before-inline-windows.txt) | 29 | 11 | 0 | 18 |
| [Updated build](benchmarks/inline1-windows.txt) | 32 | 6 | 2 | 21 |
| [Independent repeat](benchmarks/inline2-windows.txt) | 31 | 9 | 0 | 25 |

Steel had the lower median in 29 of the same cases in both final runs. It won all six rounds in 17 cases, including all 15 slice cases at the default offsets. Rust won both medians for the aligned length-65536 sum, aligned length-4096 dot product and all three tiny functions. Disassembly of the two Windows objects showed identical code bytes for `add` and `smaller`. These are indirect calls from a separate driver. Neither compiler can inline them into that driver. Layout, CPU frequency and timing noise affect such short measurements. No result guarantees a speed ratio across machines or applications.

| 4096 elements or iterations | Time saved by Steel, first run | Repeat |
| --- | ---: | ---: |
| Sum, shifted input | 28.2% | 27.8% |
| Dot product, shifted inputs | 7.9% | 12.1% |
| Positive sum, shifted input | 19.5% | 22.3% |
| Sum, aligned input | 3.7% | 4.7% |
| Dot product, aligned inputs | −0.8% | −8.5% |
| Positive sum, aligned input | 1.1% | 1.4% |
| Period-four sum | 0.0% | −0.2% |
| Mixed periods | 0.5% | 1.1% |
| Affine recurrence | 9.2% | 7.0% |
| Ordered branches | 11.4% | 15.9% |

The specialized AVX2 path advances in contiguous 256-byte batches, reuses a shared input when squaring, and unrolls the last zero to seven guarded elements. Small periodic sums can pack signed coefficients into 4- or 8-byte rows. The new [expression scheduler](ir-spec.md#avx2-reductions-and-register-use) shares common subexpressions and falls back when the register budget is exhausted. There were no hardware cache counter measurements. These are end-to-end kernel times and do not isolate cache misses.

### Calls inside a loop

The [additional suite](../scripts/bench-kernels.mjs) checks three [Steel kernels](../examples/kernels.stl) outside the 40 cases. It compares both builds against wrapping scalar reference calculations for 324 lengths, eight offsets and five parameter values. The two binaries run in the same driver. The squared-distance loop calls a helper that calls another helper. Deviation uses a conditional helper and the weighted reduction tests an invariant argument without a helper.

| 4096 elements, ns per call | Earlier Steel -O3 | Updated Steel -O3 |
| --- | ---: | ---: |
| Squared distance | 47524.22 | 1182.79 |
| Sum of deviations | 10638.09 | 933.91 |
| Weighted reduction | 2077.69 | 669.87 |

The [kernel measurements](benchmarks/inline-kernels-windows.txt) include sizes from 17 through 4194304. At the largest size the weighted reduction took 2.45 ms versus 2.87 ms for the prior build. Results include inlining and vectorization together. The previous executable was saved locally before editing. The default kernel command compares the current `-O2` and `-O3` instead. An earlier compiler that supports `--cpu` can be supplied with `--previous=path/to/stl`.

```sh
node scripts/bench-kernels.mjs --avx2
node scripts/bench-kernels.mjs
node scripts/bench-report.mjs docs/benchmarks/inline1-windows.txt
node scripts/bench-report.mjs docs/benchmarks/inline2-windows.txt
```

## Earlier AVX2 and register-only functions on Windows x86-64

The following results predate automatic inlining and the current AVX2 loop layout.

Steel took less time in **28 of 40 median comparisons**. It was faster in all three rounds in 22 cases. Rust was faster by median in the other 12. The matrix counts individual input sizes and alignments of ten small kernels, so it cannot predict performance on a new application.

The [AVX2 log](benchmarks/avx2-windows.txt) records three runs on an Intel Core i5-12450HX with Windows x86-64 and rustc 1.99.0. The [baseline log](benchmarks/portable-windows.txt) is a separate single control run. In each AVX2 round Steel used `-O3 --cpu=avx2` and Rust used `-Copt-level=3 -Ctarget-feature=+avx2 -Coverflow-checks=off`. Disassembly of both objects confirmed YMM operations for the three slice kernels. The algorithms use wrapping integer semantics. The Rust loop controls in the comparison use the matched polynomial, recurrence or ordered update from the [loop suite](../scripts/bench-suite.mjs). The direct and partially optimized implementations remain in the raw output.

For new runs, use the following commands after the release build. The last command recomputes the table from the saved run without executing any compiled kernels.

```sh
node scripts/bench-report.mjs --avx2
node scripts/bench-report.mjs --generic
node scripts/bench-report.mjs docs/benchmarks/avx2-windows.txt
```

The recorded machine used logical CPU 2. The following PowerShell example limits the benchmark and its child processes for the duration of the run.

```powershell
$process = [System.Diagnostics.Process]::GetCurrentProcess()
$original = $process.ProcessorAffinity
try {
    $process.ProcessorAffinity = [intptr]4
    node scripts/bench-report.mjs --avx2
} finally {
    $process.ProcessorAffinity = $original
}
```

The [SIMD suite](../scripts/bench-simd.mjs) checks a wrapping scalar reference for 325 lengths at eight offsets per kernel. Timed inputs start one and two integers into the allocation. The additional aligned cases start both streams on 32-byte boundaries. The [sample functions](../examples/small.stl) use the same source bodies, separate objects and the same C ABI. Their driver checks extreme inputs and measures two million indirect calls per sample after a warm-up batch. The loop and slice suites calibrate each batch toward five milliseconds, capped at 4,194,304 calls. Each round uses nine timed batches in rotated order. All results exclude compilation, linking and process startup.

Each table entry is the median of the three paired percentages `100 * (1 - Steel_ns / Rust_ns)` computed from the reported per-round medians. A positive number favors Steel. Negative values favor Rust. For very short calls the harness and measurement noise are substantial. Even on a single logical processor the absolute timings varied. The round counts show how often the ordering was consistent.

| Case | Time saved by Steel (%) | Rounds with lower time |
| --- | ---: | ---: |
| sum 3 | -2.7 | 1 |
| sum 16 | 39.3 | 3 |
| sum 127 | 5.1 | 2 |
| sum 4096 | 31.6 | 3 |
| sum 65536 | 39.2 | 3 |
| sum 4096 aligned | 3.8 | 3 |
| sum 65536 aligned | -0.9 | 1 |
| dot 3 | 2.1 | 3 |
| dot 16 | 34.1 | 3 |
| dot 127 | 11.9 | 3 |
| dot 4096 | 11.8 | 3 |
| dot 65536 | 13.5 | 2 |
| dot 4096 aligned | -3.0 | 1 |
| dot 65536 aligned | -7.5 | 0 |
| positive 3 | -28.2 | 0 |
| positive 16 | 45.7 | 3 |
| positive 127 | 13.3 | 3 |
| positive 4096 | 13.6 | 3 |
| positive 65536 | 32.7 | 3 |
| positive 4096 aligned | 3.0 | 2 |
| positive 65536 aligned | 0.5 | 2 |
| cycle4 4 | 3.4 | 3 |
| cycle4 64 | -0.7 | 1 |
| cycle4 4096 | -1.4 | 1 |
| cycle4 65536 | 1.3 | 3 |
| mixed 4 | -9.3 | 0 |
| mixed 64 | -1.3 | 1 |
| mixed 4096 | 6.0 | 2 |
| mixed 65536 | -2.0 | 1 |
| feedback 4 | 12.1 | 3 |
| feedback 64 | 14.7 | 3 |
| feedback 4096 | 8.7 | 3 |
| feedback 65536 | 0.9 | 3 |
| branch 4 | 8.8 | 3 |
| branch 64 | 3.4 | 3 |
| branch 4096 | 11.0 | 3 |
| branch 65536 | 15.0 | 3 |
| add | -2.7 | 0 |
| smaller | 3.8 | 2 |
| score | -8.3 | 1 |

### Independent repeat

A [second three-round run](benchmarks/avx2-repeat-windows.txt) on the same machine using `node scripts/bench-report.mjs --avx2` gave Steel the lower median in 29 of 40 cases and all three rounds in 21. At length 4096 the shifted sum, dot product, positive sum, recurrence and state-dependent branch favored Steel in every round of both runs. The aligned dot product favored Rust by median in both runs. The two logs are reported separately to expose variation.

### What changed

* At 4096 elements, the default offsets favored Steel across all three rounds for sum, dot and positive sum. The aligned dot product favored Rust in two rounds. At 65536 aligned elements Rust won the dot product in every round. A comparison using only shifted inputs would hide that difference.
* The ordered branch and the affine recurrence favored Steel across all tested lengths in every round. The two other polynomial cases were sensitive to length and had mixed outcomes.
* The Windows `.text` section of the three small functions measured 80 bytes with Steel `-O2`, 87 bytes with fixed 32-byte leaf alignment and 39 bytes with the final size-dependent alignment. `add` became `lea` followed by `ret`. All three avoid stack frames. Rust still measured lower times for `add` and `score` by median.
* Native AVX2 requires compatible hardware and OS state. These tests cover the native x86-64 backend on Windows. The restricted Wasm path retains its separate verifier and execution budget.

## Earlier 128-bit SIMD and branch selection on Windows x86-64

These measurements predate the x86-64 leaf emitter and the additional alignment cases.

At 4096 elements, Steel used 10–24% less time for an integer sum and 4–6% less time for the state-dependent branch than the corresponding optimized Rust controls. The dot product changed winner between runs. Rust was faster on all three periodic calculations when given the same closed forms at this length.

The [recorded output](benchmarks/native-o3-windows.txt) contains two complete runs on an Intel Core i5-12450HX with rustc 1.99.0. Both compilers targeted baseline x86-64 with optimization level 3. The Rust builds disabled overflow checks to match wrapping integer arithmetic. Each comparison uses separately compiled functions called indirectly through the same C ABI in one process. The driver supplies runtime inputs through `black_box` and consumes a checksum. It calibrates batches separately for each case and rotates their order. Each value is the median of nine batches in nanoseconds per call. Startup, linking, validation and input allocation are outside the timed region.

To repeat the CPU affinity used here, run the following in a fresh PowerShell process on a machine with logical processor 2 available. The original mask is restored when the measurements finish.

```powershell
$process = [System.Diagnostics.Process]::GetCurrentProcess()
$original = $process.ProcessorAffinity
try {
    $process.ProcessorAffinity = [intptr]4
    foreach ($run in 1, 2) {
        node scripts/bench-suite.mjs
        node scripts/bench-simd.mjs
    }
} finally {
    $process.ProcessorAffinity = $original
}
```

### Checked slices

The [SIMD benchmark](../scripts/bench-simd.mjs) uses the [Steel examples](../examples/simd.stl) and idiomatic Rust iterator reductions. Both receive pointers to the same live slice descriptors and compute the same sums modulo 2^32. The dot product requires the second slice to cover the first. The driver checks a scalar reference at 262 lengths and four starting offsets per kernel, including empty inputs and both signed integer extremes. The timed slices start one and two elements into the allocation.

| 4096 elements | Steel -O2, runs 1 / 2 | Steel -O3, runs 1 / 2 | Rust -O3, runs 1 / 2 |
| --- | ---: | ---: | ---: |
| Sum | 1510.11 / 1577.29 | 129.89 / 135.18 | 170.57 / 150.03 |
| Dot product | 2150.00 / 2168.85 | 638.18 / 665.06 | 651.88 / 650.00 |
| Sum of positive values | 2902.05 / 2888.18 | 257.69 / 257.71 | 264.86 / 263.67 |

The largest change relative to Steel's own scalar implementation was about 11.6×. Rust won all three length-16 cases in both runs. The positive-sum margin at length 4096 was only 2–3%. The data fit different cache levels at different lengths and these repeated calls favor warm inputs. Two medians do not establish statistical significance.

### Equal mathematical transformations

The [loop suite](../scripts/bench-suite.mjs) checks 519 lengths and seven seeds per loop, then checks very large lengths including `usize::MAX` against bounded formulas on 64-bit targets. The original Rust source and grouped implementations remain in the output. The additional prefix column uses a full period and a selected remainder. For the recurrence it also uses the same four-bit composition table. The matched column gives Rust the same polynomial coefficients and prefix lookup as Steel. The branch control unrolls the same three ordered updates per period. All functions take the seed and length at runtime.

| 4096 iterations | Steel -O3, runs 1 / 2 | Rust direct, runs 1 / 2 | Rust matched, runs 1 / 2 |
| --- | ---: | ---: | ---: |
| Period-four sum | 1.62 / 1.50 | 242.82 / 280.83 | 1.37 / 1.37 |
| Period-three and period-five products | 2.44 / 2.29 | 4450.39 / 3401.17 | 2.13 / 2.07 |
| Affine recurrence | 4.13 / 3.39 | 2781.84 / 2891.41 | 2.81 / 3.29 |
| State-dependent branch | 2209.18 / 2186.72 | 2427.54 / 2411.04 | 2361.82 / 2284.77 |

The large ratios versus direct loops include an algorithm change. At the shortest durations the call and timing harness account for a meaningful part of the measurement. No ratio here applies to all programs, other CPUs, compilation latency or the isolated Wasm profile. For the specific optimization guards see [native selection](ir-spec.md#native-x86-64-selection).

## Historical measurements before native SIMD and branch selection

The [loop suite](../scripts/bench-suite.mjs) compiles the same four loop bodies to separate native objects with Steel `-O3` and rustc 1.99.0 `-Copt-level=3`. The Rust controls use wrapping integer semantics. Both receive the seed and length at runtime through the same C ABI. A third implementation gives Rust each grouping formula explicitly. It measures how fast the alternative algorithm can run when the programmer supplies it.

For every loop, the driver checks 519 lengths and seven seeds including both i32 extremes. It calls all implementations indirectly, cycles the test order, uses black-box inputs and consumes the result. Each of nine timed samples uses a separately calibrated batch. The numbers below are median nanoseconds per call for 4096 original iterations in two runs on the same machine. The [full output](benchmarks/periodic-windows.txt) includes sizes 4, 64, 4096 and 65536.

| Loop | Steel, runs 1 / 2 | Rust, same source | Rust, manually grouped |
| --- | ---: | ---: | ---: |
| Sum over four elements | 15.83 / 20.22 | 408.33 / 404.00 | 5.57 / 7.20 |
| Subtract products of periods three and five | 61.50 / 60.34 | 7978.52 / 12889.84 | 47.14 / 46.84 |
| Multiply the previous total by three and add a cyclic term | 30.09 / 35.49 | 2972.27 / 3022.07 | 19.62 / 23.70 |
| Conditional update based on previous total | 8934.77 / 9207.81 | 5281.05 / 6542.58 | — |

Steel recognizes the first three [loop shapes](ir-spec.md#periodic-loop-reductions) automatically. The work scales with the period for sums and with the period plus the logarithm of the number of cycles for the affine update. At length 4096 the mixed-period loop was about 130–214 times faster than the same source compiled by Rust. Hand-grouped Rust was faster than Steel on all three at this size. Rust also won every four-iteration test and the conditional loop at every tested length. Machine load and CPU frequency affected timings. These are workload-specific algorithmic wins. They do not establish a general speed ratio.

### Bounded Wasm example

Run `node scripts/run-agent.mjs examples/periodic.stl --max-stack-bytes=0 1000000000` after building the release CLI. The [example](../examples/periodic.stl) sums products of two repeating signals. In one period of 15 samples each pair of residues occurs once. The reference sum over a complete period is 30. The first 10 terms contribute another 17 after 66,666,666 complete periods. The result is 1,999,999,997. Steel evaluates only the 15 weighted terms. The binary verifier reports one i32 input, zero pages, zero shadow stack bytes and the normal million-block ceiling. This test checks correctness and admission under the host limits. It does not measure wall-clock latency or the memory used by Node.

## Object generation and single-loop comparison

The [native benchmark](../scripts/bench-native.mjs) uses the same source body in both languages. Each call constructs four integers from a seed and sums cyclically indexed elements in a loop. It compares optimized object generation without linking. Steel uses `-O2 --emit=obj` with Cranelift and Rust uses `--emit=obj -Copt-level=2`. The script invokes the selected compiler directly where possible. Timings include process startup and file I/O. They exclude building the compilers.

A Rust driver links both independent objects into one process. It checks each kernel against a reference sum for every length from 0 through 4096, exercises positive and negative seeds, and compares checksums. It then times 4096 calls per sample with 4096 loop iterations per call. The timed section excludes compilation, linking, process startup, reference validation and printing.

In the [paired run](benchmarks/periodic-windows.txt) with a local binary saved immediately before periodic reductions, current Steel emitted its object in 53.12 ms, previous Steel in 56.14 ms and Rust in 142.74 ms. Execution took 15 ns, 4464 ns and 400 ns per call respectively. All three checksums were 142573568. This `-O2` single-loop benchmark has fixed batch sizes. Use the calibrated suite above to compare short operations.

### Earlier measurements before periodic reductions

The following historical comparison measured scalar promotion and unsigned-remainder range analysis on the same platform. Each row belongs to that earlier test session.

| Compiler | Object generation, 7 samples | Execution per call, 9 samples |
| --- | ---: | ---: |
| Earlier Steel | 98.85 ms | 15.109 µs |
| Steel with SSA promotion and range analysis | 96.94 ms | 11.919 µs |
| Rust | 268.35 ms | 0.834 µs |

All checksums were 142573568. The new Steel kernel took about 21% less time than the earlier one. Steel generated its object about 2.77 times faster than Rust, while Rust executed this kernel about 14.3 times faster. A second paired run gave 95.24 ms and 12.101 µs for Steel, 266.04 ms and 0.855 µs for Rust. The short test is sensitive to startup overhead. Rust and Steel have different language features and checking costs. These results cover one scalar reduction on one machine and exclude the Wasm agent runner.

## Frontend scalability

The [check benchmark](../scripts/bench-check.mjs) generates an integer match with a catch-all and times `stl check` including process startup. The old verifier maintained sets of dominators. The current verifier computes immediate dominators and answers dominance queries with tree intervals. The table shows five-sample debug medians before and after the change, using binaries saved during development. The second binary also includes additional safety checks.

| Explicit arms | Earlier Steel | Updated Steel |
| ---: | ---: | ---: |
| 32 | 56.36 ms | 58.42 ms |
| 256 | 129.73 ms | 53.56 ms |
| 512 | 369.18 ms | 69.42 ms |

The largest case improved about 5.3 times. The small case shows no clear improvement. Tests compare the new dominance algorithm against independent path removal on all 512 directed graphs of three nodes.

## What to measure next

Repeat the matched controls on independent x86-64 hosts and include cold inputs, larger working sets and application programs. Investigate small-input overhead, register pressure for dot products and aggregate copies. Measure cold object generation, repeated edits, full linking and execution separately. For [finite policies](agent-profile.md), measure offline table generation and subsequent data lookup separately from direct computation.
