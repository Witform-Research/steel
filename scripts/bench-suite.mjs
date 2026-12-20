// Compare separate objects at the same C ABI. Run after cargo build -p steel-cli --release.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = mkdtempSync(join(tmpdir(), 'steel-suite-'));
const win = process.platform === 'win32';
const avx2 = process.argv.slice(2).includes('--avx2');
const cpu = avx2 ? 'avx2' : 'generic';
const stl = fileURLToPath(new URL('../target/release/stl' + (win ? '.exe' : ''), import.meta.url));
const run = (bin, args) => execFileSync(bin, args, {cwd:dir, encoding:'utf8', windowsHide:true});
const kernels = {
    cycle4: ['let a = [seed, seed+1, seed-1, seed+2];', 'total = total + a[i%4];'],
    mixed: ['let a = [3,seed,12]; let b = [seed,4,11,seed-1,2];', 'total = total - a[i%3]*b[i%5];'],
    feedback: ['let a = [seed, seed+1, seed-1, seed+2];', 'total = total*3 + a[i%4];'],
    branch: ['let a = [5,seed,11];', 'if total < seed { total = total + a[i%3]; } else { total = total - a[i%3]; }'],
};
const body = ([setup, update]) => `(seed:i32, n:usize)->i32 {
    ${setup}
    let mut i:usize=0;
    let mut total:i32=0;
    while i<n { ${update} i=i+1; }
    total
}`;
const small = readFileSync(new URL('../examples/small.stl',import.meta.url),'utf8');
const suite = prefix => small.replaceAll('fn ',prefix)+'\n'+Object.entries(kernels)
    .map(([name, parts])=>prefix+name+body(parts)).join('\n');
