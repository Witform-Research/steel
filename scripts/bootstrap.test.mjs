import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { compileLexer, createLexer, lexerSource, limit } from './bootstrap.mjs';

const wasm = compileLexer();
const lexer = createLexer(wasm);
const cli = fileURLToPath(new URL('./bootstrap.mjs', import.meta.url));

test('reproducible lexer module with no imports or requested permissions', () => {
    assert.deepEqual(compileLexer(), wasm);
    const mod = new WebAssembly.Module(wasm);
    assert.deepEqual(WebAssembly.Module.imports(mod), []);
    const sections = WebAssembly.Module.customSections(mod, 'steel.manifest');
    assert.equal(sections.length, 1);
    const manifest = JSON.parse(Buffer.from(sections[0]));
    assert.deepEqual(manifest.capabilities, []);
    assert.ok(Number.isInteger(manifest.max_stack_bytes) && manifest.max_stack_bytes <= limit);
});

test('batch and streamed event counts agree, including errors and EOF', () => {
    const slow = createLexer(compileLexer(undefined, '-O0'));
    for (const data of [
        readFileSync(lexerSource), Buffer.alloc(0), Buffer.from(' // end'),
        Buffer.from('a\u0085b\u3000c // 👋\n /* x /*y*/ */ if |💬 /*'),
        Buffer.from('/*'.repeat(4096) + '*/'.repeat(4096)),
        Buffer.from('"\\q" "unfinished\nnext "string"'),
        Buffer.alloc(limit, 97),
    ]) {
        let expected;
        for (const impl of [lexer, slow]) {
            assert.equal(impl.load(data), data.length);
            const tokens = Array.from(impl.tokens());
            assert.deepEqual(tokens.at(-1), { kind: 'Eof', start: data.length, end: data.length });
            const errors = tokens.filter(t => t.kind.startsWith('E0')).length;
            assert.deepEqual(impl.stats(), { count: tokens.length - 1, errors });
            if (expected) assert.deepEqual(tokens, expected);
            expected = tokens;
        }
    }
});

test('UTF-8 validation rejects overlong, surrogate, out-of-range and truncated input', () => {
    for (const bytes of [
        [128], [192, 128], [193, 191], [194], [223, 65], [224, 159, 191],
        [237, 160, 128], [239, 191], [240, 143, 191, 191], [240, 144, 128],
        [244, 144, 128, 128], [245, 128, 128, 128], [255],
    ]) {
        assert.equal(lexer.load(Buffer.from([47, 47, ...bytes])), 2);
        assert.throws(() => lexer.stats(), /valid source/);
        assert.throws(() => lexer.tokens().next(), /valid source/);
    }
    const valid = Buffer.from('\u007f\u0080\u07ff\u0800\ud7ff\ue000\uffff\u{10000}\u{10ffff}');
    assert.equal(lexer.load(valid), valid.length);
    assert.deepEqual(Array.from(lexer.tokens(), t => t.end), [1,3,5,8,11,14,17,21,25,25]);
});

test('byte classification covers all scalar boundaries and all 2-byte prefixes', () => {
    const decoder = new TextDecoder('utf-8', { fatal: true });
    const bytes = Buffer.alloc(2);
    for (let x = 0; x <= 65535; x++) {
        bytes.writeUInt16BE(x);
        let accepted = true;
        try { decoder.decode(bytes); } catch { accepted = false; }
        assert.equal(lexer.load(bytes) === 2, accepted, String(x));
    }
});

test('loading invalidates cursors and the CLI reports malformed and oversized files', () => {
    lexer.load(Buffer.from('hello world'));
    const stream = lexer.tokens();
    assert.equal(stream.next().value.kind, 'Identifier');
    lexer.load(Buffer.alloc(0));
    assert.throws(() => stream.next(), /changed/);
    assert.throws(() => lexer.load(Buffer.alloc(limit + 1)), /1 MiB/);
    const dir = mkdtempSync(join(tmpdir(), 'steel-bootstrap-test-'));
    try {
        const path = join(dir, 'sample.stl');
        const run = () => spawnSync(process.execPath, [cli, 'check', path], { encoding: 'utf8', windowsHide: true });
        writeFileSync(path, Buffer.from([97, 255]));
        const invalid = run();
        assert.equal(invalid.status, 1);
        assert.deepEqual(JSON.parse(invalid.stdout), { file: path, kind: 'InvalidUtf8', start: 1, end: 2 });
        writeFileSync(path, 'fn @ /*');
        const lexical = run();
        assert.equal(lexical.status, 1);
        const rows = lexical.stdout.trim().split('\n').map(s => JSON.parse(s));
        assert.deepEqual(rows.map(r => r.kind), ['E0001', 'E0002', undefined]);
        assert.equal(rows[2].errors, 2);
        writeFileSync(path, Buffer.alloc(limit + 1));
        const large = run();
        assert.equal(large.status, 2);
        assert.match(large.stderr, /1 MiB/);
        writeFileSync(path, 'fn main() {}');
        const ok = JSON.parse(execFileSync(process.execPath, [cli, 'check', path], { windowsHide: true }));
        assert.equal(ok.errors, 0);
        assert.equal(ok.count, 6);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});
