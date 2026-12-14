# Publishing swarmtop

## One-time setup

The release workflow publishes GitHub release downloads and installers, a Cargo
crate, Python wheels and a source distribution, an npm installer package, and a
Homebrew formula. No registry is published by a pull request.

Configure these repository secrets in `jafreck/swarmtop` before the first release:

| Secret | Purpose |
|---|---|
| `CARGO_REGISTRY_TOKEN` | crates.io token with permission to publish `swarmtop` |
| `NPM_TOKEN` | npm granular token with package write access and permission to publish from CI (bypass 2FA) |
| `HOMEBREW_TAP_TOKEN` | Fine-grained GitHub token with Contents read/write on `jafreck/homebrew-tap` |
| `PYPI_API_TOKEN` | PyPI API token; scope it to `swarmtop` after the initial publication |

The normal `GITHUB_TOKEN` cannot push to a different repository. The Homebrew tap
must exist, have a default branch, and permit the token to push.

Create the GitHub environment `pypi`, restrict it to release tags, and optionally
require maintainer approval. PyPI uses a token because the publishing action
[does not support trusted publishing inside reusable workflows](https://github.com/pypa/gh-action-pypi-publish#trusted-publishing).
Verify registry ownership/name availability before releasing. If npm requires a
bootstrap publication, publish the generated tarball with an authenticated
maintainer account, then scope the CI token to `swarmtop`. Rotate expiring tokens.

## Cutting a release

1. Update `package.version` in `Cargo.toml` and run `cargo check` to update
   `Cargo.lock`. Python and npm versions are derived from the Cargo version.
2. Merge the version change after CI passes.
3. Tag that commit and push the tag:

   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```

Use the actual version, and do not move an already published tag. The release
planner rejects tags that do not match the package version.

The release workflow runs the normal CI checks alongside builds and gates
publication on their success. Archives and installers cover macOS/Linux (x86-64
and ARM64) and Windows (x86-64). Maturin builds
portable manylinux wheels, macOS/Windows wheels, and a source distribution, then
smoke-tests each installed wheel. Only stable tag pushes publish registries and
update the tap; prerelease tags produce GitHub prereleases only.

Registry publication is not atomic. If a job fails after another registry has
accepted a version, do not overwrite that version or rerun successful publishing
jobs. Fix the issue and rerun only failed jobs, or release a new version.

## Validating changes

Pull requests build all archives, installers, and Python distributions as workflow
artifacts without publishing. CI also verifies `cargo package`.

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
