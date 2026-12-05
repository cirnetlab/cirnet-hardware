# Build and start

[Tiếng Việt](../../vi/guides/getting-started.md)

Place cirnet-contracts alongside this checkout and build the Rust binary with cargo build --locked --bin cirnet-hardware. Build the C++ worker from cirnet-simulator. Set CIRNET_CONTRACTS_ROOT to the Contracts root, CIRNET_SIM_CPP_WORKER to the absolute path of the worker and CIRNET_SIM_CPP_WORKER_SHA256 to its SHA-256 digest.

Run cirnet-hardware --listen 127.0.0.1:50051. On Unix, a local socket is also available. Configure Remote to use the same local endpoint. See [verification](../contributing/verification.md) for the regression suite.

For native CircuitGraph 1.3 execution, set `CIRNET_SIM_NATIVE_BINDINGS` to the
absolute path of an operator-reviewed [version 1 binding file](../../../tests/rpc/fixtures/native-model-bindings.json)
and `CIRNET_SIM_NATIVE_BINDINGS_SHA256` to its lowercase SHA-256. Each record
maps a pinned component variant to an existing Simulator model. Its `ports`
object maps model pin names to authored port IDs. Preserve the binding bytes
with the selected station, worker and catalog artifacts. Both execution and
preview resolve authored instances through these bindings.

## Opt in to the NHSPICE candidate

Use the candidate from a Hardware source build for the virtual educational
74HC08 fixture. Select an NHSPICE worker built with model support, its sibling
native library, `digital.cm`, and the exact
[educational model package 1.0.0](https://github.com/cirnetlab/cirnet-models-library/tree/dcb23cf1f5577eec571693a6913f43e98c0da511/packages/nhspice-educational/1.0.0).
Obtain these artifacts separately and use the SHA-256 values from the reviewed
artifact selection.

Keep `CIRNET_CONTRACTS_ROOT` set and configure the following environment
variables before starting Hardware with the same listen command above.

| Variable | Value |
| --- | --- |
| `CIRNET_SIMULATION_BACKEND` | `nhspice-candidate` |
| `CIRNET_NHSPICE_WORKER` | Absolute path to the selected `nhspice-worker` executable. |
| `CIRNET_NHSPICE_WORKER_SHA256` | SHA-256 of that executable. |
| `CIRNET_NHSPICE_NATIVE` | Absolute path to `ngspice.dll` on Windows or `libngspice.so.0` on Linux, in the worker directory. |
| `CIRNET_NHSPICE_NATIVE_SHA256` | SHA-256 of that library. |
| `CIRNET_NHSPICE_MODELS` | Absolute path to the model package directory containing `catalog.json`, `bindings.json`, and `models/`. |
| `CIRNET_NHSPICE_CATALOG_SHA256` | Lowercase SHA-256 of `catalog.json`. |
| `CIRNET_NHSPICE_BINDINGS_SHA256` | Lowercase SHA-256 of `bindings.json`. |
| `CIRNET_NHSPICE_CODE_MODEL` | Absolute path to the selected `digital.cm` file. |
| `CIRNET_NHSPICE_CODE_MODEL_SHA256` | SHA-256 of that code model. |

The candidate accepts the exact educational HC08 identity with static inputs
and explicit 5 V supply and ground in the fixture. The virtual station captures
the HC08 output as NCAP1 digital events. Packaged distribution, production OS
isolation, and selection from authored project libraries remain open. Restore
the default CNP route by clearing `CIRNET_SIMULATION_BACKEND` or setting it to
`cpp` and selecting the C++ worker described above.
