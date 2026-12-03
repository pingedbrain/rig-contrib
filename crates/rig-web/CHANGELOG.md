# Changelog

Versions follow Rig's: rig-web 0.47.x works with Rig 0.47.

## 0.47.14 (2026-12-03)

- No changes; released with the other crates.

## 0.47.13 (2026-12-03)

- No changes; released with the other crates.

## 0.47.12 (2026-12-02)

- Fixed: a failed HTML-to-Markdown conversion returns `WebError::Extract` instead of an empty page with status 200.
- Fixed: `Client` errors map to `other`, and a missing search key maps to `provider`, instead of `network` and `invalid_args`.
- Added `#[must_use]` to the `WebFetchBuilder` setters and `WebFetch::builder()`.
- Compiled the README code blocks as doctests.
- `resolve_for_tests` is documented as a test seam that disables the guard for its host.

## 0.47.11 (2026-12-01)

- No changes; released with the other crates.

## 0.47.10 (2026-12-01)

- First release.
