// Compare the two public paths through the very same Stage 1 Wasm instance.
// Include the host copy and UTF-8 validation in every iteration.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { cpus } from 'node:os';
import { performance } from 'node:perf_hooks';
import { compileLexer, createLexer, lexerSource } from './bootstrap.mjs';

const source = readFileSync(lexerSource);
const core = Buffer.concat(['ascii', 'bytes', 'utf8', 'num'].map(name =>
    readFileSync(new URL('../library/core/' + name + '.stl', import.meta.url))));
const lexer = createLexer(compileLexer());
const cases = [
    ['lexer', source],
    ['core', core],
    ['lexer x32', Buffer.concat(Array(32).fill(source))],
    ['unicode', Buffer.from('/* 🦀 /* nested */ */\u2003fn sum(x:i32)->i32{x+1}\n'.repeat(2048))],
];
const reverse = process.argv.includes('--reverse');
console.log(process.platform, process.arch, cpus()[0].model, process.version, 'Wasm -O3',
    reverse ? 'batch first' : 'stream first');
console.log('source            bytes   events   stream_us    batch_us   saved');
for (const [name, bytes] of cases) {
    const run = batch => {
        assert.equal(lexer.load(bytes), bytes.length);
        if (batch) {
            const { count, errors } = lexer.stats();
            assert.equal(errors, 0);
            return count;
        }
        let count = 0;
        for (const token of lexer.tokens()) {
            if (token.kind === 'Eof') break;
            assert.ok(!token.kind.startsWith('E0'));
            count++;
        }
        return count;
    };
    const events = run(0);
    assert.equal(run(1), events);
    const repetitions = Math.max(1, Math.ceil(262144 / bytes.length));
    const samples = [[], []];
    for (let pass = 0; pass < 18; pass++) {
        for (let j = 0; j < 2; j++) {
            const mode = (pass + j + Number(reverse)) % 2;
            const start = performance.now();
            let total = 0;
            for (let i = 0; i < repetitions; i++) total += run(mode);
            const elapsed = (performance.now() - start) * 1000 / repetitions;
            assert.equal(total, repetitions * events);
            if (pass >= 4) samples[mode].push(elapsed);
        }
    }
    const [stream, batch] = samples.map(list => {
        list.sort((a,b) => a-b);
        return (list[6] + list[7]) / 2;
    });
    console.log(name.padEnd(13), String(bytes.length).padStart(9), String(events).padStart(8),
        stream.toFixed(2).padStart(11), batch.toFixed(2).padStart(11),
        (100 * (1 - batch/stream)).toFixed(1) + '%');
}
