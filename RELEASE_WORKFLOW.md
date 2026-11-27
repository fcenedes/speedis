# Rust release workflow

`main` is the Rust branch. `dev` contains the original JavaScript implementation and is also the benchmark baseline.

Before publishing a Rust release, verify the Cargo lockfile and both container targets.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release --bins
docker compose build speedis mocks
```

Point `SPEEDIS_TEST_REDIS` at a disposable RedisJSON instance to exercise the integration test.

```sh
SPEEDIS_TEST_REDIS=redis://127.0.0.1:6379 cargo test --locked -- --include-ignored
```

For a versioned release, update the version in `Cargo.toml` and refresh `Cargo.lock`. Record changes in [CHANGELOG.md](./CHANGELOG.md). Build the `speedis` and `mocks` image targets and tag them in your registry. The benchmark harness includes the exact JavaScript revision and the release build command. [Benchmark](./bench/README.md)
