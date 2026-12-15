const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const REQUIRED_TARGETS = [
  { target: 'x86_64-unknown-linux-gnu', ext: 'tar.xz', platform: 'linux', arch: 'x64', binary: 'swarmtop' },
  { target: 'aarch64-unknown-linux-gnu', ext: 'tar.xz', platform: 'linux', arch: 'arm64', binary: 'swarmtop' },
  { target: 'x86_64-pc-windows-msvc', ext: 'zip', platform: 'win32', arch: 'x64', binary: 'swarmtop.exe' },
];

function computeSha256(filePath) {
  const hash = crypto.createHash('sha256');
  hash.update(fs.readFileSync(filePath));
  return hash.digest('hex');
}

function verifyArchiveChecksums(assetsDir, targets = REQUIRED_TARGETS) {
  const entries = [];
  for (const spec of targets) {
    const filename = `swarmtop-${spec.target}.${spec.ext}`;
    const archivePath = path.join(assetsDir, filename);
    const shaPath = path.join(assetsDir, `${filename}.sha256`);
    assert(fs.existsSync(archivePath), `Missing required release archive: ${filename}`);
    assert(fs.existsSync(shaPath), `Missing checksum file: ${filename}.sha256`);

    const actual = computeSha256(archivePath);
    const recorded = fs.readFileSync(shaPath, 'utf8').trim().split(/\s+/)[0];
    assert.match(recorded, /^[0-9a-f]{64}$/, `Malformed SHA-256 in ${filename}.sha256`);
    assert.equal(actual, recorded, `Checksum mismatch for ${filename}`);
    entries.push({ ...spec, filename, sha256: actual });
  }
  return entries;
}

function generateHomebrewFormula({ version, repository, assetsDir }) {
  assert.match(version, /^\d+\.\d+\.\d+$/, 'Expected a stable version for Homebrew');
  const [linuxX64, linuxArm64, macArm64] = verifyArchiveChecksums(assetsDir, [
    { target: 'x86_64-unknown-linux-gnu', ext: 'tar.xz' },
    { target: 'aarch64-unknown-linux-gnu', ext: 'tar.xz' },
    { target: 'aarch64-apple-darwin', ext: 'tar.xz' },
  ]);

  const baseUrl = `https://github.com/${repository}/releases/download/v${version}`;
  return [
    'class Swarmtop < Formula',
    '  desc "Zero-config, provably offline async Rust btop for AI coding agents"',
    `  homepage "https://github.com/${repository}#readme"`,
    `  version "${version}"`,
    '  license any_of: ["MIT", "Apache-2.0"]',
    '',
    '  on_macos do',
    '    depends_on arch: :arm64',
    `    url "${baseUrl}/${macArm64.filename}"`,
    `    sha256 "${macArm64.sha256}"`,
    '  end',
    '',
    '  on_linux do',
    '    if Hardware::CPU.intel?',
    `      url "${baseUrl}/${linuxX64.filename}"`,
    `      sha256 "${linuxX64.sha256}"`,
    '    elsif Hardware::CPU.arm?',
    `      url "${baseUrl}/${linuxArm64.filename}"`,
    `      sha256 "${linuxArm64.sha256}"`,
    '    end',
    '  end',
    '',
    '  def install',
    '    bin.install "swarmtop"',
    '  end',
    '',
    '  test do',
    '    assert_match version.to_s, shell_output("#{bin}/swarmtop --version")',
    '  end',
    'end',
    '',
  ].join('\n');
}

