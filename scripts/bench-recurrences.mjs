// Compare two Steel builds and hand-optimized Rust against the source computation.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const repo = file => fileURLToPath(new URL('../' + file, import.meta.url));
const paths = process.argv.slice(2);
if (paths.length !== 2) throw Error('Supply paths to two stl executables');
const source = ['examples/small.stl', 'examples/recurrences.stl']
    .map(file => readFileSync(repo(file), 'utf8')).join('\n') + `
fn reverse_cap(x:i32,y:i32,z:i32)->i32 { smaller(z,score(x,y)) }
fn reverse_add(x:i32,y:i32,z:i32)->i32 { add(z,score(x,y)) }
fn double_score(x:i32,y:i32,z:i32)->i32 { let t=score(x,y); add(t,t)+z }
`;
const names = [...source.matchAll(/\bfn (\w+)\(/g)].map(m => m[1]);
const call = new RegExp('\\b(' + names.join('|') + ')\\(', 'g');
// These controls receive the same recurrence identities explicitly and
// are compiled into a separate object to preserve the same C ABI.
const rust = source.replace(readFileSync(repo('examples/recurrences.stl'),'utf8'),'')
    .replace(call,'rust_$1(').replaceAll('fn ', '#[unsafe(no_mangle)] pub extern "C" fn ') + `
const fn windows()->[[(i32,i32);32];7] {
    let mut table=[[(0,0);32];7];
    let (mut factor,mut offset)=(81i32,1i32);
    let mut row=0;
    while row<7 {
        let (mut m,mut b)=(1i32,0i32);
        let mut i=0;
        while i<32 {
            table[row][i]=(m,b);
            m=m.wrapping_mul(factor);
            b=b.wrapping_mul(factor).wrapping_add(offset);
            i+=1;
        }
        factor=m;
        offset=b;
        row+=1;
    }
    assert!(factor==1 && offset==0);
    table
}
static TABLE:[[(i32,i32);32];7]=windows();
#[unsafe(no_mangle)]
pub extern "C" fn rust_feedback(seed:i32,n:usize)->i32{
    let mut q=n/4;
    let mut sum=0;
    for row in &TABLE {
        if q==0 {break;}
        let (m,b)=row[q&31];
        sum=m*sum+b;
        q>>=5;
    }
    let x=sum*(40*seed+8);
    match n%4 {
        0=>x, 1=>3*x+seed, 2=>9*x+4*seed+1, _=>27*x+13*seed+2
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn rust_swing(seed:i32,mut n:usize)->i32{
    let steps=[5,seed,11];
    let mut x=0;
    while n>=6 {
        let saved=x;
        for d in [5,seed,11,5,seed,11] {x=if x<seed {x+d}else{x-d};}
        n-=6;
        if x==saved {n%=6; break;}
    }
    for i in 0..n {
        let d=steps[i%3];
        x=if x<seed {x+d}else{x-d};
    }
    x
}
`;
const driver = `
use std::{hint::black_box, time::Instant};
${source}
unsafe extern "C" {
    ${['v0','v1','rust'].map(p=>`
    fn ${p}_feedback(s:i32,n:usize)->i32;
    fn ${p}_swing(s:i32,n:usize)->i32;
    fn ${p}_reverse_cap(x:i32,y:i32,z:i32)->i32;
    fn ${p}_reverse_add(x:i32,y:i32,z:i32)->i32;
    fn ${p}_double_score(x:i32,y:i32,z:i32)->i32;`).join('')}
}
type Loop=unsafe extern "C" fn(i32,usize)->i32;
type Scalar=unsafe extern "C" fn(i32,i32,i32)->i32;

fn sample<F:Copy>(name:&str,ops:[F;3], count:i32, invoke:impl Fn(F,i32)->i32){
    let mut times=[Vec::new(),Vec::new(),Vec::new()];
    // Equal input sequences, with enough repeats for short cycles.
    let mut repeats=[1usize;3];
    for pass in 0..15 {
        let mut checksum=None;
        for j in 0..3 {
            let k=(pass+j)%3;
            let op=black_box(ops[k]);
            let batch=||{
                let mut sum=0i32;
                for i in 0..count {sum=sum.wrapping_add(invoke(op,black_box(i)));}
                black_box(sum)
            };
            if pass==0 {
                while repeats[k]<65536 {
                    let start=Instant::now();
                    for _ in 0..repeats[k] {batch();}
                    if start.elapsed().as_micros()>=1000 {break;}
                    repeats[k]*=2;
                }
            }
            let start=Instant::now();
            let mut last=0;
            for _ in 0..repeats[k] {last=batch();}
            let ns=start.elapsed().as_secs_f64()*1e9/(f64::from(count)*repeats[k] as f64);
            assert_eq!(*checksum.get_or_insert(last),last);
            if pass>=3 {times[k].push(ns);}
        }
    }
    print!("{name:25}");
    for mut v in times {v.sort_by(f64::total_cmp);print!(" {:10.3}",(v[5]+v[6])/2.0);}
    println!();
}

fn main(){
    println!("{:25} {:>10} {:>10} {:>10}","ns/call","v0","v1","rust");
    let feedbacks:[Loop;3]=[v0_feedback,v1_feedback,rust_feedback];
    let swings:[Loop;3]=[v0_swing,v1_swing,rust_swing];
    let vary=|i:i32|i.wrapping_mul(1640531513);
    for n in [3usize,12,63,64,65,1024,65535,65536,65537]{
        for seed in (0..64).map(vary).chain([i32::MIN,i32::MAX,-15,15]){
            let reference=(feedback(seed,n),swing(seed,n));
            for k in 0..3 {
                assert_eq!(unsafe{(feedbacks[k](seed,n),swings[k](seed,n))},reference);
            }
        }
    }
    for n in [63usize,64,65,65535,65536,65537] {
        sample(&format!("feedback {n}"),feedbacks,1000000,
            |f,i|unsafe{f(vary(i),black_box(n))});
    }
    sample("feedback varying",feedbacks,1000000,
        |f,i|unsafe{f(vary(i),black_box(i as usize))});
    for n in [9usize,64,1024,65536] {
        let reps=(16777216/n) as i32;
        sample(&format!("swing small {n}"),swings,reps,
            |f,i|unsafe{f(i%31-15,black_box(n))});
        sample(&format!("swing wide {n}"),swings,reps,
            |f,i|unsafe{f(vary(i),black_box(n))});
    }
    let cases:[(&str,[Scalar;3],fn(i32,i32,i32)->i32);3]=[
        ("reverse_cap",[v0_reverse_cap,v1_reverse_cap,rust_reverse_cap],reverse_cap),
        ("reverse_add",[v0_reverse_add,v1_reverse_add,rust_reverse_add],reverse_add),
        ("double_score",[v0_double_score,v1_double_score,rust_double_score],double_score),
    ];
    for (name,ops,reference) in cases {
        for i in 0..65536 {
            let (x,y,z)=(vary(i),vary(i).rotate_left(13),i-12345);
            for f in ops {assert_eq!(unsafe{f(x,y,z)},reference(x,y,z));}
        }
        sample(name,ops,2000000,|f,i|unsafe{f(i,vary(i),i.rotate_left(13))});
    }
}
`;

const dir = mkdtempSync(join(tmpdir(), 'steel-recurrences-'));
const run = (bin, args) => execFileSync(bin,args,{cwd:dir,windowsHide:true,encoding:'utf8'});
try {
    const rustc = process.env.RUSTC || 'rustc';
    console.log(process.platform, process.arch, 'avx2', run(rustc,['--version']).trim());
    for (const [i,path] of paths.entries()) {
        console.log('v'+i,path);
        writeFileSync(join(dir,'v'+i+'.stl'),source.replace(call,'v'+i+'_$1('));
        run(resolve(path),['build','v'+i+'.stl','-O3','--cpu=avx2','--emit=obj','-o','v'+i+'.o']);
    }
    writeFileSync(join(dir,'driver.rs'),driver);
    const exe=join(dir,process.platform==='win32' ? 'driver.exe' : 'driver');
    writeFileSync(join(dir,'controls.rs'),rust);
    const flags=['--edition=2024','-Copt-level=3','-Coverflow-checks=off','-Ctarget-feature=+avx2'];
    run(rustc,[...flags,'--crate-type=lib','--emit=obj','controls.rs','-o','controls.o']);
    run(rustc,[...flags,'driver.rs','-Clink-arg=controls.o','-Clink-arg=v0.o','-Clink-arg=v1.o','-o',exe]);
    process.stdout.write(run(exe,[]));
} finally {
    rmSync(dir,{recursive:true,force:true});
}
