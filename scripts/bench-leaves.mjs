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
// The composed scalar examples use the same source for Steel and Rust.
const scalars = readFileSync(repo('examples/scalars.stl'), 'utf8');
const names = ['stride','shared','rank','wrap_scale'];
const source = scalars + '\n' + ['examples/simd.stl', 'examples/small.stl'].map(s => readFileSync(repo(s), 'utf8')).join('\n') + `
fn cycle4(seed:i32, n:usize)->i32 {
    let a = [seed, seed+1, seed-1, seed+2];
    let mut i:usize = 0;
    let mut total:i32 = 0;
    while i<n { total=total+a[i%4]; i=i+1; }
    total
}
fn mixed(seed:i32,n:usize)->i32 {
    let a=[3,seed,12]; let b=[seed,4,11,seed-1,2];
    let mut i:usize=0; let mut total:i32=0;
    while i<n { total=total-a[i%3]*b[i%5]; i=i+1; }
    total
}
`;
const decisions = {
    credit: 'add(score(x,y),smaller(x,y))',
    reverse_credit: 'add(smaller(y,x),score(x,y))',
    recover: 'add(score(x,y),y)',
    low_twice: 'add(smaller(x,y),smaller(y,x))',
};
const wrappers = p => Object.entries(decisions).map(([name, expr]) =>
    `fn ${p}_${name}(x:i32,y:i32)->i32 { ${expr.replace(/(score|add|smaller)\(/g,p+'_$1(')} }`
).join('\n');
const composed = p => `
${wrappers(p)}
fn ${p}_capped(x:i32,y:i32,z:i32)->i32 { ${p}_smaller(${p}_add(x,y),z) }
fn ${p}_bounded(x:i32,y:i32,z:i32)->i32 { ${p}_smaller(${p}_score(x,y),z) }
fn ${p}_pair(x:i32,y:i32)->i32 {
    let lo=${p}_smaller(x,y);
    let hi=if x>y {x} else {y};
    ${p}_add(lo,hi)
}
`;
const abi = `#[repr(C)] pub struct View(*const i32, usize);`;
const rust = abi + scalars.replaceAll('fn ', '#[unsafe(no_mangle)] pub extern "C" fn rust_') + `
#[unsafe(no_mangle)] pub extern "C" fn rust_sum(v:&View)->i32 {
    // Every descriptor is constructed from a live immutable slice below.
    unsafe {std::slice::from_raw_parts(v.0,v.1)}.iter().copied().sum()
}
#[unsafe(no_mangle)] pub extern "C" fn rust_dot(a:&View,b:&View)->i32 {
    // All views come from live slices below, including overlapping inputs.
    let a=unsafe{std::slice::from_raw_parts(a.0,a.1)};
    let b=&unsafe{std::slice::from_raw_parts(b.0,b.1)}[..a.len()];
    a.iter().zip(b).map(|(&x,&y)|x*y).sum()
}
#[unsafe(no_mangle)] pub extern "C" fn rust_positive(a:&View)->i32 {
    unsafe{std::slice::from_raw_parts(a.0,a.1)}.iter().map(|&x|x.max(0)).sum()
}
#[unsafe(no_mangle)] pub extern "C" fn rust_add(x:i32,y:i32)->i32 {x+y}
#[unsafe(no_mangle)] pub extern "C" fn rust_smaller(x:i32,y:i32)->i32 {x.min(y)}
#[unsafe(no_mangle)] pub extern "C" fn rust_score(x:i32,y:i32)->i32 {
    if x<y {x*3+y} else {x-y*2}
}
#[unsafe(no_mangle)] pub extern "C" fn rust_capped(x:i32,y:i32,z:i32)->i32 {rust_smaller(rust_add(x,y),z)}
#[unsafe(no_mangle)] pub extern "C" fn rust_bounded(x:i32,y:i32,z:i32)->i32 {rust_smaller(rust_score(x,y),z)}
#[unsafe(no_mangle)] pub extern "C" fn rust_pair(x:i32,y:i32)->i32 {rust_add(rust_smaller(x,y),x.max(y))}
#[unsafe(no_mangle)] pub extern "C" fn rust_cycle4(seed:i32,n:usize)->i32 {
    seed*(n as i32)+2*((n/4) as i32)+i32::from(n%4==2)
}
${wrappers('rust').replaceAll('fn ', '#[unsafe(no_mangle)] pub extern "C" fn ')}
// Same closed form as the matrix. Generate coefficients at compile time.
const ROWS:[[i32;3];16]={
    let mut rows=[[0;3];16];
    let mut i=0;
    while i<15 {
        let (a,b)=[(3,0),(0,1),(12,0)][i%3];
        let (c,d)=[(0,1),(4,0),(11,0),(-1,1),(2,0)][i%5];
        let [u,v,w]=rows[i];
        rows[i+1]=[u-a*c,v-a*d-b*c,w-b*d];
        i+=1;
    }
    rows
};
#[unsafe(no_mangle)] pub extern "C" fn rust_mixed(x:i32,n:usize)->i32 {
    let [a,b,c]=ROWS[n%15];
    let [d,e,f]=ROWS[15];
    let q=(n/15) as i32;
    ((c+q*f)*x+(b+q*e))*x+(a+q*d)
}`;