function generateNpmLauncher({ version, repository, checksums }) {
  const table = {};
  for (const e of checksums) {
    table[`${e.platform}-${e.arch}`] = {
      target: e.target,
      filename: e.filename,
      ext: e.ext,
      sha256: e.sha256,
      binary: e.binary,
    };
  }
  return `#!/usr/bin/env node
'use strict';

const { spawnSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const VERSION = ${JSON.stringify(version)};
const BASE_URL = ${JSON.stringify(`https://github.com/${repository}/releases/download/v${version}`)};
const TARGETS = ${JSON.stringify(table, null, 2)};

function cacheRoot() {
  if (process.platform === 'win32') {
    return path.join(process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local'), 'swarmtop', 'npm');
  }
  return path.join(process.env.XDG_CACHE_HOME || path.join(os.homedir(), '.cache'), 'swarmtop', 'npm');
}

function extractArchive(archivePath, destDir, ext) {
  if (ext === 'zip') {
    const ps = spawnSync(
      'powershell.exe',
      ['-NoProfile', '-Command', \`Expand-Archive -Path '\${archivePath.replace(/'/g, "''")}' -DestinationPath '\${destDir.replace(/'/g, "''")}' -Force\`],
      { stdio: 'inherit' },
    );
    if (ps.status === 0) return;
    const tarFallback = spawnSync('tar', ['-xf', archivePath, '-C', destDir], { stdio: 'inherit' });
    if (tarFallback.status !== 0) {
      throw new Error('Failed to extract Windows release archive');
    }
    return;
  }
  const res = spawnSync('tar', ['-xJf', archivePath, '-C', destDir], { stdio: 'inherit' });
  if (res.status !== 0) {
    throw new Error('Failed to extract release archive (ensure tar and xz are installed)');
  }
}

async function ensureBinary(spec) {
  const installDir = path.join(cacheRoot(), VERSION, spec.target);
  const binPath = path.join(installDir, \`swarmtop-\${spec.target}\`, spec.binary);
  if (fs.existsSync(binPath)) return binPath;

  const url = \`\${BASE_URL}/\${spec.filename}\`;
  const resp = await fetch(url, { redirect: 'follow' });
  if (!resp.ok) {
    throw new Error(\`Failed to download \${url}: HTTP \${resp.status}\`);
  }
  const buf = Buffer.from(await resp.arrayBuffer());
  const digest = crypto.createHash('sha256').update(buf).digest('hex');
  if (digest !== spec.sha256) {
    throw new Error(\`SHA-256 mismatch for \${spec.filename}: expected \${spec.sha256}, got \${digest}\`);
  }

  fs.mkdirSync(path.dirname(installDir), { recursive: true });
  const tmpDir = fs.mkdtempSync(path.join(path.dirname(installDir), '.tmp-'));
  try {
    const archivePath = path.join(tmpDir, spec.filename);
    fs.writeFileSync(archivePath, buf);
    const extractDir = path.join(tmpDir, 'out');
    fs.mkdirSync(extractDir);
    extractArchive(archivePath, extractDir, spec.ext);
    const extractedBin = path.join(extractDir, \`swarmtop-\${spec.target}\`, spec.binary);
    if (!fs.existsSync(extractedBin)) {
      throw new Error(\`Expected binary missing in archive: \${spec.binary}\`);
    }
    if (process.platform !== 'win32') {
      fs.chmodSync(extractedBin, 0o755);
    }
    fs.rmSync(installDir, { recursive: true, force: true });
    fs.renameSync(extractDir, installDir);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
  return binPath;
}

async function main() {
  const key = \`\${process.platform}-\${process.arch}\`;
  const spec = TARGETS[key];
  if (!spec) {
    console.error(\`swarmtop npm wrapper supports Linux (x64/arm64) and Windows (x64); current platform is \${key}. Use Cargo on macOS: cargo install swarmtop --locked\`);
    process.exit(1);
  }
  const binPath = await ensureBinary(spec);
  const child = spawnSync(binPath, process.argv.slice(2), { stdio: 'inherit' });
  if (child.error) {
    console.error(child.error.message);
    process.exit(1);
  }
  process.exit(child.status ?? 1);
}

main().catch(err => {
  console.error(\`swarmtop: \${err.message}\`);
  process.exit(1);
});
`;
}

function generateNpmPackageJson({ version, repository }) {
  return `${JSON.stringify(
    {
      name: 'swarmtop',
      version,
      description: 'Zero-config, provably offline async Rust btop for AI coding agents (Claude Code, Codex, OpenCode, Copilot CLI)',
      license: '(MIT OR Apache-2.0)',
      homepage: `https://github.com/${repository}#readme`,
      repository: {
        type: 'git',
        url: `https://github.com/${repository}.git`,
      },
      bin: {
        swarmtop: 'bin/swarmtop.js',
      },
      files: ['bin/swarmtop.js', 'README.md', 'LICENSE-MIT', 'LICENSE-APACHE'],
      os: ['linux', 'win32'],
      cpu: ['x64', 'arm64'],
      engines: {
        node: '>=18',
      },
    },
    null,
    2,
  )}\n`;
}

function buildInstallers({ assetsDir, outDir, repoRoot, version, repository }) {
  const checksums = verifyArchiveChecksums(assetsDir);
  fs.mkdirSync(outDir, { recursive: true });

  // 1. Consolidated SHA256SUMS.txt
  const sumsContent = `${checksums.map(e => `${e.sha256}  ${e.filename}`).join('\n')}\n`;
  fs.writeFileSync(path.join(outDir, 'SHA256SUMS.txt'), sumsContent);

  // 2. npm package tarball
  const stageRoot = fs.mkdtempSync(path.join(outDir, '.npm-stage-'));
  try {
    const pkgDir = path.join(stageRoot, 'package');
    const binDir = path.join(pkgDir, 'bin');
    fs.mkdirSync(binDir, { recursive: true });
    fs.writeFileSync(path.join(pkgDir, 'package.json'), generateNpmPackageJson({ version, repository }));
    const launcherPath = path.join(binDir, 'swarmtop.js');
    fs.writeFileSync(launcherPath, generateNpmLauncher({ version, repository, checksums }));
    fs.chmodSync(launcherPath, 0o755);
    for (const doc of ['README.md', 'LICENSE-MIT', 'LICENSE-APACHE']) {
      fs.copyFileSync(path.join(repoRoot, doc), path.join(pkgDir, doc));
    }
    const tarball = path.join(outDir, 'swarmtop-npm-package.tar.gz');
    execFileSync('tar', ['-czf', tarball, '-C', stageRoot, 'package'], { stdio: 'inherit' });
  } finally {
    fs.rmSync(stageRoot, { recursive: true, force: true });
  }

  return { checksums };
}

if (require.main === module) {
  const args = process.argv.slice(2);
  const get = flag => {
    const idx = args.indexOf(flag);
    assert(idx !== -1 && args[idx + 1], `Missing required flag ${flag}`);
    return args[idx + 1];
  };
  const options = {
    assetsDir: get('--assets-dir'),
    version: get('--version'),
    repository: get('--repository'),
  };
  if (args.includes('--homebrew')) {
    process.stdout.write(generateHomebrewFormula(options));
  } else {
    buildInstallers({ ...options, outDir: get('--out-dir'), repoRoot: process.cwd() });
  }
}

module.exports = {
  REQUIRED_TARGETS,
  computeSha256,
  verifyArchiveChecksums,
  generateHomebrewFormula,
  generateNpmLauncher,
  generateNpmPackageJson,
  buildInstallers,
};
