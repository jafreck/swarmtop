# Publishing swarmtop

## One-time setup

### Workflow responsibilities

- `CI` runs required Linux/Windows tests, formatting, Clippy, MSRV, crate packaging,
  publishing tests, and Actions-lockfile verification directly on PRs and `main`.
  PRs also build one Linux Python wheel and sdist as a packaging smoke test.
  Superseded PR CI runs are cancelled.
- `Release` plans distributions on PRs but builds the full required Linux/Windows
  archive and wheel matrix only on version-tag pushes. It never waits for a Mac.
- `macOS (best effort)` is independent: native tests on `main` and manual runs;
  archive/wheel builds on version tags. Its status must not be a required merge
  check or release/publishing dependency. Failures remain visible, not converted
  to success. Local native testing is the temporary validation fallback.
- `Publish registries` verifies a successful required release build before
  publishing packages. Optional Mac artifacts use a separate manual invocation.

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
Only the generated formula is uploaded via the GitHub API; it is not executed.
The App private key remains a long-lived secret: limit its installation scope,
protect the environment with reviewers, and rotate the key as needed. Do not
store it as a repository-wide secret or expose it to build jobs.

### GitHub protections

Create the `crates-io`, `pypi`, `npm`, and `homebrew` GitHub environments with
required reviewers. Allow deployment from the protected **default branch**
(`main`), not just tags: the publisher is dispatched on the default branch even
though its artifacts come from a tag build. Other dispatch refs are rejected.

Protect changes to the publishing workflow and helper script and restrict who
can create or move `v*` tags. The publisher accepts only successful tag-push runs
of `.github/workflows/release.yml` in this repository. It validates the stable
`vX.Y.Z` tag, the built commit, default-branch ancestry, and the published
non-draft GitHub release before any job can request publishing credentials.
Artifact downloads are pinned to that exact build run; PR, fork, failed-build,
branch-push, and prerelease events cannot publish.

After migration, revoke and remove any old `CARGO_REGISTRY_TOKEN`,
`PYPI_API_TOKEN`, `NPM_TOKEN`, and `HOMEBREW_TAP_TOKEN` secrets. There is no
static-token fallback. On npm, enable "Require two-factor authentication and
disallow tokens" after verifying trusted publishing.

## Cutting a release

1. Update `package.version` in `Cargo.toml` and run `cargo check` to update
   `Cargo.lock`. Python and npm versions are derived from the Cargo version.
2. Merge the version change after CI passes.
3. Ensure registry trust and environments are configured. Create an unpublished
   draft release for the version, with release notes and the intended commit:

   ```sh
   gh release create v0.1.0 --draft --target <commit-sha> --title "swarmtop v0.1.0" --notes "Release notes"
   ```

4. Tag that same reviewed commit and push the tag:

   ```sh
   git tag v0.1.0 <commit-sha>
   git push origin v0.1.0
   ```

Use the actual version and canonical `vX.Y.Z` spelling. Do not move an already
published tag. The release planner rejects tags that do not match the package
version. Do not publish the draft manually: the successful `Release` workflow
uploads required artifacts and undrafts it. The draft's target must match the
tagged source; refresh or remove any locally staged candidate files if the source
changes before release.

The release workflow runs the normal CI checks alongside builds and gates
publication on their success. Required archives and installers cover Linux
(x86-64 and ARM64) and Windows (x86-64). Maturin builds
portable manylinux wheels, a Windows wheel, and a source distribution, then
smoke-tests each installed wheel. When it completes, `Publish registries`
independently verifies the run and publishes stable releases to registries and
the tap; prerelease tags produce GitHub prereleases only. No package is published
until its environment protection rules are satisfied.

The Homebrew formula and npm/shell installers advertise only the required
Linux/Windows binaries. macOS users can build from source or use optional native
archives/wheels when available. Adding a Mac archive later does not rewrite
already published installers to point at assets that might be missing.

Registry publication is not atomic. If a job fails after another registry has
accepted a version, do not overwrite that version or rerun successful publishing
jobs. Fix the issue and rerun only failed jobs in `Publish registries`, or release
a new version. Do not rerun `Release` merely to retry registry publishing.
To start a new publisher run for an existing successful build, use:

```sh
gh workflow run publish-registries.yml --ref main -f release-run-id=<release-run-id>
```

Only successful stable-tag builds pass verification, including manual retries.

### Optional macOS distribution

The separate Mac workflow does not participate in required CI or release jobs.
To retry a native build for an already released tag:

```sh
gh workflow run macos.yml --ref v0.1.0
```

After a particular architecture's native job passes, publish only that
architecture's archive and wheel:

```sh
gh workflow run publish-registries.yml --ref main \
  -f release-run-id=<successful-required-release-run-id> \
  -f macos-run-id=<macos-build-run-id> \
  -f macos-target=aarch64-apple-darwin
```

Use `x86_64-apple-darwin` for Intel Macs. The publisher verifies the Mac job,
repository, tag, and source SHA against the required release. The other Mac
architecture may still be queued or fail. This invocation does not republish the
crate, npm package, or tap; it attaches the archive/checksum and uses PyPI OIDC for
the new wheel. No Mac job or optional publication can block the required release.

When hosted Macs remain unavailable, validate the exact commit locally using
`cargo test --locked --all-targets` and strict Clippy. To prepare local Mac files:

```sh
bash .github/scripts/package-macos.sh aarch64-apple-darwin
maturin build --profile dist --locked --target aarch64-apple-darwin --out target/macos-upload
```

Smoke-test the installed wheel and archive executable, record the source SHA and
checksums, and attach validated archives manually to the draft/release. Locally
built wheels require a separate reviewed publication; do not pretend they came
from a hosted OIDC build or pass a different run's ID. Mac source installation
remains available if neither hosted nor locally supplied binaries are present.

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

Pull requests run the required test/packaging checks and a distribution plan,
not the full release matrix. CI also verifies `cargo package` and runs the
publisher's eligibility tests, including optional Mac-source/job validation:

```sh
node --test .github/scripts/verify-release.test.cjs
```

Tests cover rejection of PRs, forks, failed/cancelled runs, branch pushes, moved
tags, mismatched versions, commits outside the default branch, and prereleases.
Actual OIDC exchange and tap writes require registry/App setup and are not
performed by PR validation.

The release workflow is generated from `dist-workspace.toml`. Install the pinned
cargo-dist version and regenerate it after changing distribution configuration:

```sh
cargo install cargo-dist --locked --version 0.33.1
dist generate
dist generate --check
dist plan
```

Version 0.33.1 is pinned because 0.34.0 generates invalid reusable-workflow paths.
Do not edit the generated workflow by hand.

### Updating Actions dependencies

Workflow files use readable release tags. Their exact commits, source repository
identities, and transitive action dependencies are recorded in the generated
`.github/workflows/actions.lock`. CI verifies the lockfile against upstream.

After changing any workflow dependency, regenerate both the release workflow
(if its configuration changed) and the Actions lockfile:

```sh
gh extension install github/gh-actions-lock
dist generate
gh actions-lock
dist generate --check
gh actions-lock --verify
```

Commit workflow and lockfile changes together. Review changed commits and source
repository identities; never edit the lockfile by hand. Use
`gh actions-lock --verify-local` for an offline coverage check. To intentionally
advance a moving ref such as `dtolnay/rust-toolchain@stable`, review upstream and
run `gh actions-lock --relock`.

The verifier reports warnings for cargo-dist's runtime-selected container and
PyPA's generated local Docker action. The lockfile cannot inspect those dynamic
inputs or pin container images; it does lock the PyPA action and its declared
remote action dependency.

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
