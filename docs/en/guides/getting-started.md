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
