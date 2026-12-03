# rig-contrib-testkit

Test helpers shared by the rig-contrib crates. It is never published (`publish = false`).

A crate uses it as a path-only dev-dependency, with no version:

```toml
[dev-dependencies]
rig-contrib-testkit = { path = "../rig-contrib-testkit" }
```

`cargo publish` strips path-only dev-dependencies from the packaged manifest, so published crates do not depend on it.

- `server`: `bind_loopback`, `serve`, `serve_listener` and `serve_with_url` bind on 127.0.0.1 port 0.
- `model`: `text_turn` and `scripted_model` script `rig_core::test_utils::MockCompletionModel` turns.
- `guard`: `assert_bearer_guard`, `assert_host_guard` and `assert_body_limit` check the refusals (401, 403, 413) of a server configured with that guard.

Add a helper here only when two or more crates need the same code. Keep crate-specific request shapes in the crate.