const driver = abi + `
use std::{hint::black_box,time::Instant};
unsafe extern "C" {
    ${all.map(p => `fn ${p}_sum(v:&View)->i32;
    fn ${p}_dot(a:&View,b:&View)->i32;
    fn ${p}_positive(a:&View)->i32;
    fn ${p}_add(x:i32,y:i32)->i32;
    fn ${p}_smaller(x:i32,y:i32)->i32;
    fn ${p}_score(x:i32,y:i32)->i32;
    fn ${p}_capped(x:i32,y:i32,z:i32)->i32;
    fn ${p}_bounded(x:i32,y:i32,z:i32)->i32;
    ${names.map(k => 'fn '+p+'_'+k+'(x:i32,y:i32)->i32;').join('\n    ')}
    fn ${p}_pair(x:i32,y:i32)->i32;
    ${Object.keys(decisions).map(k => 'fn '+p+'_'+k+'(x:i32,y:i32)->i32;').join('\n    ')}
    fn ${p}_mixed(x:i32,n:usize)->i32;
    fn ${p}_cycle4(x:i32,n:usize)->i32;`).join('\n')}
}
const N:usize=${all.length};
const SUM:[unsafe extern "C" fn(&View)->i32;N]=[${all.map(p => p+'_sum')}];
const DOT:[unsafe extern "C" fn(&View,&View)->i32;N]=[${all.map(p => p+'_dot')}];
const POS:[unsafe extern "C" fn(&View)->i32;N]=[${all.map(p => p+'_positive')}];
const ADD:[unsafe extern "C" fn(i32,i32)->i32;N]=[${all.map(p => p+'_add')}];
const SMALLER:[unsafe extern "C" fn(i32,i32)->i32;N]=[${all.map(p => p+'_smaller')}];
const SCORE:[unsafe extern "C" fn(i32,i32)->i32;N]=[${all.map(p => p+'_score')}];
const CAPPED:[unsafe extern "C" fn(i32,i32,i32)->i32;N]=[${all.map(p => p+'_capped')}];
const BOUNDED:[unsafe extern "C" fn(i32,i32,i32)->i32;N]=[${all.map(p => p+'_bounded')}];
const AFFINE: [(&str, [unsafe extern "C" fn(i32,i32)->i32;N]); ${names.length}] = [
    ${names.map(k => '("'+k+'",['+all.map(p => p+'_'+k)+'])').join(',\n    ')}
];
const PAIR:[unsafe extern "C" fn(i32,i32)->i32;N]=[${all.map(p => p+'_pair')}];
const CYCLE:[unsafe extern "C" fn(i32,usize)->i32;N]=[${all.map(p => p+'_cycle4')}];
const MIXED:[unsafe extern "C" fn(i32,usize)->i32;N]=[${all.map(p => p+'_mixed')}];
const DECISIONS: [(&str, [unsafe extern "C" fn(i32,i32)->i32;N]); ${Object.keys(decisions).length}] = [
    ${Object.keys(decisions).map(k => '("'+k+'",['+all.map(p => p+'_'+k)+'])').join(',\n    ')}
];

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
    for (n,lag) in [(127,1i32),(4096,0),(4096,1),(4096,8),(4096,-8),(4096,16),
                    (4096,24),(4096,8192),(65536,8),(65536,131072)] {
        let i=start+16;
        let j=(i as i32+lag) as usize;
        let a=&data[i..i+n];
        let b=&data[j..j+n+1];
        let expected=a.iter().zip(b).fold(0i32,|s,(&x,&y)|s.wrapping_add(x.wrapping_mul(y)));
        let (a,b)=(View(a.as_ptr(),n),View(b.as_ptr(),n+1));
        for f in DOT {assert_eq!(unsafe{f(&a,&b)},expected);}
        bench(&format!("dot {n} lag {lag}"),DOT,(16777216/n) as i32,
            |f,_|unsafe{f(black_box(&a),black_box(&b))});
    }
    // Independent allocations. Align each start separately and vary the
    // second address to cover both aligned and split vector loads.
    let other:Vec<_>=data.iter().rev().copied().collect();
    let second=other.as_ptr().align_offset(64);
    for n in [4096,16384,65536,262144] {
        for offset in [0,1] {
            let a=&data[start..][..n];
            let b=&other[second+offset..][..n];
            let expected=a.iter().zip(b).fold(0i32,|s,(&x,&y)|s.wrapping_add(x.wrapping_mul(y)));
            let (a,b)=(View(a.as_ptr(),n),View(b.as_ptr(),n));
            for f in DOT {assert_eq!(unsafe{f(&a,&b)},expected);}
            bench(&format!("dot split {n} +{}B",offset*4),DOT,(16777216/n) as i32,
                |f,_|unsafe{f(black_box(&a),black_box(&b))});
        }
    }
    for n in [127,4096,65536] {
        let s=&data[start..start+n];
        let a=View(s.as_ptr(),n);
        let expected=s.iter().fold(0i32,|acc,&x|acc.wrapping_add(x.max(0)));
        for f in POS {assert_eq!(unsafe{f(&a)},expected);}
        bench(&format!("positive {n}"),POS,(16777216/n) as i32,|f,_|unsafe{f(black_box(&a))});
    }
    let mut state=92827451u64;
    for _ in 0..65536 {
        state=state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let (x,y)=(state as i32,(state>>32) as i32);
        for f in ADD {assert_eq!(unsafe{f(x,y)},x.wrapping_add(y));}
        for f in SMALLER {assert_eq!(unsafe{f(x,y)},x.min(y));}
        for f in SCORE {assert_eq!(unsafe{f(x,y)},if x<y{x*3+y}else{x-y*2});}
        let z=x.rotate_left(13);
        for f in CAPPED {assert_eq!(unsafe{f(x,y,z)},x.wrapping_add(y).min(z));}
        for f in BOUNDED {assert_eq!(unsafe{f(x,y,z)},(if x<y{x*3+y}else{x-y*2}).min(z));}
        for (_,ops) in AFFINE {
            let expected = unsafe{ops[N-1](x,y)};
            for f in ops {assert_eq!(unsafe{f(x,y)},expected);}
        }
        for f in PAIR {assert_eq!(unsafe{f(x,y)},x.wrapping_add(y));}
        for (_,ops) in DECISIONS {
            let expected = unsafe{ops[N-1](x,y)};
            for f in ops {assert_eq!(unsafe{f(x,y)},expected);}
        }
        for n in [state as usize,i32::MAX as usize, (state as usize) & 0x7fffffff] {
            let expected=unsafe{MIXED[N-1](x,n)};
            for f in MIXED {assert_eq!(unsafe{f(x,n)},expected);}
        }
        for f in CYCLE {let n=state as usize; assert_eq!(unsafe{f(x,n)},x*(n as i32)+2*((n/4) as i32)+i32::from(n%4==2));}
    }
    for n in [4,64,4096,65536] {
        bench(&format!("cycle4 {n}"),CYCLE,2000000,|f,i|unsafe{f(i,black_box(n))});
    }
    bench("cycle4 varying",CYCLE,2000000,|f,i|unsafe{f(i,black_box(i as usize))});
    bench("add ramp",ADD,2000000,|f,i|unsafe{f(i,black_box(2000000-i))});
    bench("smaller ramp",SMALLER,2000000,|f,i|unsafe{f(i,black_box(2000000-i))});
    bench("smaller varying",SMALLER,2000000,|f,i|unsafe{f(i,black_box(i.wrapping_mul(1640531513)))});
    bench("score ramp",SCORE,2000000,|f,i|unsafe{f(i,black_box(2000000-i))});
    bench("smaller(add(x,y),z)",CAPPED,2000000,|f,i|unsafe{f(i,black_box(i.wrapping_mul(1640531513)),i.rotate_left(13))});
    bench("smaller(score(x,y),z)",BOUNDED,2000000,|f,i|unsafe{f(i,black_box(i.wrapping_mul(1640531513)),i.rotate_left(13))});
    bench("add(min,max)",PAIR,2000000,|f,i|unsafe{f(i,black_box(i.wrapping_mul(1640531513)))});
    for (name,ops) in AFFINE {
        bench(name,ops,2000000,|f,i|unsafe{f(i,black_box(i.wrapping_mul(1640531513)))});
    }
    bench("score varying",SCORE,2000000,|f,i|unsafe{f(i,black_box(i.wrapping_mul(1640531513)))});
    for (name,ops) in DECISIONS {
        bench(name,ops,2000000,|f,i|unsafe{f(i,black_box(i.wrapping_mul(1640531513)))});
    }
    for n in [4,64,4096,65536,usize::MAX] {
        bench(&format!("mixed {n}"),MIXED,2000000,|f,i|unsafe{f(i,black_box(n))});
    }
    bench("mixed varying",MIXED,2000000,|f,i|unsafe{f(i,black_box(i as usize))});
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
        writeFileSync(join(dir,p+'.stl'), source.replaceAll('fn ', 'fn '+p+'_') + composed(p));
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
