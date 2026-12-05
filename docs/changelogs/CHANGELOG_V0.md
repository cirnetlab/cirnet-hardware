# CIRNET Hardware version 0 changelog

[Changelog index](README.md)

## Unreleased

### Fixed

- Generate Windows RPC test bindings from the canonical schema in the pinned Contracts checkout.

### Added

- Add provisional NCAP3 capture from real CSEP channels and replace Station's digital event sort with a bounded per-channel merge.

- Resolve authored HC08 and DC supply nets and observe loaded electrical terminals in the opt-in NHSPICE Station. Add typed CSEP voltage and current channels for OP, DC, linear AC and transient jobs.

- Compile canonical CircuitGraph 1.3 assembly connections and explicit board nodes into the existing bounded DC Simulator plan.

- Bind revision-pinned native components and ports to existing virtual digital models using a digest-verified station configuration.
- Compile validated CircuitGraph 1.3 scalar digital nets with selected catalog model IDs for virtual station execution.
- Add an opt-in NHSPICE candidate for the virtual educational 74HC08 fixture,
  with hash-pinned artifacts and NCAP1 digital capture. The C++ CNP backend
  remains the default.

### Changed

- Use revision-bound CircuitGraph 1.3 for Configure and Preview. Remove the historical graph compiler and verify native digital and DC behavior with the existing C++ worker.
- Standardize English major-version changelog navigation.

## v0.3.0-dev.1 — Development

This is a development version used in the Windows x64 Native Candidate workflow. The available Git tags and GitHub Releases provide no publication date for this version.

### Changed

- Co-locate private RPC field projections with the handlers and document the service, station and Simulator module ownership.
- Align repository references with the canonical CIRNET names.
- Migrate the native Rust service, private Preview definition and tests into conventional Cargo paths.
- Build against Contracts Next and verify the Simulator Next worker digest at the runtime boundary.
- Preserve local Hardware RPC 2.0, station lifecycle and protected Stop behavior.
- Reference CIRNET Lab-First for the station safety boundary.
- Run Windows component CI on master pushes with pinned private dependencies.
- Report the exact private dependency permissions required by Hardware CI.
- Verify plan and capture isolation, malformed NCAP evidence and worker digest rejection.
- Verify native Hardware RPC with the selected Contracts schema, checked-in reference replies and C++ worker.
- Documented a single owned verification session for Cargo, generated RPC bindings, fixtures and pytest output.

### Fixed

- Compile the stale-generation RPC test worker before pytest on Windows CI.

**Sources**

- [Version manifest](../../Cargo.toml)
- [Native implementation baseline](https://github.com/cirnetlab/cirnet-hardware/commit/2288cc44233b537752fb40d251e7b01d51004337)
- [Latest source milestone recorded here](https://github.com/cirnetlab/cirnet-hardware/commit/15056907c680989223daafc964a5500be5fa4eaa)
- [Earlier version index placeholder](https://github.com/cirnetlab/cirnet-hardware/blob/13a5888de6bc35a52f1117768483024e8a1b114a/docs/changelogs/CHANGELOG_V0.md)
