// Run with one or more paths to stl binaries built in the same Cargo profile.
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { execFileSync } from 'node:child_process';

const binaries = process.argv.slice(2);
if (!binaries.length) throw Error("Pass the path to at least one stl executable");
const tmp = mkdtempSync(join(tmpdir(), "steel-check-"));
try {
    const file = join(tmp, 'dispatch.stl');
    for (const arms of [32, 256, 512]) {
        const cases = Array.from({length: arms}, (_, i) => i + ' => ' + (i + 1)).join(', ');
        writeFileSync(file, 'fn dispatch(n: i32) -> i32 {match n {' + cases + ', _ => 0}}');
        const times = binaries.map(() => []);
        for (let i = 0; i <= 5; i++) {
            for (let k = 0; k < binaries.length; k++) {
                const index = (i+k) % binaries.length;
                const start = performance.now();
                execFileSync(binaries[index], ["check", file], {windowsHide:true});
                if (i) times[index].push(performance.now() - start);
            }
        }
        for (const [i, samples] of times.entries()) {
            samples.sort((a,b) => a-b);
            console.log(JSON.stringify({arms, compiler:binaries[i], median_ms:samples[2], samples}));
        }
    }
} finally {
    rmSync(tmp, {recursive:true, force:true});
}
