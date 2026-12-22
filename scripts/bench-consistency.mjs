// Recompute every three-round report from its raw rows. Use the win count
// instead of rounded percentages to distinguish strict wins from ties.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const logs = process.argv.slice(2).map(path => resolve(path));
assert(logs.length >= 2, 'Supply at least two saved AVX2 or generic benchmark logs');
assert.equal(new Set(logs).size, logs.length, 'Each run must be supplied once');
const report = fileURLToPath(new URL('./bench-report.mjs', import.meta.url));
const stats = new Map();
let environment;
const rawRuns = new Set();
for (const path of logs) {
    const raw = readFileSync(path,'utf8').replaceAll('\r','').trim();
    assert(!rawRuns.has(raw), 'Duplicate timings in ' + path);
    rawRuns.add(raw);
    const headers = raw.split('\n').filter(line => /^(avx2|generic) .* rustc /.test(line));
    assert.equal(headers.length, 6, 'Expected the six suite headers');
    environment ??= headers[0];
    assert(headers.every(line => line === environment), 'Different host, ISA or Rust version');
    const output = execFileSync(process.execPath, [report, path], { encoding:'utf8', windowsHide:true });
    const seen = new Set();
    for (const line of output.split(/\r?\n/)) {
        const match = /^\| (.+?) \| -?\d+\.\d+ \| ([0-3]) \|$/.exec(line);
        if (!match) continue;
        const [, name, count] = match;
        assert(!seen.has(name), 'Duplicate case ' + name);
        seen.add(name);
        if (!stats.has(name)) stats.set(name, []);
        stats.get(name).push(Number(count));
    }
    assert.equal(seen.size, 40, 'Expected 40 cases in each report');
}
assert.equal(stats.size, 40, 'Reports must cover the same cases');

const rounds = logs.length * 3;
let everyMedian = 0;
let everyRound = 0;
console.log('| Case | Runs with lower Steel median | Rounds with lower Steel time |');
console.log('| --- | ---: | ---: |');
for (const [name, counts] of stats) {
    const runsWon = counts.filter(count => count >= 2).length;
    const roundsWon = counts.reduce((a,b) => a+b, 0);
    everyMedian += Number(runsWon === logs.length);
    everyRound += Number(roundsWon === rounds);
    console.log(`| ${name} | ${runsWon}/${logs.length} | ${roundsWon}/${rounds} |`);
}
console.log(`\nSteel had a lower median in every run for ${everyMedian}/40 cases and a lower time in all ${rounds} rounds for ${everyRound}/40 cases.`);
