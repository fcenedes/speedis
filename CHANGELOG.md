# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Ported Speedis and its demo origin to Rust, Axum, and Tokio on `main`.
- Kept RedisJSON cache keys and the legacy cache entry layout for UTF-8 responses.
- Replaced the Node.js application and mock images with native Rust binaries.

### Added

- Repeatable load tests against JavaScript release 2.6.1 on `dev`.

## [2.6.1] - 2026-10-29

Upgrade dependencies

