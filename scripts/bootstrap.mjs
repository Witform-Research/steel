// Host adapter for the first Stage 1 component. Only the checked-in
// lexer is compiled. Files named on the command line are data.
import { execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { closeSync, fstatSync, mkdtempSync, openSync, readFileSync, readSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
export const lexerSource = join(root, 'bootstrap/steel/lexer.stl');
export const compiler = join(root, 'target/release', process.platform === 'win32' ? 'stl.exe' : 'stl');
export const limit = 1024 * 1024;
const kinds = [
    'Identifier', 'Integer', 'Fn', 'Let', 'Mut', 'Return', 'True', 'False', 'If', 'Struct',
    'Enum', 'Match', 'Else', 'While', 'Loop', 'Break', 'Continue', 'Unsafe',
    'LParen', 'RParen', 'LBrace', 'RBrace', 'LBracket', 'RBracket', 'Comma', 'Colon',
    'Semicolon', 'Arrow', 'FatArrow', 'ColonColon', 'DotDot', 'Plus', 'Minus', 'Star',
    'Slash', 'Percent', 'Bang', 'Equal', 'EqualEqual', 'BangEqual', 'Less', 'LessEqual',
    'Greater', 'GreaterEqual', 'AndAnd', 'OrOr', 'Ampersand', 'Dot', 'Text', 'Eof',
    'E0001', 'E0002', 'E0003', 'E0004', 'InvalidUtf8',
];

export function compileLexer(stl = compiler, level = '-O3') {
    const dir = mkdtempSync(join(tmpdir(), 'steel-lexer-'));
    try {
        const wasm = join(dir, 'lexer.wasm');
        execFileSync(resolve(stl), ['build', lexerSource, '--target=wasm32-wasip1', level, '-o', wasm],
            { windowsHide: true, stdio: ['ignore', 'ignore', 'inherit'] });
        return readFileSync(wasm);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

export function readSource(path) {
    const fd = openSync(path, 'r');
    try {
        const info = fstatSync(fd);
        if (!info.isFile() || info.size > limit) throw Error('Expected a regular file of at most 1 MiB');
        const data = Buffer.alloc(info.size);
        let read = 0;
        while (read < data.length) {
            const n = readSync(fd, data, read, data.length - read);
            if (!n) throw Error('Input file changed during read');
            read += n;
        }
        if (fstatSync(fd).size !== read) throw Error('Input file changed during read');
        return data;
    } finally {
        closeSync(fd);
    }
}

export function createLexer(bytes) {
    const mod = new WebAssembly.Module(bytes);
    if (WebAssembly.Module.imports(mod).length) throw Error('The bootstrap lexer must be import-free');
    const { memory, lex_valid_prefix, lex_next, lex_stats } = new WebAssembly.Instance(mod).exports;
    // Extend above the entire shadow stack. [slice:8][Token:12][input].
    // wasm32 passes the aggregate result address before the two arguments.
    const base = memory.grow(Math.ceil((limit + 20) / 65536)) * 65536;
    const header = new DataView(memory.buffer, base, 20);
    const input = new Uint8Array(memory.buffer, base + 20, limit);
    let length = 0;
    let valid = false;
    let generation = 0;
    return {
        // One active source per instance. A malformed byte stream is
        // rejected before lexing, including inside skipped comments.
        load(data) {
            generation++;
            valid = false;
            if (!(data instanceof Uint8Array) || data.length > limit) throw Error('Expected at most 1 MiB of bytes');
            length = data.length;
            input.set(data);
            header.setUint32(0, base + 20, true);
            header.setUint32(4, length, true);
            const end = lex_valid_prefix(base) >>> 0;
            if (end > length) throw Error('Invalid UTF-8 validation offset');
            valid = end === length;
            return end;
        },
        stats() {
            if (!valid) throw Error('Load a valid source first');
            lex_stats(base + 8, base);
            const count = header.getUint32(8, true);
            const errors = header.getUint32(12, true);
            if (count > length || errors > count) throw Error('Impossible token count');
            return { count, errors };
        },
        *tokens() {
            if (!valid) throw Error('Load a valid source first');
            const current = generation;
            let at = 0;
            while (true) {
                if (current !== generation) throw Error('Source changed while iterating');
                lex_next(base + 8, base, at);
                const kind = kinds[header.getUint8(8)];
                const start = header.getUint32(12, true);
                const end = header.getUint32(16, true);
                const eof = kind === 'Eof';
                if (!kind || start < at || end > length ||
                    (eof ? start !== length || end !== length : end <= start)) {
                    throw Error('Invalid token span or tag from Steel');
                }
                yield { kind, start, end };
                if (eof) return;
                at = end;
            }
        },
    };
}

async function main(args) {
    const mode = args.shift() ?? 'check';
    let stl = compiler;
    if (args[0] === '--stl') {
        args.shift();
        stl = args.shift();
    }
    if (!stl || !['check', 'lex'].includes(mode)) {
        throw Error('Usage: node scripts/bootstrap.mjs [check|lex] [--stl path] [file.stl ...]');
    }
    const lexer = createLexer(compileLexer(stl));
    const write = async record => {
        if (!process.stdout.write(JSON.stringify(record) + '\n')) await once(process.stdout, 'drain');
    };
    for (const file of args.length ? args : [lexerSource]) {
        const data = readSource(file);
        const offset = lexer.load(data);
        if (offset !== data.length) {
            await write({ file, kind: 'InvalidUtf8', start: offset, end: offset + 1 });
            process.exitCode = 1;
            continue;
        }
        // Valid files need one Wasm call for the whole token stream.
        // Replay only on an error to recover individual diagnostic spans.
        if (mode === 'check') {
            const stats = lexer.stats();
            if (!stats.errors) {
                await write({ file, bytes: data.length, ...stats });
                continue;
            }
        }
        let count = 0;
        let errors = 0;
        for (const token of lexer.tokens()) {
            if (token.kind !== 'Eof') count++;
            const error = token.kind.startsWith('E0');
            if (error) errors++;
            if (mode === 'lex' || error) await write({ file, ...token });
        }
        if (errors) process.exitCode = 1;
        if (mode === 'check') await write({ file, bytes: data.length, count, errors });
    }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    main(process.argv.slice(2)).catch(error => {
        console.error(error.message);
        process.exitCode = 2;
    });
}