const driver = `
use std::{hint::black_box, time::Instant};
type Small = unsafe extern "C" fn(i32,i32)->i32;
unsafe extern "C" {
    ${['add','smaller','score'].flatMap(k=>['steel','rust'].map(p=>'fn '+p+'_'+k+'(x:i32,y:i32)->i32;')).join('\n')}
}
fn tiny(name:&str,ops:[Small;2]){
    for x in [i32::MIN,-131,-1,0,41,i32::MAX] {
        for y in [i32::MIN,-3,0,41,i32::MAX] {
            unsafe {assert_eq!(ops[0](x,y),ops[1](x,y),"{name} {x} {y}");}
        }
    }
    let mut samples=[[0.0;9];2];
    const CALLS:i32=2_000_000;
    for pass in 0..10 {
        for j in 0..2 {
            let index=(pass+j)%2;
            let f=black_box(ops[index]);
            let mut acc=0i32;
            let now=Instant::now();
            for i in 0..CALLS {
                acc=acc.wrapping_add(unsafe{f(black_box(i),black_box(CALLS-i))});
            }
            black_box(acc);
            if pass>0 {samples[index][pass-1]=now.elapsed().as_secs_f64()*1e9/CALLS as f64;}
        }
    }
    print!("{name:10}");
    for mut s in samples {s.sort_by(f64::total_cmp);print!(" {:12.3}",s[4]);}
    println!();
}
type Op = unsafe extern "C" fn(i32,usize)->i32;
unsafe extern "C" {
    ${Object.keys(kernels).flatMap(k=>['steel','rust'].map(p=>'fn '+p+'_'+k+'(seed:i32,n:usize)->i32;')).join('\n')}
}

// The controls give Rust the periodic identities explicitly.
extern "C" fn grouped4(seed:i32,n:usize)->i32 {
    let a=[seed,seed+1,seed-1,seed+2];
    let mut sum=0i32;
    for i in 0..n.min(4) {
        sum=sum.wrapping_add(a[i].wrapping_mul((1+(n-1-i)/4) as i32));
    }
    sum
}
extern "C" fn grouped15(seed:i32,n:usize)->i32 {
    let a=[3,seed,12];
    let b=[seed,4,11,seed-1,2];
    let mut sum=0i32;
    for i in 0..n.min(15) {
        let term=a[i%3]*b[i%5];
        sum=sum.wrapping_sub(term.wrapping_mul((1+(n-1-i)/15) as i32));
    }
    sum
}
extern "C" fn grouped_feedback(seed:i32,n:usize)->i32 {
    let a=[seed,seed+1,seed-1,seed+2];
    let mut x=0i32;
    for i in 0..n.min(4) { x=x*3+a[i]; }
    if n<4 {return x;}
    let (mut m,mut k,mut q)=(81i32,x,(n-4)/4);
    while q!=0 {
        if q%2!=0 {x=m*x+k;}
        k=m*k+k;
        m=m*m;
        q/=2;
    }
    for i in 0..n%4 {x=x*3+a[i];}
    x
}
// Mirror the native -O3 identities in Rust as an extra control. Keep the
// original grouped controls so the impact of each transformation is visible.
extern "C" fn prefix4(seed:i32,n:usize)->i32 {
    let a=[seed,seed+1,seed-1,seed+2];
    let (mut sum,mut prefix)=(0,0);
    for i in 0..4{
        sum+=a[i];
        if i<n%4 {prefix=sum;}
    }
    sum*((n/4) as i32)+prefix
}
extern "C" fn prefix15(seed:i32,n:usize)->i32 {
    let a=[3,seed,12];
    let b=[seed,4,11,seed-1,2];
    let (mut sum,mut prefix)=(0,0);
    for i in 0..15{
        sum-=a[i%3]*b[i%5];
        if i<n%15 {prefix=sum;}
    }
    sum*((n/15) as i32)+prefix
}
// Also give Rust the exact polynomial specialization used by Steel.
// The first series has the same linear coefficient at every residue.
extern "C" fn polynomial4(seed:i32,n:usize)->i32{
    seed*(n as i32)+2*((n/4) as i32)+i32::from(n%4==2)
}
const fn polynomial_rows()->[[i32;4];16] {
    let a=[(3,0),(0,1),(12,0)];
    let b=[(0,1),(4,0),(11,0),(-1,1),(2,0)];
    let mut rows=[[0;4];16];
    let mut i=0;
    while i<15 {
        let (c,x)=a[i%3];
        let (d,y)=b[i%5];
        let [p,q,r,_]=rows[i];
        rows[i+1]=[p-c*d,q-c*y-d*x,r-x*y,0];
        i+=1;
    }
    rows
}
static COEFFS:[[i32;4];16]=polynomial_rows();
extern "C" fn polynomial15(seed:i32,n:usize)->i32{
    let [a,b,c,_]=COEFFS[n%15];
    let [d,e,f,_]=COEFFS[15];
    let q=(n/15) as i32;
    ((c+q*f)*seed+(b+q*e))*seed+(a+q*d)
}
const fn coefficients()->[[(i32,i32);16];8] {
    let mut data=[[(0,0);16];8];
    let (mut m,mut b)=(81i32,1i32);
    let mut row=0;
    while row<8{
        let (mut x,mut y)=(1i32,0i32);
        let mut digit=0;
        while digit<16{
            data[row][digit]=(x,y);
            x=x.wrapping_mul(m);
            y=y.wrapping_mul(m).wrapping_add(b);
            digit+=1;
        }
        m=x;
        b=y;
        row+=1;
    }
    assert!(m==1 && b==0);
    data
}
static WINDOWS:[[(i32,i32);16];8]=coefficients();
extern "C" fn prefix_feedback(seed:i32,n:usize)->i32{
    let a=[seed,seed+1,seed-1,seed+2];
    let (mut sum,mut factor,mut prefix,mut scale)=(0,1,0,1);
    for i in 0..4{
        sum=3*sum+a[i];
        factor*=3;
        if i<n%4 {(scale,prefix)=(factor,sum);}
    }
    let mut q=n/4;
    let mut x=0;
    for row in &WINDOWS{
        if q==0 {break;}
        let (m,k)=row[q&15];
        x=m*x+k*sum;
        q>>=4;
    }
    scale*x+prefix
}
extern "C" fn polynomial_feedback(seed:i32,n:usize)->i32{
    static PREFIX:[[i32;4];4]=[[0,0,0,1],[0,1,0,3],[1,4,0,9],[2,13,0,27]];
    let [a,b,_,scale]=PREFIX[n%4];
    let sum=40*seed+8;
    let mut q=n/4;
    let mut x=0;
    for row in &WINDOWS{
        if q==0 {break;}
        let (m,k)=row[q&15];
        x=m*x+k*sum;
        q>>=4;
    }
    scale*x+(a+b*seed)
}
extern "C" fn unrolled_branch(seed:i32,n:usize)->i32{
    let a=[5,seed,11];
    let mut x=0;
    for _ in 0..n/3{
        for v in a {x=if x<seed{x+v}else{x-v};}
    }
    for i in 0..2 {
        if i<n%3 {x=if x<seed{x+a[i]}else{x-a[i]};}
    }
    x
}
fn time(op:Op,n:usize,reps:usize)->f64 {
    let op=black_box(op);
    let mut sum=0i32;
    let start=Instant::now();
    for k in 0..reps {
        sum=sum.wrapping_add(unsafe{op(black_box((k%31) as i32-15),black_box(n))});
    }
    let elapsed=start.elapsed();
    black_box(sum);
    elapsed.as_secs_f64()*1e9
}
fn compare(name:&str,ops:&[Op]){
    for n in (0..=512).chain([999,4095,4096,4097,65535,65536]) {
        for seed in [i32::MIN,-37,-1,0,2,193,i32::MAX] {
            let expected=unsafe{ops[1](seed,n)};
            for &op in ops { assert_eq!(unsafe{op(seed,n)},expected,"{name} seed={seed} n={n}"); }
        }
    }
    for n in [4,64,4096,65536] {
        let reps:Vec<_>=ops.iter().map(|&op|{
            let mut k=16;
            while k<4194304 && time(op,n,k)<5e6 {k*=2;}
            k
        }).collect();
        let mut samples=vec![Vec::new();ops.len()];
        for pass in 0..9 {
            for j in 0..ops.len(){
                let i=(j+pass)%ops.len();
                samples[i].push(time(ops[i],n,reps[i])/reps[i] as f64);
            }
        }
        let medians:Vec<_>=samples.iter_mut().map(|v|{v.sort_by(f64::total_cmp);v[4]}).collect();
        print!("{name:10} {n:6}");
        for (i,&value) in medians.iter().enumerate() {
            if name=="branch" && i==2 {print!(" {:>12}","-");}
            if i==ops.len()-1 && ops.len()<5 {print!(" {:>12}","-");}
            print!(" {value:12.2}");
        }
        println!();
    }
}
fn main(){
    println!("loop            n     steel_ns      rust_ns   grouped_ns    prefix_ns   matched_ns");
    compare("cycle4",&[steel_cycle4,rust_cycle4,grouped4,prefix4,polynomial4]);
    compare("mixed",&[steel_mixed,rust_mixed,grouped15,prefix15,polynomial15]);
    compare("feedback",&[steel_feedback,rust_feedback,grouped_feedback,prefix_feedback,polynomial_feedback]);
    compare("branch",&[steel_branch,rust_branch,unrolled_branch]);
    println!("small          steel_ns      rust_ns");
    tiny("add",[steel_add,rust_add]);
    tiny("smaller",[steel_smaller,rust_smaller]);
    tiny("score",[steel_score,rust_score]);
    #[cfg(target_pointer_width="64")]
    for n in [usize::MAX,usize::MAX-1,1usize<<60,(1usize<<32)+7]{
        for seed in [i32::MIN,0,31,i32::MAX]{
            unsafe{
                assert_eq!(steel_cycle4(seed,n),grouped4(seed,n));
                assert_eq!(steel_mixed(seed,n),grouped15(seed,n));
                assert_eq!(polynomial4(seed,n),grouped4(seed,n));
                assert_eq!(polynomial15(seed,n),grouped15(seed,n));
                assert_eq!(steel_feedback(seed,n),grouped_feedback(seed,n));
                assert_eq!(prefix_feedback(seed,n),grouped_feedback(seed,n));
                assert_eq!(polynomial_feedback(seed,n),grouped_feedback(seed,n));
            }
        }
    }
}
`;

try {
    const rustc = process.env.RUSTC || (() => {
        try {return run('rustup',['which','rustc']).trim();} catch {return 'rustc';}
    })();
    console.log(cpu, process.platform, process.arch, run(rustc,['--version']).trim());
    writeFileSync(join(dir,'suite.stl'),suite('fn steel_'));
    writeFileSync(join(dir,'suite.rs'),suite('#[unsafe(no_mangle)] pub extern "C" fn rust_'));
    writeFileSync(join(dir,'driver.rs'),driver);
    const opts = ['--edition=2024','-Copt-level=3','-Coverflow-checks=off',...(avx2 ? ['-Ctarget-feature=+avx2'] : [])];
    run(stl,['build','suite.stl','-O3','--cpu='+cpu,'--emit=obj','-o','steel.o']);
    run(rustc,[...opts,'--crate-type=lib','--emit=obj','suite.rs','-o','rust.o']);
    const exe=join(dir,win?'suite.exe':'suite');
    run(rustc,[...opts,'driver.rs','-Clink-arg=steel.o','-Clink-arg=rust.o','-o',exe]);
    console.log(run(exe,[]).trim());
} finally {
    rmSync(dir,{recursive:true, force:true});
}
