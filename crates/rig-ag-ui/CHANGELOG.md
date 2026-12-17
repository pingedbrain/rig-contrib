# Changelog

Versions follow Rig's: rig-ag-ui 0.47.x works with Rig 0.47.

## Unreleased

- Internal: the concurrency-limit test no longer drops its first response early, which made it flaky. No API or behaviour change.

## 0.47.14 (2026-12-03)

- Internal: run split into steps; no API or behaviour change.

## 0.47.13 (2026-12-03)

- Internal: the run span continues the caller's trace through rig-otel's shared helper. Nothing user-visible changes.

## 0.47.12 (2026-12-02)

- Fix: each dropped frontend tool is logged once per run, not twice.
- Docs: the README says what a backend tool call left open by a failed or cancelled run gets.

## 0.47.11 (2026-12-01)

- No changes; released with the other crates.

## 0.47.10 (2026-12-01)

- No changes; released with the other crates.

## 0.47.9 (2026-12-01)

- First release.
