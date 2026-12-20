// Run after cargo build --release -p steel-cli.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkedLookup, materialize } from './agent-table.mjs';

const path = relative => fileURLToPath(new URL(relative, import.meta.url));
const example = path('../examples/agent.stl');
const file = path('../examples/agent.policy.json');
const policy = JSON.parse(readFileSync(file, 'utf8'));
const run = (...args) => spawnSync(process.execPath, [path('./run-agent.mjs'), ...args],
    { encoding: 'utf8', windowsHide: true, timeout: 20000 });

test('host compiles with no ambient permissions and materializes a complete byte domain', () => {
    const result = run(example, '--table', file);
    assert.equal(result.status, 0, result.stderr);
    const table = JSON.parse(result.stdout);
    const lookup = checkedLookup(policy, table);
    for (let i = 0; i < 256; i++) assert.equal(lookup(i), [7,21,42][i] ?? -1);
    for (const invalid of [-1,256,2.5,'1']) assert.throws(() => lookup(invalid), RangeError);
    table.values[255] = 42;
    assert.equal(lookup(255), -1);
    assert.throws(() => checkedLookup(policy, table), /rejected input 255/);
    assert.equal(run(example,'2').stdout.trim(), '42');
    assert.equal(run(example,'--max-stack-bytes=96','2').stdout.trim(), '42');
    const rejected=run(example,'--max-stack-bytes=95','2');
    assert.equal(rejected.status,1);
    assert.equal(rejected.stdout,'');
    assert.match(rejected.stderr,/E0505/);
});

test('a billion samples finish within the metered budget and use no shadow stack', () => {
    const n = 1_000_000_000;
    const source = path('../examples/periodic.stl');
    const result = run(source, '--max-stack-bytes=0', String(n));
    assert.equal(result.status,0,result.stderr);
    // Each block of 15 contains all pairs in {0,1,2} x {0,1,2,3,4}.
    let expected = Math.floor(n / 15) * 30;
    for (let i=0; i<n%15; i++) expected += (i%3)*(i%5);
    assert.equal(Number(result.stdout),expected);
    assert.equal(run(source, '-1').stdout.trim(), '0');
});

test('rejects gaps, ambiguous policies, excessive domains and incomplete tables', () => {
    const rule = {from:1,to:2,allow:[0]};
    for (const bad of [[],[rule,rule],[rule,{...rule,from:4,to:4}],[{...rule,to:4097}],
        [{...rule, extra:true}], [{...rule,allow:[]}], [{...rule,allow:[0.5]}]]) {
        assert.throws(() => materialize(bad, () => 0));
    }
    const table = materialize([rule], () => 0);
    table.values.pop();
    assert.throws(() => checkedLookup([rule], table));
});

test('prints no partial table on late contract failure, trap or authority request', () => {
    const dir = mkdtempSync(join(tmpdir(), 'steel-policy-'));
    try {
        const source = join(dir, 'case.stl');
        for (const [body, error] of [
            ['fn main(i:i32)->i32{if i<3 {7} else {if i==255 {42} else {-1}}}', /rejected input 255/],
            ['fn main(i:i32)->i32{let a=[7,21,42];a[i]}', /unreachable/],
            ['fn main(i:i32, io:FsWriteCap)->i32{wasi_write_byte(io,65)}', /E0501/],
        ]) {
            writeFileSync(source,body);
            const result=run(source,'--table',file);
            assert.equal(result.status,1,result.stderr);
            assert.equal(result.stdout,'');
            assert.match(result.stderr,error);
        }
    } finally {
        rmSync(dir,{recursive:true,force:true});
    }
});
