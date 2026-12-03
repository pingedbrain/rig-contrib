## What and why

<!-- One or two sentences. Link the issue: "Closes #N". -->

## How it was checked

<!-- Tests added or changed. For live checks: the model or service used. Never paste keys. -->

## Checklist

- [ ] The title is a conventional commit with the crate as scope: `feat(rig-a2a): ...`
- [ ] `cargo fmt`, Clippy with `-D warnings`, tests and docs pass for the crate, with `--all-features`.
- [ ] A line under `## Unreleased` in the crate's CHANGELOG.md (not needed for CI- or test-only changes).
- [ ] No breaking change. If there is one, it is listed in #98 with a 0.47.x step first, and this PR links #98.
- [ ] New public items are documented. New defaults have a `DEFAULT_*` constant. New public error enums are `#[non_exhaustive]`.
- [ ] Nothing new can print a secret (`Debug`, logs, spans, or error text sent to a model or caller).
- [ ] Tests use the crate's one integration binary. Live tests are `#[ignore]` and gated by an environment variable.
- [ ] A new keyless example is added to `ci/examples/<crate>.sh`.
