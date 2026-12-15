# Publishing swarmtop

## One-time setup

### Workflow responsibilities

- `CI` runs required Linux/Windows tests, formatting, Clippy, MSRV, crate packaging,
  release/installer script tests, and Actions-lockfile verification directly on PRs
  and `main`. PRs also run a cached Linux Python wheel + sdist packaging smoke test.
  Superseded PR CI runs are cancelled.
- `Release` publishes **only on `v*` tag pushes** (never on PRs). It validates the tag
  against `Cargo.toml`, builds the required Linux (x86-64/ARM64) and Windows (x86-64)
  archives and Python wheels in a single cached matrix, verifies SHA-256 checksums,
  generates `SHA256SUMS.txt` and `swarmtop-npm-package.tar.gz`,
  publishes (or undrafts) the GitHub Release, and dispatches `Publish registries` for
  stable releases. It never waits for a Mac.
- `macOS (best effort)` is independent: native Apple Silicon tests on `main`, and
  both `aarch64-apple-darwin` and `x86_64-apple-darwin` archive/wheel builds on
  `macos-15` for `v*` tags and manual tag runs. Apple Silicon is required for
  promoting the Homebrew formula, not for merging or publishing the base release.
- `Publish registries` independently verifies a successful required release build
  before publishing packages via OIDC / scoped GitHub App token. Optional Mac
  artifacts use a separate reviewed manual invocation.

The `Release` workflow builds and tests artifacts and publishes GitHub release
downloads using the job-scoped `GITHUB_TOKEN`. After it succeeds, the separate
top-level `Publish registries` workflow handles registries and the Homebrew tap.
The release workflow dispatches the publisher on the default branch and passes
its run ID; the publisher waits for the build run to finish and verifies its
success. No registry credentials are available to build jobs.

### Package registry trust

Configure GitHub Actions trusted publishing on each registry for:

- Repository owner: `jafreck`
- Repository: `swarmtop`
- Workflow filename: `publish-registries.yml`

