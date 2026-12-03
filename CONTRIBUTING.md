# Contributing to rig-contrib

These crates extend [Rig](https://github.com/0xPlaygrounds/rig). Bugs in Rig itself go to Rig's tracker. Everything else goes here, with the crate's label.

## Before you start

- Bug fixes and docs: open a PR directly.
- New features: open an issue first, with the proposed API. A short paragraph is enough.
- New crates: open a "New crate" issue first. Say why it is not part of an existing crate or of Rig. Do not claim a `rig-*` name on crates.io; the maintainer publishes.

## Local checks

Run these before you push. They match the `rust` job in CI.

```sh
cargo fmt --all --check
cargo clippy -p <crate> --all-targets -- -D warnings
cargo test -p <crate> --all-features
RUSTDOCFLAGS=-D warnings cargo doc -p <crate> --no-deps --all-features
```

These are similar to CI. CI runs Clippy on the whole workspace, with and without `--all-features`.

## What CI runs

Defined in `.github/workflows/ci.yml`. It runs on pushes to `main`, on pull requests, on manual start and weekly.

| Job | Checks |
|---|---|
| rust | `fmt --check`; Clippy with `-D warnings`, with and without `--all-features`; tests with `--all-features`; docs with warnings as errors |
| latest | Weekly and manual: `cargo update`, then tests |
| feature-combinations | Weekly and manual, non-required: `cargo hack check --each-feature --no-dev-deps --workspace` |
| minimal-versions | Weekly and manual, non-required: `cargo +nightly -Z minimal-versions update`, then `cargo check --workspace --all-features`. A failure here usually means a version floor in `[workspace.dependencies]` is too low; the job pins `lazy_static`, a transitive floor that breaks `sharded-slab` |
| msrv | `cargo check` on Rust 1.97.1 |
| deny | cargo-deny, advisories and licenses (`deny.toml`) |
| semver | cargo-semver-checks against crates.io, on pull requests |
| interop-a2a, interop-mcp, interop-ag-ui | rig-a2a against Strands and a2a-sdk; rig-mcp-server against the MCP Python SDK; rig-ag-ui against the AG-UI TypeScript client. Each job builds its examples with the `.github/actions/rust-interop` composite action, then runs the crate's `interop/run.sh` |
| examples | `ci/examples.sh`: builds the examples once, then runs each `ci/examples/<crate>.sh`, no model calls |
| package | `cargo package --no-verify` for the workspace |

## Crate checklist

Items marked **CI** are enforced by a job above. The others are review rules.

- **CI** The crate is under `crates/` and builds, passes Clippy and its tests, and packages.
- **CI** Public API changes pass cargo-semver-checks (see below).
- Version, edition, rust-version, license and repository come from `[workspace.package]`. `[lints] workspace = true` is set.
- The crate has a `LICENSE` file. For new crates, `README.md` is compiled as a doctest (`#[doc = include_str!("../README.md")]`). rig-web and rig-agentcore-tools do not do this yet.
- `CHANGELOG.md` has `## Unreleased` with "First release." under it.
- Every public type implements `Debug`. Public error enums are `#[non_exhaustive]`, named `<Domain>Error`.
- HTTP servers have a body limit, a run deadline and a concurrency cap, each with a `DEFAULT_*` constant.
- Protocol crates have an interop check against the official SDK, and a keyless example in `ci/examples/<crate>.sh`.
- A crate with keyless examples gets one script, `ci/examples/<crate>.sh`, which the runner picks up by name. No other file lists it.
- A protocol crate with an interop check gets its own job in `ci.yml`, named after the SDK it checks against. Its job calls `.github/actions/rust-interop` with `package: <crate>`, then sets up its runtime (uv for Python, Node for TypeScript) and runs `interop/run.sh`.
- The crate has a label and an owner in `.github/CODEOWNERS`.

## Tests

- Unit tests: most modules use a `tests.rs` file next to them, included with `#[cfg(test)] mod tests;`. A small module may use an inline `mod tests`.
- Integration tests use one binary per crate: `tests/integration/main.rs`, plus one module per topic. A second binary needs a reason in its first line (see `crates/rig-ag-ui/tests/otel.rs`). CI does not check the layout.
- Use `rig_core::test_utils::MockCompletionModel` for model calls. Tests need no keys.
- New live tests are `#[ignore = "live <service>: set <VAR>"]`. Each one checks its variable at the start, prints a `skipped:` line and returns when it is unset (see `crates/rig-agentcore-tools/tests/integration/live.rs`). Run them with `-- --ignored`. CI never runs them. The rig-evals AgentCore live test predates this rule. It is being aligned in the rig-evals Wave 1 PR.
- Shared test helpers (loopback servers, scripted mock models, guard assertions) live in `crates/rig-contrib-testkit`. Add to it when a second crate needs the same helper, and depend on it as a path-only dev-dependency.
- Bind test servers to port 0. Do not sleep to wait for a server or another task. Wait on a signal, or poll with a deadline.

## Examples

- A keyless example runs once from `ci/examples/<crate>.sh`. Write the script with the helpers in `ci/lib.sh` (`serve`, `wait_for`, `stop`, `expect_marker`, `stdio_check`), make the example print a marker line, and let `expect_marker` fail when the marker is missing. `ci/examples.sh` removes model keys and `RIG_MODEL` from the environment before any script runs. Run the whole set with `ci/examples.sh`, or one script with `bash ci/examples/<crate>.sh`, after building with `cargo build --workspace --examples --all-features`.
- Live examples read keys from the environment and never print them. `RIG_MODEL=opencode-go/<model>` uses OpenCode Go with `OPENCODE_GO_API_KEY`. Any other `RIG_MODEL` uses OpenRouter with `OPENROUTER_API_KEY`. `OPENROUTER_MODEL` is read when `RIG_MODEL` is unset (see `crates/rig-agentcore/examples/serve.rs`).

## Versions and breaking changes

- Versions follow Rig's minor. 0.47.x works with Rig 0.47. All crates share one version.
- No breaking change in 0.47.x. That covers public API, defaults, wire output and error kinds. cargo-semver-checks catches public API breaks on every pull request. Defaults, wire output and error kinds are checked in review.
- A breaking change waits for the next minor (0.48). Its issue is listed in #98, with a 0.47.x step first: an opt-in, a deprecation or a warning. Link #98 in the PR. The maintainer adds the `breaking` label and the `0.48` milestone.
- MSRV is 1.97.1 (the workspace `rust-version`). The edition is 2024.

## Changelog

Add a line under `## Unreleased` at the top of the crate's `CHANGELOG.md`. Create the heading if it is missing. Write what changed for a user, not how. The release PR turns the heading into the version.

## Code and prose

See [ARCHITECTURE.md](ARCHITECTURE.md) for code conventions. The workspace Clippy lints deny `unwrap`, `expect`, `panic` and indexing.

- READMEs, rustdoc, comments, commits and PRs use plain prose and short sentences. No emoji.
- Document every public item in one or two sentences.
- Comments explain why, not what. They do not tell history ("now", "was", "PR #", "review"). History goes in the changelog and the commit.
- Commits and PR titles use conventional commits with the crate as scope: `feat(rig-evals): ...`, `fix(rig-a2a): ...`, `docs: ...`, `ci: ...`.

## Releases

A release PR (`chore: release 0.47.N`) bumps `[workspace.package] version`, bumps the `version` of the nine internal crates in `[workspace.dependencies]` to the same number (`ci/check-versions.sh` fails the `package` job when they differ), and turns each `## Unreleased` into `## 0.47.N (date)`. A crate with no changes gets "No changes; released with the other crates." Releases ship only when user-visible changes have merged.

Preparing the PR:

1. On a clean tree, run `ci/release.sh 0.47.N`. It makes the version bumps and CHANGELOG stamps above, runs `cargo update -w --offline` and `ci/check-versions.sh`, and prints a summary. It refuses a dirty tree or a version that is not greater than the current one. It commits nothing.
2. Review the diff, commit it as `chore: release 0.47.N`, and open the PR.

Publishing, once the PR is merged:

- Automated (after the one-time setup below): push the annotated tag `v0.47.N` on the merge commit. `.github/workflows/release.yml` checks that the tag matches the workspace version, runs `ci/check-versions.sh`, gets a crates.io token through trusted publishing, runs `cargo publish --workspace --exclude full-stack-example --exclude rig-contrib-testkit`, and creates the GitHub release. The notes are the nine CHANGELOG sections for the version, or `release-notes/v0.47.N.md` if that file exists.
- Manual (still works, and is the only path until the setup is done): from a clean checkout of the merge commit, run the same `cargo publish --workspace ...` command with a crates.io token, then create the annotated tag `v0.47.N` and the GitHub release from the notes.

The release job runs only on tag pushes, never on pull requests. It does nothing unless the repository variable `TRUSTED_PUBLISHING` is `true`.

One-time setup (maintainer, in this order):

1. On crates.io, open each of the nine published crates (`rig-a2a`, `rig-agentcore`, `rig-agentcore-tools`, `rig-ag-ui`, `rig-evals`, `rig-mcp-server`, `rig-multiagent`, `rig-otel`, `rig-web`) and add a trusted publisher with repository owner `pingedbrain`, repository `rig-contrib`, workflow filename `release.yml`, and no environment. If you add a GitHub environment later, set the same name on the job and on each trusted publisher.
2. In the GitHub repository settings, under Secrets and variables, Actions, Variables, set `TRUSTED_PUBLISHING` to `true`.

Set step 2 only after step 1 is done for all nine crates. A tag pushed earlier fails at the crates.io login before anything is published. Until step 2 is done, the manual flow above is the release path.

## Who decides

The maintainer (`@pingedbrain`) merges PRs, publishes releases and owns the list of breaking changes in #98. CODEOWNERS names the maintainer for every path. Per-crate owners can be added there. A disagreement about an API is settled in the issue before code is written.
