// Compare complete call chains with pre-fused Rust formulas at one ABI.
// Usage: node scripts/bench-streams.mjs [path/to/previous/stl path/to/current/stl]
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const exe = process.platform === 'win32' ? '.exe' : '';
const repo = file => fileURLToPath(new URL('../' + file, import.meta.url));
const source = readFileSync(repo('examples/streams.stl'), 'utf8');
const inputs = process.argv.slice(2);
const bins = inputs.length ? inputs.map(p => resolve(p)) : [repo('target/release/stl' + exe)];
const labels = bins.map((_, i) => 'v' + i);
const all = [...labels, 'rust'];
const names = [...source.matchAll(/\bfn (\w+)\(/g)].map(m => m[1]);
const calls = new RegExp('\\b(' + names.join('|') + ')\\(', 'g');
const abi = '#[repr(C)] pub struct View(*const i32,usize);';
const workload = {
    pipeline: '13 + a.iter().zip(b).map(|(&x,&y)|x*(x+y+y)).sum::<i32>()',
    stages: '13 + a.iter().zip(b).map(|(&x,&y)|x*(x+y+y)).sum::<i32>()',
    features: '8 + a.iter().zip(b).map(|(&x,&y)|x*(x+y)).sum::<i32>()',
    weighted: '1 + 5*a.iter().zip(b).map(|(&x,&y)|x*y).sum::<i32>()',
    envelope: 'a.iter().zip(b).map(|(&x,&y)|x+y).sum::<i32>()',
    cancelled: '-24'
};
const rust = abi + Object.entries(workload).map(([name, expr]) => `
#[unsafe(no_mangle)] pub extern "C" fn rust_${name}(a:&View,b:&View)->i32 {
    assert!(b.1>=a.1);
    // The driver borrows immutable slices for the duration of the call.
    let (a,b)=unsafe{(std::slice::from_raw_parts(a.0,a.1),std::slice::from_raw_parts(b.0,a.1))};
    ${name === 'cancelled' ? 'let _ = (a,b);' : ''}
    ${expr}
}
`).join('');
const driver = abi + `
use std::{hint::black_box, time::Instant};
const N:usize=${all.length};
type Kernel=unsafe extern "C" fn(&View,&View)->i32;
unsafe extern "C" {
    ${Object.keys(workload).flatMap(k => all.map(p => 'fn '+p+'_'+k+'(a:&View,b:&View)->i32;')).join('\n    ')}
}
fn main(){
    let xs:Vec<_>=(0i32..65536).map(|i|i.wrapping_mul(1640531513)).collect();
    let ys:Vec<_>=xs.iter().copied().rev().collect();
    println!("{:24}${all.map(s=>s.padStart(12)).join('')}","ns/call");
    let cases:[(&str,[Kernel;N]);${Object.keys(workload).length}]=[
        ${Object.keys(workload).map(k=>'("'+k+'",['+all.map(p=>p+'_'+k).join(',')+']),').join('\n        ')}
    ];
    for (name,ops) in cases{
        for n in [31usize,4096,65536]{
            let a=View(xs.as_ptr(),n);
            let b=View(ys.as_ptr(),n);
            let expected=unsafe{ops[N-1](&a,&b)};
            for f in ops {assert_eq!(unsafe{f(&a,&b)},expected,"{name} {n}");}
            let mut samples=[const{Vec::new()};N];
            // Calibrate each implementation to at least 1 ms. After
            // cancellation the cost can be independent of the length.
            let mut counts=[0usize;N];
            for k in 0..N {
                let op=black_box(ops[k]);
                let mut count=(1048576/n).max(32);
                loop {
                    let start=Instant::now();
                    for _ in 0..count {
                        black_box(unsafe{op(black_box(&a),black_box(&b))});
                    }
                    if start.elapsed().as_micros()>=1000 || count>=4194304 {break;}
                    count*=2;
                }
                counts[k]=count;
            }
            for pass in 0..(4*N){
                for j in 0..N{
                    let k=(pass+j)%N;
                    let op=black_box(ops[k]);
                    let count=counts[k];
                    let mut s=0i32;
                    let start=Instant::now();
                    for _ in 0..count {
                        s=s.wrapping_add(unsafe{op(black_box(&a),black_box(&b))});
                    }
                    black_box(s);
                    let elapsed=start.elapsed().as_secs_f64()*1e9/count as f64;
                    assert_eq!(s,expected.wrapping_mul(count as i32));
                    if pass>=N {samples[k].push(elapsed);}
                }
            }
            print!("{:24}",format!("{name} {n}"));
            for mut times in samples{
                times.sort_by(f64::total_cmp);
                let mid=times.len()/2;
                print!("{:12.3}",(times[mid]+times[(times.len()-1)/2])*0.5);
            }
            println!();
        }
    }
}
`;
const dir = mkdtempSync(join(tmpdir(), 'steel-streams-'));
const run = (bin, args) => execFileSync(bin, args, {cwd:dir, windowsHide:true, encoding:'utf8'});
try {
    const rustc = process.env.RUSTC || 'rustc';
    const flags = ['--edition=2024','-Copt-level=3','-Coverflow-checks=off','-Ctarget-feature=+avx2'];
    console.log(process.platform, process.arch, 'avx2', run(rustc,['--version']).trim());
    for (const [i, bin] of bins.entries()) {
        const p = labels[i];
        console.log(p, inputs[i] || 'target/release/stl');
        writeFileSync(join(dir,p+'.stl'), source.replace(calls,p+'_$1('));
        run(bin,['build',p+'.stl','-O3','--cpu=avx2','--emit=obj','-o',p+'.o']);
    }
    writeFileSync(join(dir,'rust.rs'),rust);
    writeFileSync(join(dir,'driver.rs'),driver);
    run(rustc,[...flags,'--crate-type=lib','--emit=obj','rust.rs','-o','rust.o']);
    const host=join(dir,'driver'+exe);
    run(rustc,[...flags,'driver.rs',...all.map(p=>'-Clink-arg='+p+'.o'),'-o',host]);
    process.stdout.write(run(host,[]));
} finally {
    rmSync(dir,{recursive:true,force:true});
}
