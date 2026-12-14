const assert = require('node:assert/strict');
const { test } = require('node:test');
const { isReleaseRun, verifyRelease } = require('./verify-release.cjs');

function fixture() {
  return {
    repository: 'jafreck/swarmtop',
    defaultBranch: 'main',
    run: {
      repository: { full_name: 'jafreck/swarmtop' },
      head_repository: { full_name: 'jafreck/swarmtop' },
      path: '.github/workflows/release.yml',
      event: 'push',
      status: 'completed',
      conclusion: 'success',
      head_branch: 'v0.1.0',
      head_sha: 'abc123',
    },
    manifest: {
      announcement_tag: 'v0.1.0',
      announcement_is_prerelease: false,
      releases: [{ app_name: 'swarmtop', app_version: '0.1.0' }],
    },
    github: {
      rest: {
        repos: {
          getCommit: async ({ ref }) => {
            assert.equal(ref, 'refs/tags/v0.1.0');
            return { data: { sha: 'abc123' } };
          },
          compareCommits: async ({ base, head }) => {
            assert.equal(base, 'abc123');
            assert.equal(head, 'main');
            return { data: { status: 'ahead' } };
          },
          getReleaseByTag: async () => ({
            data: { tag_name: 'v0.1.0', draft: false, prerelease: false },
          }),
        },
      },
    },
  };
}

test('only successful release pushes from the source repository are eligible', () => {
  const { run, repository } = fixture();
  assert(isReleaseRun(run, repository));
  for (const change of [
    { event: 'pull_request' },
    { event: 'workflow_dispatch' },
    { conclusion: 'failure' },
    { conclusion: 'cancelled' },
    { status: 'in_progress' },
    { path: '.github/workflows/ci.yml' },
    { repository: { full_name: 'other/swarmtop' } },
    { head_repository: { full_name: 'other/swarmtop' } },
    { head_repository: null },
  ]) {
    assert.equal(isReleaseRun({ ...run, ...change }, repository), false);
  }
  assert.equal(isReleaseRun(run, 'other/swarmtop'), false);
});

test('stable release must match its tag, built commit, and default branch', async () => {
  assert.deepEqual(await verifyRelease(fixture()), { sha: 'abc123', version: '0.1.0' });
  for (const mutate of [
    f => { f.run.event = 'pull_request'; },
    f => { f.run.head_branch = 'main'; },
    f => { f.run.head_sha = 'moved-tag'; },
    f => { f.manifest.announcement_tag = 'v9.0.0'; },
    f => { f.manifest.releases[0].app_name = 'other'; },
    f => { f.manifest.releases[0].app_version = '0.1.0-rc.1'; },
    f => { f.manifest.announcement_is_prerelease = undefined; },
    f => { f.github.rest.repos.compareCommits = async () => ({ data: { status: 'diverged' } }); },
    f => { f.github.rest.repos.compareCommits = async () => ({ data: { status: 'behind' } }); },
    f => { f.github.rest.repos.getReleaseByTag = async () => ({ data: { tag_name: 'v0.1.0', draft: true, prerelease: false } }); },
    f => { f.github.rest.repos.getReleaseByTag = async () => ({ data: { tag_name: 'v0.1.0', draft: false, prerelease: true } }); },
  ]) {
    const f = fixture();
    mutate(f);
    await assert.rejects(verifyRelease(f));
  }
  const identical = fixture();
  identical.github.rest.repos.compareCommits = async () => ({ data: { status: 'identical' } });
  assert.deepEqual(await verifyRelease(identical), { sha: 'abc123', version: '0.1.0' });
});

test('prereleases are ineligible before source lookups', async () => {
  const f = fixture();
  f.manifest.announcement_is_prerelease = true;
  f.github = null;
  assert.equal(await verifyRelease(f), null);
});
