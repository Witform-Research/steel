// Standalone feedback experiment. Keep the 40-case Rust comparison unchanged.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const exe = process.platform === 'win32' ? '.exe' : '';
const current = fileURLToPath(new URL('../target/release/stl' + exe, import.meta.url));
const source = fileURLToPath(new URL('../examples/fusion.stl', import.meta.url));
const driver = fileURLToPath(new URL('../examples/profile.rs', import.meta.url));
const previous = process.argv.find(s => s.startsWith('--previous='))?.slice(11);
const cpu = process.argv.includes('--avx2') ? 'avx2' : 'generic';
const dir = mkdtempSync(join(tmpdir(), 'steel-fusion-'));
const run = (bin, args) => execFileSync(bin, args, { cwd: dir, windowsHide: true, encoding: 'utf8' });

function build(label, compiler, ...options) {
    const obj = join(dir, label + '.o');
    const host = join(dir, label + exe);
    run(compiler, ['build', source, '-o', obj, '--emit=obj', '-O3', '--cpu', cpu, ...options]);
    const flags = label === 'train' ? ['--cfg', 'training'] : [];
    run(process.env.RUSTC || 'rustc', [driver, '--edition=2024', '-O', '-C', 'link-arg=' + obj, '-o', host, ...flags]);
    return host;
}

try {
    console.log(process.platform, process.arch, cpu, run(process.env.RUSTC || 'rustc', ['--version']).trim());
    const histogram = run(build('train', current, '--profile-generate'), []);
    process.stdout.write(histogram);
    writeFileSync(join(dir, 'training.pgo'), histogram);
    const variants = [];
    if (previous) variants.push(['previous', build('previous', resolve(previous))]);
    variants.push(['normal', build('normal', current)],
        ['guided', build('guided', current, '--profile-use', 'training.pgo')]);
    for (let pass = 1; pass <= 2; pass++) {
        for (const [label, host] of variants) {
            console.log('Pass', pass, label);
            process.stdout.write(run(host, ['--time']));
        }
        variants.reverse();
    }
} finally {
    rmSync(dir, { recursive: true, force: true });
}