| Registry | GitHub environment | Setup |
|---|---|---|
| [crates.io](https://crates.io/docs/trusted-publishing) | `crates-io` | Publish the initial crate locally, then add a trusted publisher in the crate's settings |
| [PyPI](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/) | `pypi` | Register a pending trusted publisher before the first publication |
| [npm](https://docs.npmjs.com/trusted-publishers/) | `npm` | Bootstrap the package locally, then add a GitHub Actions trusted publisher with direct `npm publish` permission |

Use the environment names above in the registry's trust configuration. The
publisher requests short-lived OIDC credentials with job-level `id-token: write`.
crates.io's action revokes its temporary token when the job ends; PyPI and npm
authenticate without stored registry tokens. PyPI publishing is deliberately
top-level, not a reusable workflow. Dispatch uses the automatic `GITHUB_TOKEN`,
not a PAT. crates.io rejects `workflow_run` and `pull_request_target` triggers,
so publishing uses `workflow_dispatch` instead.

crates.io and npm currently require an existing package to configure trust.
Perform those one-time bootstrap publications from a trusted local machine with
interactive authentication or a short-lived local token, never a repository
secret. For crates.io, check out the intended release commit and run
`cargo publish --locked`. For npm, download the `swarmtop-npm-package.tar.gz`
artifact from its successful release run, authenticate with `npm login`, and run
`npm publish --access public --ignore-scripts <path-to-tarball>`.
Confirm ownership and metadata first, revoke temporary bootstrap credentials,
then configure trust before tagging the next version. An already published
version cannot be published again by CI.

### Homebrew GitHub App

Create a dedicated GitHub App with **Contents: read and write**, install it only
on `jafreck/homebrew-tap`, and configure the `homebrew` GitHub environment in
`jafreck/swarmtop`:

- Environment variable: `HOMEBREW_APP_ID`
- Environment secret: `HOMEBREW_APP_PRIVATE_KEY`

The publishing job mints an installation token explicitly scoped to that tap and
Contents write permission. It expires within an hour and is revoked at job end.
Only the exact formula that passed the native Apple Silicon gate is uploaded via
the GitHub API. Formula code runs in the unprivileged test job, never in the job
holding the tap token.
The App private key remains a long-lived secret: limit its installation scope,
protect the environment with reviewers, and rotate the key as needed. Do not
store it as a repository-wide secret or expose it to build jobs.

### GitHub protections

Create the `crates-io`, `pypi`, `npm`, `homebrew`, and `github-release` GitHub
environments with required reviewers. Allow deployment from the protected **default
branch** (`main`), not just tags: the publisher is dispatched on the default branch
even though its artifacts come from a tag build. Other dispatch refs are rejected.

Protect `main` and `v*` tags with repository rulesets. The publisher accepts only
successful tag-push runs of `.github/workflows/release.yml` in this repository. It
validates the stable `vX.Y.Z` tag, the built commit, default-branch ancestry, and
the published non-draft GitHub release before any job can request publishing
credentials. Artifact downloads are pinned to that exact build run; PR, fork,
failed-build, branch-push, and prerelease events cannot publish.

After migration, revoke and remove any old `CARGO_REGISTRY_TOKEN`,
`PYPI_API_TOKEN`, `NPM_TOKEN`, and `HOMEBREW_TAP_TOKEN` secrets. There is no
static-token fallback. On npm, enable "Require two-factor authentication and
disallow tokens" after verifying trusted publishing.

## Cutting a release

1. Update `package.version` in `Cargo.toml` and run `cargo check` to update
   `Cargo.lock`. Python, npm, and Homebrew versions are derived from `Cargo.toml`.
2. Merge the version change after CI passes.
3. Ensure registry trust and environments are configured. Optionally create an
   unpublished draft release if you want custom release notes (if no draft exists,
   `Release` automatically creates the GitHub Release with generated notes):

   ```sh
   gh release create v0.1.0 --draft --target <commit-sha> --title "swarmtop v0.1.0" --notes "Release notes"
   ```

4. Tag that same reviewed commit and push the tag:

   ```sh
   git tag v0.1.0 <commit-sha>
   git push origin v0.1.0
   ```

Use the actual version and canonical `vX.Y.Z` spelling. Do not move an already
published tag. The release validation job rejects tags that do not match the package
version. If you prepared a draft, do not publish it manually: the successful
`Release` workflow uploads required assets with `--clobber` and undrafts it.

The release workflow validates the crate, builds required archives and Python wheels
for Linux (x86-64 and ARM64) and Windows (x86-64) with `--profile dist --locked`,
verifies every SHA-256 checksum, and generates `SHA256SUMS.txt` and
`swarmtop-npm-package.tar.gz`. When it completes, `Publish registries`
independently verifies the run and publishes stable releases to registries;
prerelease tags produce GitHub prereleases only. No package is published
until its environment protection rules are satisfied.

The npm wrapper supports Linux and Windows. The Homebrew tap serves Linux x86-64,
Linux ARM64, and Apple Silicon macOS. Its single formula stays on the last tested
version until the [Mac publication step](#optional-macos-distribution) succeeds
for Apple Silicon. Intel Mac archives, if available, are manual downloads.

Registry publication is not atomic. If a job fails after another registry has
accepted a version, do not overwrite that version or rerun successful publishing
jobs. Fix the issue and rerun only failed jobs in `Publish registries`, or release
a new version. Do not rerun `Release` merely to retry registry publishing.
To start a new publisher run for an existing successful build, use:

```sh
gh workflow run publish-registries.yml --ref main -f release-run-id=<release-run-id>
```

Only successful stable-tag builds pass verification, including manual retries.

### Recovering a packaging failure without moving a tag

If a deterministic archive-packaging error prevents a tag build from finishing,
fix and review the packaging helper on `main`. Rebuild the original source:

```sh
gh workflow run release.yml --ref main -f tag=v0.1.0 -f source_sha=<original-full-tag-SHA>
```

This mode checks that the tag still points to the supplied commit on the default
branch. Only the packaging helper comes from the workflow commit; the application,
wheel sources, and installer generator come from the tag. The normal validation,
build, wheel smoke tests, and installer checksum checks must all pass. The run
produces artifacts only: it cannot publish a release or dispatch registry jobs.
To finish the existing draft, a maintainer must verify the run, manifest, and
checksums, inspect the archive contents, upload the verified files, and publish
the draft against the unchanged tag. Do not pass this run to the registry
publisher or move the tag to the packaging fix.

### Optional macOS distribution

The separate Mac workflow does not block the base GitHub release or other registries.
To retry a native build for an already released tag:

```sh
gh workflow run macos.yml --ref v0.1.0
```

After the macOS build finishes, publish both architectures (or a single
architecture if only one succeeded):

```sh
gh workflow run publish-registries.yml --ref main \
  -f release-run-id=<successful-required-release-run-id> \
  -f macos-run-id=<macos-build-run-id> \
  -f macos-target=all
```

Pass `aarch64-apple-darwin` or `x86_64-apple-darwin` to publish only one
architecture. The publisher verifies the Mac job(s), repository, tag, and source
SHA against the required release. This invocation does not republish the crate
or npm package. It attaches the archive(s)/checksum(s) behind the `github-release`
environment gate and uses PyPI OIDC for the new wheel(s). Already published Mac
assets must be byte-identical on retry; do not replace a URL pinned by Homebrew.

Selecting `aarch64-apple-darwin` or `all` also promotes the Homebrew tap:
the publisher checks both Linux archives and the Apple Silicon archive against
their SHA-256 sidecars. On a native `macos-15` ARM runner it installs the candidate
formula from the public release URL, runs `brew test`, and verifies the installed
binary's architecture, version, and demo JSON. Only then can the `homebrew`
environment publish those same formula bytes. An Intel-only run never advances
the tap. A missing Mac build or failed smoke test leaves the tap unchanged.

When hosted Macs remain unavailable, validate the exact commit locally using
`cargo test --locked --all-targets` and strict Clippy. To prepare local Mac files:

```sh
bash .github/scripts/package-release.sh aarch64-apple-darwin target/macos-upload
maturin build --profile dist --locked --target aarch64-apple-darwin --out target/macos-upload
```

Smoke-test the installed wheel and archive executable, record the source SHA and
checksums, and attach validated archives manually to the draft/release. Locally
built wheels require a separate reviewed publication; do not pretend they came
from a hosted OIDC build or pass a different run's ID. To check a recovered
release manually, put the three Homebrew archives and their `.sha256` files in
one directory and run the same gate on a clean native Apple Silicon Homebrew
installation:

```sh
node .github/scripts/build-installers.cjs --homebrew --assets-dir "$assets" \
  --version 0.1.0 --repository jafreck/swarmtop > "$tmp/swarmtop.rb"
XDG_CONFIG_HOME="$tmp/config" bash .github/scripts/test-homebrew.sh "$tmp/swarmtop.rb" 0.1.0
```

Use only a stable released tag, check the archive provenance, and publish only
the tested formula. Never substitute a wheel test or a cross-compiled binary
for actually installing the formula on Apple Silicon.

### Initial release checklist

- Merge the workflow-separation PR and confirm the required Linux/Windows CI.
- Bootstrap crates.io and npm as described above; register the PyPI pending
  publisher and configure protected publishing environments and the tap App.
- Prepare an unpublished `v0.1.0` draft. Candidate assets must record the exact
  source SHA; do not publish or push the tag merely to prepare files.
- Verify the three required archive targets, Linux/Windows wheels, sdist, crate,
  installer plan, and optional locally tested Apple Silicon packages.
- Once ready, push `v0.1.0` for the reviewed source commit. The required release
  workflow uploads Linux/Windows assets and publishes the prepared draft.
- Approve registry jobs only after reviewing their source and setup. Existing
  bootstrap versions cannot be published twice; rerun only failed publishing jobs.

## Validating changes

Pull requests run only `CI` (never `Release`): required Linux/Windows tests,
formatting, Clippy, MSRV, `cargo package --locked`, release/installer script tests,
Actions-lockfile verification, and a cached Linux Python wheel + sdist smoke test:

```sh
node --test .github/scripts/*.test.cjs
```

Tests cover rejection of PRs, forks, failed/cancelled runs, branch pushes, moved
tags, mismatched versions, commits outside the default branch, prereleases,
tampered archive checksums, and generated Homebrew/npm packages. Actual OIDC
exchange and tap writes require registry/App setup and are not performed by PR
validation.

### Updating Actions dependencies

Workflow files use readable release tags. Their exact commits, source repository
identities, and transitive action dependencies are recorded in the generated
`.github/workflows/actions.lock`. CI verifies the lockfile against upstream.

After changing any workflow dependency, regenerate and verify the Actions lockfile:

```sh
gh extension install github/gh-actions-lock
gh actions-lock
gh actions-lock --verify
```

Commit workflow and lockfile changes together. Review changed commits and source
repository identities; never edit the lockfile by hand. Use
`gh actions-lock --verify-local` for an offline coverage check. To intentionally
advance a moving ref such as `dtolnay/rust-toolchain@stable`, review upstream and
run `gh actions-lock --relock`.

The verifier reports a warning for PyPA's generated local Docker action. The
lockfile cannot inspect local generated actions or pin container images; it does
lock the PyPA action and its declared remote action dependency.

For local packaging checks:

```sh
cargo package --locked
python -m venv .venv
. .venv/bin/activate
python -m pip install 'maturin>=1.9,<2' twine
maturin build --release --locked --out target/wheels
maturin sdist --out target/wheels
python -m twine check target/wheels/*
```

Install the wheel in a separate environment and run `swarmtop --demo --once`.
On Windows, activate the environment using `.venv\Scripts\Activate.ps1`.

## Legacy state paths

The command is `swarmtop`, but configuration/cache paths, Claude hook filenames,
and `AGENTTOP_LOG_FILE` retain their `agenttop` names so existing installations
continue to work.
