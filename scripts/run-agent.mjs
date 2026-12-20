// The host owns this script, compiler, input path and arguments. Only the
// Steel text is guest input. Never instantiate a caller-supplied Wasm file.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { isMainThread, Worker, parentPort, workerData } from 'node:worker_threads';

import { materialize } from './agent-table.mjs';

function execute({ bytes, args, policy }) {
    const module = new WebAssembly.Module(bytes);
    const exports = WebAssembly.Module.exports(module);
    if (WebAssembly.Module.imports(module).length !== 0 ||
        exports.length !== 1 || exports[0].kind !== 'function' || exports[0].name !== 'main') {
        throw Error('Unexpected guest interface');
    }
    const sections = WebAssembly.Module.customSections(module, 'steel.manifest');
    if (sections.length !== 1) throw Error('Expected exactly one steel.manifest');
    const manifest = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(sections[0]));
    const size = manifest.max_stack_bytes;
    if (manifest.profile !== 'agent-v1' || manifest.abi_version !== '0.1' ||
        !Array.isArray(manifest.capabilities) || manifest.capabilities.length ||
        !Number.isInteger(size) || size < 0 || size > 1048576 ||
        manifest.memory_pages !== Math.ceil(size / 65536) || manifest.block_budget !== 1000000) {
        throw Error('Unexpected resource or capability claims');
    }
    const invoke = inputs => {
        const { main } = new WebAssembly.Instance(module, {}).exports;
        if (inputs.length !== main.length) throw Error('Expected ' + main.length + ' i32 arguments');
        return main(...inputs);
    };
    return policy === undefined ? invoke(args) : materialize(policy, x => invoke([x]));
}

async function run([source, ...inputs]) {
    const limit = inputs[0]?.startsWith('--max-stack-bytes=') ? [inputs.shift()] : [];
    const table = inputs[0] === '--table';
    if (!source || (table && inputs.length !== 2)) {
        throw Error('Usage: node scripts/run-agent.mjs <file.stl> [--max-stack-bytes=N] [i32 ... | --table policy.json]');
    }
    const policy = table ? JSON.parse(readFileSync(inputs[1], 'utf8')) : undefined;
    const args = table ? [] : inputs.map(value => {
        const n = Number(value);
        if (!/^-?[0-9]+$/.test(value) || !Number.isInteger(n) || n < -2147483648 || n > 2147483647) {
            throw Error('Invalid i32 argument');
        }
        return n;
    });
    const compiler = fileURLToPath(new URL('../target/release/stl' +
        (process.platform === 'win32' ? '.exe' : ''), import.meta.url));
    const dir = mkdtempSync(join(tmpdir(), 'steel-agent-'));
    try {
        const wasm = join(dir, 'program.wasm');
        const result = spawnSync(compiler,
            ['build', '--agent', '--message-format=json', '-O2', '-o', wasm, resolve(source)],
            { timeout: 15000, windowsHide: true, maxBuffer: 1024 * 1024 });
        if (result.error) throw result.error;
        if (result.status !== 0) {
            process.stderr.write(result.stderr);
            process.exitCode = result.status || 1;
            return;
        }
        // Verify the same bytes handed to the worker. Never reopen a module after checking it.
        const bytes = readFileSync(wasm);
        const verifier = fileURLToPath(new URL('../target/release/steel-verify' +
            (process.platform === 'win32' ? '.exe' : ''), import.meta.url));
        const verdict = spawnSync(verifier, ['-', ...limit], {
            input: bytes, timeout: 5000, windowsHide: true, encoding: 'utf8'
        });
        if (verdict.error) throw verdict.error;
        if (verdict.status !== 0) throw Error(verdict.stderr.trim() || 'Binary policy rejected');
        const worker = new Worker(new URL(import.meta.url), {
            workerData: { bytes, args, policy }
        });
        let timer;
        try {
            const value = await new Promise((accept, reject) => {
                timer = setTimeout(() => reject(Error('Execution timed out')), 2000);
                worker.once('message', accept);
                worker.once('error', reject);
                worker.once('exit', () => reject(Error('Worker exited without a result')));
            });
            console.log(JSON.stringify(value));
        } finally {
            clearTimeout(timer);
            await worker.terminate();
        }
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

if (isMainThread) {
    run(process.argv.slice(2)).catch(error => {
        console.error(error.message);
        process.exitCode = 1;
    });
} else {
    parentPort.postMessage(execute(workerData));
}
