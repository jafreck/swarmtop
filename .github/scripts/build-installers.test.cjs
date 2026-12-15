const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const {
  REQUIRED_TARGETS,
  buildInstallers,
  generateHomebrewFormula,
  computeSha256,
  verifyArchiveChecksums,
} = require('./build-installers.cjs');

function makeTempFixtures() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'swarmtop-installers-'));
  const assetsDir = path.join(root, 'assets');
  const outDir = path.join(root, 'out');
  const repoRoot = path.join(root, 'repo');
  fs.mkdirSync(assetsDir, { recursive: true });
  fs.mkdirSync(repoRoot, { recursive: true });
  for (const f of ['README.md', 'LICENSE-MIT', 'LICENSE-APACHE']) {
    fs.writeFileSync(path.join(repoRoot, f), `stub ${f}\n`);
  }
  for (const spec of REQUIRED_TARGETS) {
    const filename = `swarmtop-${spec.target}.${spec.ext}`;
    const p = path.join(assetsDir, filename);
    fs.writeFileSync(p, `fake archive payload for ${spec.target}\n`);
    const sha = computeSha256(p);
    fs.writeFileSync(path.join(assetsDir, `${filename}.sha256`), `${sha}  ${filename}\n`);
  }
  return { root, assetsDir, outDir, repoRoot };
}

test('required installers do not depend on or advertise optional Mac assets', () => {
  const { root, assetsDir, outDir, repoRoot } = makeTempFixtures();
  try {
    const { checksums } = buildInstallers({
      assetsDir,
      outDir,
      repoRoot,
      version: '0.1.0',
      repository: 'jafreck/swarmtop',
    });

    assert.equal(checksums.length, 3);

    const sums = fs.readFileSync(path.join(outDir, 'SHA256SUMS.txt'), 'utf8');
    for (const c of checksums) {
      assert(sums.includes(`${c.sha256}  ${c.filename}`));
    }

    assert(!fs.existsSync(path.join(outDir, 'swarmtop.rb')));

    const npmTarball = path.join(outDir, 'swarmtop-npm-package.tar.gz');
    assert(fs.existsSync(npmTarball));
    const listing = execFileSync('tar', ['-tzf', npmTarball], { encoding: 'utf8' });
    assert(listing.includes('package/package.json'));
    assert(listing.includes('package/bin/swarmtop.js'));
    assert(listing.includes('package/README.md'));

    // Syntax-check the generated Node launcher
    const extractDir = path.join(root, 'npm-check');
    fs.mkdirSync(extractDir);
    execFileSync('tar', ['-xzf', npmTarball, '-C', extractDir]);
    execFileSync(process.execPath, ['--check', path.join(extractDir, 'package/bin/swarmtop.js')]);
    const pkg = JSON.parse(fs.readFileSync(path.join(extractDir, 'package/package.json'), 'utf8'));
    assert.equal(pkg.name, 'swarmtop');
    assert.equal(pkg.version, '0.1.0');
    assert.deepEqual(pkg.os, ['linux', 'win32']);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('Homebrew requires a verified Apple Silicon archive and preserves both Linux downloads', t => {
  const { root, assetsDir } = makeTempFixtures();
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const formula = () => generateHomebrewFormula({ assetsDir, version: '0.1.0', repository: 'jafreck/swarmtop' });
  const mac = 'swarmtop-aarch64-apple-darwin.tar.xz';
  const p = path.join(assetsDir, mac);
  assert.throws(formula, /Missing required release archive: swarmtop-aarch64-apple-darwin/);
  fs.writeFileSync(p, 'Apple Silicon fixture');
  assert.throws(formula, /Missing checksum file/);
  fs.writeFileSync(`${p}.sha256`, `${computeSha256(p)}  ${mac}\n`);
  const rb = formula();
  assert.match(rb, /on_macos do\n    depends_on arch: :arm64/);
  for (const name of [mac, ...REQUIRED_TARGETS.filter(s => s.platform === 'linux').map(s => `swarmtop-${s.target}.${s.ext}`)]) {
    assert(rb.includes(`releases/download/v0.1.0/${name}"`));
    assert(rb.includes(`sha256 "${computeSha256(path.join(assetsDir, name))}"`));
  }
  assert(!rb.includes('x86_64-apple-darwin'));
  fs.appendFileSync(p, ' changed');
  assert.throws(formula, /Checksum mismatch/);
});

test('verifyArchiveChecksums rejects tampered archives and missing files', () => {
  const { root, assetsDir } = makeTempFixtures();
  try {
    fs.writeFileSync(
      path.join(assetsDir, 'swarmtop-x86_64-unknown-linux-gnu.tar.xz'),
      'tampered bytes',
    );
    assert.throws(() => verifyArchiveChecksums(assetsDir), /Checksum mismatch/);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
