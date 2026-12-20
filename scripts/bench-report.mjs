// Repeat both suites with the same feature set, or summarize a saved run.
// Rust's matched column is always the denominator for periodic kernels.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const mode = process.argv[2];
const rounds = 3;
const scores = new Map();
const run = mode === '--avx2' || mode === '--generic';
if (!run && !mode) throw new Error('Expected --avx2, --generic or a saved benchmark log');

function collect(raw) {
    for (const line of raw.trim().split(/\r?\n/)) {
        const fields = line.trim().split(/\s+/);
        const kernel = fields[0];
        const vector = ['sum','positive','dot'].includes(kernel);
        const small = ['score','smaller','add'].includes(kernel);
        if (!vector && !small && !['branch','cycle4','mixed','feedback'].includes(kernel)) continue;
        const aligned = fields.at(-1) === 'aligned';
        const name = [kernel,small ? '' : fields[1],aligned ? 'aligned' : ''].join(' ').trim();
        const steel = Number(fields[vector ? 3 : small ? 1 : 2]);
        const rust = Number(vector ? fields[4] : fields.at(-1));
        assert(steel > 0 && rust > 0, 'Invalid timing in ' + line);
        if (!scores.has(name)) scores.set(name,[]);
        scores.get(name).push(100 * (1 - steel / rust));
    }
}

if (run) {
    const options = mode === '--avx2' ? [mode] : [];
    for (let round = 1; round <= rounds; round++) {
        for (const suite of ['simd','suite']) {
            const path = fileURLToPath(new URL('./bench-' + suite + '.mjs',import.meta.url));
            const raw = execFileSync(process.execPath,[path,...options],{ encoding:'utf8', windowsHide:true });
            console.log('Round',round,suite);
            process.stdout.write(raw);
            collect(raw);
        }
    }
} else {
    collect(readFileSync(mode,'utf8'));
}

assert.equal(scores.size,40,'Expected the complete 40-case benchmark matrix');
let wins = 0, consistent = 0, losses = 0;
console.log('\n| Case | Time saved by Steel (%) | Rounds with lower time |');
console.log('| --- | ---: | ---: |');
for (const [name,values] of scores) {
    assert.equal(values.length,rounds,'Incomplete data for ' + name);
    const median = values.sort((a,b)=>a-b)[1];
    const count = values.filter(n=>n>0).length;
    wins += Number(median > 0);
    consistent += Number(count === rounds);
    losses += Number(median < 0);
    console.log('|',name,'|',median.toFixed(1),'|',count,'|');
}
console.log(`\nSteel lower in ${wins}/${scores.size} median comparisons, ${consistent} in all rounds. Rust lower in ${losses} median comparisons.`);
