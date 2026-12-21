// Separate from the original 40 cases. Compile both versions of the same
// Steel helpers and link the two objects into a single Rust driver.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const avx2 = process.argv.includes('--avx2');
const previous = process.argv.find(s => s.startsWith('--previous='))?.slice(11);
const cpu = avx2 ? 'avx2' : 'generic';
const win = process.platform === 'win32';
const stl = fileURLToPath(new URL('../target/release/stl' + (win ? '.exe' : ''),import.meta.url));
const src = readFileSync(new URL('../examples/kernels.stl',import.meta.url),'utf8');
const tmp = mkdtempSync(join(tmpdir(),'steel-inline-'));
const run = (bin,args) => execFileSync(bin,args,{cwd:tmp,windowsHide:true,encoding:'utf8'});
const variants = ['base','steel'];
const driver = `
use std::{time::Instant,hint::black_box};
#[repr(C)]
struct View(*const i32,usize);
impl View { fn new(s:&[i32])->Self{ Self(s.as_ptr(),s.len()) } }
unsafe extern "C" {
    ${variants.map(prefix=>`fn ${prefix}_distance(a:&View,b:&View)->i32;
    fn ${prefix}_deviations(a:&View,center:i32)->i32;
    fn ${prefix}_weighted(a:&View,b:&View,gain:i32)->i32;`).join('\n')}
}
#[derive(Clone,Copy)]
enum Kernel{
    Distance(unsafe extern "C" fn(&View,&View)->i32),
    Deviations(unsafe extern "C" fn(&View,i32)->i32),
    Weighted(unsafe extern "C" fn(&View,&View,i32)->i32),
}
impl Kernel{
    fn call(self,a:&View,b:&View,k:i32)->i32{
        // Both descriptors come from live slices of the same length.
        unsafe{match self{
            Self::Distance(f)=>f(a,b),
            Self::Deviations(f)=>f(a,k),
            Self::Weighted(f)=>f(a,b,k),
        }}
    }
    fn time(self,a:&View,b:&View,reps:usize)->f64{
        let f=black_box(self);
        let mut sum=0i32;
        let start=Instant::now();
        for i in 0..reps{
            sum=sum.wrapping_add(f.call(black_box(a),black_box(b),black_box(i as i32-37)));
        }
        black_box(sum);
        start.elapsed().as_secs_f64()*1e9
    }
}
fn main(){
    use Kernel::*;
    let a:Vec<i32>=(0..4_194_320i32).map(|x|match x%11{
        0=>i32::MIN,1=>i32::MAX,2=>0,_=>x.wrapping_mul(34563821)}).collect();
    let b:Vec<i32>=a.iter().rev().copied().collect();
    println!("kernel         length       baseline       Steel-O3     ns/call");
    for (name,ops) in [
        ("distance",[Distance(base_distance),Distance(steel_distance)]),
        ("deviations",[Deviations(base_deviations),Deviations(steel_deviations)]),
        ("weighted",[Weighted(base_weighted),Weighted(steel_weighted)]),
    ]{
        for offset in 0..8{
            for n in (0..=320).chain([1023,4096,65536]){
                let x=&a[offset..offset+n];
                let y=&b[7-offset..7-offset+n];
                for k in [i32::MIN,-37,0,1,i32::MAX]{
                    let expected=x.iter().zip(y).fold(if name=="weighted"{k}else{0i32},|acc,(&u,&v)|{
                        match name{
                            "distance"=>acc.wrapping_add(u.wrapping_sub(v).wrapping_pow(2)),
                            "deviations"=>acc.wrapping_add(if u>=k{u.wrapping_sub(k)}else{k.wrapping_sub(u)}),
                            _=>acc.wrapping_sub(u.wrapping_mul(k).wrapping_add(v)),
                        }
                    });
                    for op in ops{assert_eq!(op.call(&View::new(x),&View::new(y),k),expected,"{name} n={n} offset={offset} k={k}");}
                }
            }
        }
        for n in [17,4096,65536,4194304]{
            let x=View::new(&a[1..1+n]);
            let y=View::new(&b[2..2+n]);
            let reps=ops.map(|f|{
                let mut c=1;
                while c<4194304 && f.time(&x,&y,c)<5e6{c*=2;}
                c
            });
            let mut samples=[[0f64;9];2];
            for pass in 0..9{
                for j in 0..2{
                    let i=(pass+j)%2;
                    samples[i][pass]=ops[i].time(&x,&y,reps[i])/reps[i] as f64;
                }
            }
            print!("{name:12} {n:8}");
            for mut s in samples{s.sort_by(f64::total_cmp);print!(" {:14.2}",s[4]);}
            println!();
        }
    }
}
`;
try {
    const rustc = process.env.RUSTC || (()=>{try{return run('rustup',['which','rustc']).trim();}catch{return 'rustc';}})();
    console.log(cpu, process.platform, process.arch, previous ? 'previous -O3' : 'current -O2', run(rustc,['--version']).trim());
    const names = [...src.matchAll(/\bfn\s+(\w+)/g)].map(m=>m[1]);
    const functions = new RegExp('\\b(' + names.join('|') + ')\\b','g');
    for (const variant of variants){
        const old=variant==='base';
        writeFileSync(join(tmp,variant+'.stl'),src.replace(functions,variant+'_$1'));
        run(old && previous ? resolve(previous) : stl,['build',variant+'.stl',old && !previous?'-O2':'-O3',
            '--cpu='+cpu,'--emit=obj','-o',variant+'.o']);
    }
    writeFileSync(join(tmp,'driver.rs'),driver);
    const exe=join(tmp,win?'bench.exe':'bench');
    run(rustc,['--edition=2024','-Copt-level=3','driver.rs','-Clink-arg=base.o','-Clink-arg=steel.o','-o',exe]);
    console.log(run(exe,[]).trim());
} finally {
    rmSync(tmp,{recursive:true,force:true});
}
