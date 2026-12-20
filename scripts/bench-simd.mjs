// Native slice ABI. Use cargo build --release -p steel-cli before running.
import {execFileSync} from 'node:child_process';
import {mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';

const path = s => fileURLToPath(new URL(s,import.meta.url));
const avx2 = process.argv.slice(2).includes('--avx2');
const cpu = avx2 ? 'avx2' : 'generic';
const stl = path('../target/release/stl'+(process.platform==='win32'?'.exe':''));
const dir = mkdtempSync(join(tmpdir(),'steel-simd-'));
const run = (bin,args)=>execFileSync(bin,args,{cwd:dir,windowsHide:true,encoding:'utf8'});
const source = readFileSync(path('../examples/simd.stl'),'utf8');
const rust = `
#[repr(C)]
pub struct View {
    ptr:*const i32,
    len:usize,
}
impl View {
    // This harness constructs every descriptor from a live Rust slice.
    #[cfg(driver)]
    fn new(s:&[i32])->Self {Self{ptr:s.as_ptr(),len:s.len()}}
    #[cfg(not(driver))]
    fn slice(&self)->&[i32] { unsafe { std::slice::from_raw_parts(self.ptr,self.len) } }
}
`;
const implementations = `
#[unsafe(no_mangle)]
pub extern "C" fn rust_sum(a:&View)->i32 {
    a.slice().iter().copied().sum()
}
#[unsafe(no_mangle)]
pub extern "C" fn rust_positive(a:&View)->i32 {
    a.slice().iter().map(|&x|x.max(0)).sum()
}
#[unsafe(no_mangle)]
pub extern "C" fn rust_dot(a:&View,b:&View)->i32 {
    let a=a.slice();
    let b=&b.slice()[..a.len()];
    a.iter().zip(b).map(|(x,y)|x*y).sum()
}
`;
const driver = `
use std::{time::Instant,hint::black_box};
unsafe extern "C" {
    ${['steel','scalar','rust'].map(p=>'fn '+p+'_sum(a:&View)->i32; fn '+p+'_positive(a:&View)->i32; fn '+p+'_dot(a:&View,b:&View)->i32;').join('\n')}
}
type Unary=unsafe extern "C" fn(&View)->i32;
type Binary=unsafe extern "C" fn(&View,&View)->i32;
#[derive(Clone,Copy)]
enum Kernel { One(Unary), Two(Binary) }
impl Kernel {
    fn call(self,a:&View,b:&View)->i32 {
        // All pointers come from View::new. b is always at least as long as a.
        unsafe {match self {Self::One(f)=>f(a),Self::Two(f)=>f(a,b)}}
    }
    fn measure(self,a:&View,b:&View,count:usize)->f64 {
        let f=black_box(self);
        let mut checksum=0_i32;
        let now=Instant::now();
        for _ in 0..count {
            checksum=checksum.wrapping_add(f.call(black_box(a),black_box(b)));
        }
        black_box(checksum);
        now.elapsed().as_secs_f64()*1e9
    }
}
fn main(){
    use Kernel::*;
    let kernels=[
        ("sum",[One(scalar_sum),One(steel_sum),One(rust_sum)]),
        ("dot",[Two(scalar_dot),Two(steel_dot),Two(rust_dot)]),
        ("positive",[One(scalar_positive),One(steel_positive),One(rust_positive)]),
    ];
    let data:Vec<i32>=(0..65560_i32).map(|i|match i%9{
        0=>i32::MAX,1=>i32::MIN,2=>0,_=>i.wrapping_mul(38901731).wrapping_sub(731561)}).collect();
    let aligned=data.as_ptr().align_offset(32);
    println!("kernel       length       Steel-O2       Steel-O3        Rust-O3   ns/call");
    for (name,ops) in kernels {
        for offset in 0..8 {
            for n in (0..=320).chain([1023,4096,65535,65536]){
                let xs=&data[offset..offset+n];
                let ys=&data[7-offset..7-offset+n+1];
                let a=View::new(xs);
                let b=View::new(ys);
                let expected=xs.iter().enumerate().fold(0_i32,|x,(i,&v)|x.wrapping_add(match name{
                    "sum"=>v, "dot"=>v.wrapping_mul(ys[i]), _=>v.max(0)
                }));
                for k in ops {assert_eq!(k.call(&a,&b),expected,"{name} n={n} offset={offset}");}
            }
        }
        // Keep the original offsets and also time two explicitly aligned inputs.
        for (n,i,j) in [3,16,127,4096,65536].map(|n|(n,1,2)).into_iter()
            .chain([(4096,aligned,aligned+8),(65536,aligned,aligned+8)]) {
            let a=View::new(&data[i..i+n]);
            let b=View::new(&data[j..j+n]);
            let count=ops.map(|op|{
                let mut c=16;
                while c<4194304 && op.measure(&a,&b,c)<5e6 {c*=2;}
                c
            });
            let mut samples=[[0f64;9];3];
            for pass in 0..9{
                for j in 0..3{
                    let i=(pass+j)%3;
                    samples[i][pass]=ops[i].measure(&a,&b,count[i])/count[i] as f64;
                }
            }
            print!("{name:10} {n:8}");
            for mut v in samples {v.sort_by(f64::total_cmp);print!(" {:14.2}",v[4]);}
            if j==aligned+8 {print!("   aligned");}
            println!();
        }
    }
}
`;
try {
    const rustc=process.env.RUSTC || (()=>{try{return run('rustup',['which','rustc']).trim();}catch{return 'rustc';}})();
    console.log(cpu, process.platform,process.arch,run(rustc,['--version']).trim());
    for (const [name,level] of [['scalar','-O2'],['steel','-O3']]){
        writeFileSync(join(dir,name+'.stl'),source.replaceAll('fn ','fn '+name+'_'));
        run(stl,['build',name+'.stl',level,'--cpu='+cpu,'--emit=obj','-o',name+'.o']);
    }
    const flags=['--edition=2024','-Copt-level=3','-Coverflow-checks=off',...(avx2 ? ['-Ctarget-feature=+avx2'] : [])];
    writeFileSync(join(dir,'rust.rs'),rust+implementations);
    run(rustc,[...flags,'rust.rs','--crate-type=lib','--emit=obj','-o','rust.o']);
    writeFileSync(join(dir,'driver.rs'),rust+driver);
    const exe=join(dir,process.platform==='win32'?'bench.exe':'bench');
    run(rustc,[...flags,'--cfg','driver','driver.rs','-Clink-arg=rust.o','-Clink-arg=steel.o','-Clink-arg=scalar.o','-o',exe]);
    console.log(run(exe,[]).trim());
} finally {
    rmSync(dir,{recursive:true,force:true});
}
