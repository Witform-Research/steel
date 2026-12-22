// Supplement to the 40-case matrix. Link all candidates and Rust once, then
// rotate indirect calls through the same timing loop on the same input.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const exe = process.platform === 'win32' ? '.exe' : '';
const repo = path => fileURLToPath(new URL('../' + path, import.meta.url));
const inputs = process.argv.slice(2);
const compilers = inputs.length ? inputs.map(s => resolve(s)) : [repo('target/release/stl' + exe)];
const labels = compilers.map((_, i) => 'v' + i);
const all = [...labels, 'rust'];
const source = ['examples/simd.stl', 'examples/small.stl'].map(s => readFileSync(repo(s), 'utf8')).join('\n') + `
fn cycle4(seed:i32, n:usize)->i32 {
    let a = [seed, seed+1, seed-1, seed+2];
    let mut i:usize = 0;
    let mut total:i32 = 0;
    while i<n { total=total+a[i%4]; i=i+1; }
    total
}
`;
const abi = `#[repr(C)] pub struct View(*const i32, usize);`;
const rust = abi + `
#[unsafe(no_mangle)] pub extern "C" fn rust_sum(v:&View)->i32 {
    // Every descriptor is constructed from a live immutable slice below.
    unsafe {std::slice::from_raw_parts(v.0,v.1)}.iter().copied().sum()
}
#[unsafe(no_mangle)] pub extern "C" fn rust_score(x:i32,y:i32)->i32 {
    if x<y {x*3+y} else {x-y*2}
}
#[unsafe(no_mangle)] pub extern "C" fn rust_cycle4(seed:i32,n:usize)->i32 {
    seed*(n as i32)+2*((n/4) as i32)+i32::from(n%4==2)
}`;

const driver = abi + `
use std::{hint::black_box,time::Instant};
unsafe extern "C" {
    ${all.map(p => `fn ${p}_sum(v:&View)->i32;
    fn ${p}_score(x:i32,y:i32)->i32;
    fn ${p}_cycle4(x:i32,n:usize)->i32;`).join('\n')}
}
const N:usize=${all.length};
const SUM:[unsafe extern "C" fn(&View)->i32;N]=[${all.map(p => p+'_sum')}];
const SCORE:[unsafe extern "C" fn(i32,i32)->i32;N]=[${all.map(p => p+'_score')}];
const CYCLE:[unsafe extern "C" fn(i32,usize)->i32;N]=[${all.map(p => p+'_cycle4')}];

fn bench<F:Copy>(name:&str, ops:[F;N], count:i32, call:impl Fn(F,i32)->i32) {
    let mut samples = [const {Vec::new()};N];
    let mut check=None;
    for pass in 0..(5*N) {
        for j in 0..N {
            let k=(pass+j)%N;
            let f=black_box(ops[k]);
            let mut sum=0i32;
            let start=Instant::now();
            for i in 0..count {
                sum=sum.wrapping_add(call(f,black_box(i)));
            }
            black_box(sum);
            let ns=start.elapsed().as_secs_f64()*1e9/f64::from(count);
            assert_eq!(*check.get_or_insert(sum),sum);
            if pass>=N {samples[k].push(ns);}
        }
    }
    print!("{name:24}");
    for mut v in samples {
        v.sort_by(f64::total_cmp);
        print!(" {:10.3}",(v[2*N-1]+v[2*N])*0.5);
    }
    println!();
}
fn main() {
    let data:Vec<_>=(0..262176i32).map(|i|i.wrapping_mul(0x5718329)).collect();
    let start=data.as_ptr().align_offset(64);
    println!("{:24}${all.map(s => s.padStart(11)).join('')}","ns/call");
    for (n,offset) in [(127,1),(256,0),(4096,0),(4096,8),(65536,0),(65536,8),(65536,1),(262144,0)] {
        let s=&data[start+offset..][..n];
        let v=View(s.as_ptr(),s.len());
        let expected=s.iter().copied().fold(0i32,i32::wrapping_add);
        for f in SUM {assert_eq!(unsafe{f(&v)},expected);}
        bench(&format!("sum {n} +{}B",offset*4),SUM,(33554432/n) as i32,|f,_|unsafe{f(black_box(&v))});
    }
    let mut state=92827451u64;
    for _ in 0..65536 {
        state=state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let (x,y)=(state as i32,(state>>32) as i32);
        for f in SCORE {assert_eq!(unsafe{f(x,y)},if x<y{x*3+y}else{x-y*2});}
        for f in CYCLE {let n=state as usize; assert_eq!(unsafe{f(x,n)},x*(n as i32)+2*((n/4) as i32)+i32::from(n%4==2));}
    }
    for n in [4,64,4096,65536] {
        bench(&format!("cycle4 {n}"),CYCLE,2000000,|f,i|unsafe{f(i,black_box(n))});
    }
    bench("cycle4 varying",CYCLE,2000000,|f,i|unsafe{f(i,black_box(i as usize))});
    bench("score ramp",SCORE,2000000,|f,i|unsafe{f(i,black_box(2000000-i))});
    bench("score varying",SCORE,2000000,|f,i|unsafe{f(i,black_box(i.wrapping_mul(1640531513)))});
}
`;

const dir = mkdtempSync(join(tmpdir(), 'steel-leaves-'));
const run = (bin, args) => execFileSync(bin, args, {cwd:dir, windowsHide:true, encoding:'utf8'});
try {
    const rustc = process.env.RUSTC || 'rustc';
    const flags = ['--edition=2024','-Copt-level=3','-Coverflow-checks=off','-Ctarget-feature=+avx2'];
    console.log(process.platform, process.arch, run(rustc,['--version']).trim());
    for (const [i, bin] of compilers.entries()) {
        const p = labels[i];
        console.log(p, inputs[i] || 'target/release/stl');
        writeFileSync(join(dir,p+'.stl'), source.replaceAll('fn ', 'fn '+p+'_'));
        run(bin, ['build',p+'.stl','-O3','--cpu=avx2','--emit=obj','-o',p+'.o']);
    }
    writeFileSync(join(dir,'rust.rs'), rust);
    writeFileSync(join(dir,'driver.rs'), driver);
    run(rustc, [...flags,'--crate-type=lib','--emit=obj','rust.rs','-o','rust.o']);
    const host = join(dir,'driver'+exe);
    run(rustc,[...flags,'driver.rs',...all.map(p=>'-Clink-arg='+p+'.o'),'-o',host]);
    process.stdout.write(run(host,[]));
} finally {
    rmSync(dir,{recursive:true,force:true});
}
