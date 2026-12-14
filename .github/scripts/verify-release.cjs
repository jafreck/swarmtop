const assert = require('node:assert/strict');

const MACOS_TARGETS = ['aarch64-apple-darwin', 'x86_64-apple-darwin'];

function isReleaseRun(run, repository) {
  return repository === 'jafreck/swarmtop'
    && run.repository?.full_name === repository
    && run.head_repository?.full_name === repository
    && run.path === '.github/workflows/release.yml'
    && run.event === 'push'
    && run.status === 'completed'
    && run.conclusion === 'success';
}

async function verifyRelease({ run, manifest, repository, defaultBranch, github }) {
  assert(isReleaseRun(run, repository), 'Not a successful release push from this repository');
  if (manifest.is_prerelease === true) return null;
  assert.equal(manifest.is_prerelease, false, 'Missing release classification');
  assert.equal(manifest.name, 'swarmtop', 'Unexpected package');
  const { version } = manifest;
  assert.match(version, /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/, 'Not a stable version');
  const tag = `v${version}`;
  assert.equal(manifest.tag, tag, 'Expected canonical v-prefixed release tag');
  assert.equal(manifest.sha, run.head_sha, 'Manifest commit does not match release run');
  assert.equal(run.head_branch, tag, 'Run was not triggered by the release tag');
  const [owner, repo] = repository.split('/');
  const { data: commit } = await github.rest.repos.getCommit({ owner, repo, ref: `refs/tags/${tag}` });
  assert.equal(commit.sha, run.head_sha, 'Tag no longer points at the built commit');
  const { data: comparison } = await github.rest.repos.compareCommits({
    owner, repo, base: run.head_sha, head: defaultBranch,
  });
  assert(['ahead', 'identical'].includes(comparison.status), 'Release commit is not on the default branch');
  const { data: release } = await github.rest.repos.getReleaseByTag({ owner, repo, tag });
  assert.equal(release.tag_name, tag, 'Release tag mismatch');
  assert.equal(release.draft, false, 'Release is still a draft');
  assert.equal(release.prerelease, false, 'Release is a prerelease');
  return { sha: commit.sha, version };
}

function resolveMacosTargets(selection) {
  if (selection === 'all') return [...MACOS_TARGETS];
  assert(MACOS_TARGETS.includes(selection), 'Unsupported Mac target');
  return [selection];
}

function verifyMacosBuild({ run, jobs, repository, sha, tag, target }) {
  assert.equal(repository, 'jafreck/swarmtop');
  assert.equal(run.repository?.full_name, repository);
  assert.equal(run.head_repository?.full_name, repository);
  assert.equal(run.path, '.github/workflows/macos.yml');
  assert(['push', 'workflow_dispatch'].includes(run.event), 'Not a Mac tag build');
  assert.equal(run.head_branch, tag, 'Mac build is not for the release tag');
  assert.equal(run.head_sha, sha, 'Mac build source differs from the release');
  const targets = resolveMacosTargets(target);
  for (const t of targets) {
    const job = jobs.find(j => j.name === `macOS (${t})`);
    assert(job && job.status === 'completed' && job.conclusion === 'success', `Selected Mac job did not pass: ${t}`);
  }
  return targets;
}

module.exports = {
  MACOS_TARGETS,
  isReleaseRun,
  verifyRelease,
  resolveMacosTargets,
  verifyMacosBuild,
};
