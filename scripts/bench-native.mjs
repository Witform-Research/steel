// One source body accepted by both front ends, two separate object files.
// No Cargo build, linker, process startup or I/O inside the execution timer.
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync } from 'node:child_process';

const win = process.platform === 'win32';
const stl = fileURLToPath(new URL('../target/release/stl' + (win ? '.exe' : ''), import.meta.url));
const baseline = process.argv[2] && resolve(process.argv[2]);
const names = baseline ? ['steel','rust','baseline'] : ['steel','rust'];
const dir = mkdtempSync(join(tmpdir(), 'steel-native-'));
const run = (bin, args) => execFileSync(bin, args, { cwd: dir, encoding: 'utf8', windowsHide: true });
const body = `(seed: i32, n: usize) -> i32 {
    let data = [seed, seed + 1, seed - 1, seed + 2];
    let mut i: usize = 0;
    let mut total: i32 = 0;
    while i < n {
        total = total + data[i % 4];
        i = i + 1;
    }
    total
}`;
const harness = `
use std::{hint::black_box, time::Instant};
unsafe extern "C" {
    ${names.map(name => `fn ${name}_kernel(seed:i32, n:usize) -> i32;`).join("\n    ")}
}

fn main(){
    let kernels: [unsafe extern "C" fn(i32, usize)->i32; ${names.length}] = [${names.map(n => n+"_kernel").join(", ")}];
    for n in 0..=4096 {
        let seed = (n % 31) as i32 - 15;
        let expected = (0..n).map(|i| seed + [0,1,-1,2][i%4]).sum::<i32>();
        for kernel in kernels {
            assert_eq!(unsafe{kernel(seed,n)},expected);
        }
    }
    let mut times = vec![Vec::new(); kernels.len()];
    let mut checksum = 0;
    for pass in 0..10 {
        for k in 0..kernels.len() {
            let index = (k+pass)%kernels.len();
            let op = black_box(kernels[index]);
            let start = Instant::now();
            let mut sum = 0_i32;
            for i in 0..4096 {
                sum = sum.wrapping_add(unsafe{op(black_box(i%17), black_box(4096))});
            }
            let ns = start.elapsed().as_nanos() / 4096;
            if pass==0 && k==0 {checksum=sum;}
            assert_eq!(black_box(sum),checksum);
            if pass!=0 {times[index].push(ns);}
        }
    }
    for (name, mut samples) in [${names.map(n => JSON.stringify(n)).join(", ")}].into_iter().zip(times) {
        samples.sort_unstable();
        println!("{name} execution ns/call median={} samples={samples:?} checksum={checksum}", samples[4]);
    }
}
`;

try {
    writeFileSync(join(dir,'steel.stl'), 'fn steel_kernel' + body);
    writeFileSync(join(dir,'rust.rs'), '#[unsafe(no_mangle)] pub extern "C" fn rust_kernel' + body);
    writeFileSync(join(dir,'driver.rs'), harness);
    // Avoid charging the rustup shim on every iteration.
    const rustc = process.env.RUSTC || (() => {
        try { return run('rustup', ['which', 'rustc']).trim(); } catch { return 'rustc'; }
    })();
    console.log(process.platform, process.arch, run(rustc,['--version']).trim());
    const compilers = [
        [stl, ['build', 'steel.stl', '--emit=obj', '-O2', '-o', 'steel.o']],
        [rustc, ['--edition=2024', '--crate-type=lib', '--emit=obj', '-Copt-level=2', 'rust.rs', '-o', 'rust.o']]
    ];
    if (baseline) {
        writeFileSync(join(dir,'baseline.stl'), 'fn baseline_kernel' + body);
        compilers.push([baseline, ['build', 'baseline.stl', '--emit=obj', '-O2', '-o', 'baseline.o']]);
    }
    const times = names.map(() => []);
    for (let pass=0; pass<=7; pass++) {
        for (let k=0; k<names.length; k++) {
            const i=(pass+k)%names.length;
            const start = performance.now();
            run(...compilers[i]);
            if (pass) times[i].push(performance.now()-start);
        }
    }
    for (const [i,samples] of times.entries()) {
        samples.sort((a,b)=>a-b);
        console.log(JSON.stringify({compiler:names[i], object_median_ms:samples[3], samples}));
    }
    const driver = join(dir, win ? 'driver.exe' : 'driver');
    run(rustc, ['--edition=2024', 'driver.rs', '-O', ...names.map(n => '-Clink-arg=' + n + '.o'), '-o', driver]);
    console.log(run(driver, []).trim());
} finally {
    rmSync(dir, {recursive:true, force:true});
}
