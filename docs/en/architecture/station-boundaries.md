# Station and safety boundaries

English · [Tiếng Việt](../../vi/architecture/station-boundaries.md)

[Documentation index](../index.md)

The 0.3.0-dev.1 service implements local Hardware RPC and supervises a
SHA-256-verified C++ Simulator worker. It exposes virtual stations.
[Verification](../contributing/verification.md)

| Owner | Boundary |
| --- | --- |
| Hardware | Local-only Hardware RPC 2.0, station lifecycle, Simulator worker supervision, guarded Start, safe Stop and private FPGA transport. Hardware reports failed cleanup so Remote can quarantine the lease while the station remains fenced. |
| Remote | Web API, authentication and authorization, durable leases, quarantine and capture persistence. Remote releases a lease only after accepted safe cleanup. |
| Simulator, Contracts and FPGA | Simulator owns electrical models and private CNP1/CNP2 framing. Contracts owns canonical RPC and logical schemas. FPGA owns RTL and board qualification. |

Use the [Lab-First Architecture](https://github.com/cirnetlab/cirnet-rules/blob/master/docs/tai-lieu-kien-tuc-he-thong/cirnet-architecture-lab-first-en.md) for system safety and the [Remote physical safety contract](https://github.com/cirnetlab/cirnet-remote/blob/master/docs/en/architecture/physical-lab-safety-contract.md) for the application-to-station requirements.

## Source layout

| Path | Responsibility |
| --- | --- |
| [`src/main.rs`](../../../src/main.rs) | Starts and shuts down the local service. |
| [`src/rpc.rs`](../../../src/rpc.rs), [`src/rpc/`](../../../src/rpc) | Expose Hardware RPC and private Preview. Request field projections and Start ingress coordination live with the RPC handlers. |
| [`src/station.rs`](../../../src/station.rs), [`src/station/`](../../../src/station) | Own station sessions, safety gates and supervised job cleanup. |
| [`src/simulator.rs`](../../../src/simulator.rs), [`src/simulator/`](../../../src/simulator) | Compile virtual plans, project bounded DC, encode CNP frames and supervise worker processes. |
| [`proto/preview.proto`](../../../proto/preview.proto), [`tests/rpc/`](../../../tests/rpc) | Define the private Preview interface and check service behavior across the RPC boundary. |

## Station behavior

The opt-in NHSPICE candidate accepts the pinned `cirnet-standard` r1 HC08 and DC supply identities. It resolves the source and its return from the authored nets. The logic analyzer derives HC08 levels from the output terminal voltage and supply rail. The educational model can include the selected LED, resistor and capacitor loads. Station publishes canonical NCAP1 after the worker reports success and exits.

The Phase 03 canonical compiler resolves trusted native component bindings
and explicit assembly bonds before reusing the existing bounded DC and
digital plan builder. Board contacts meet only at declared nodes. A
component-to-contact link names both endpoints. This path serves simulated
preview and execution. Physical station safety still uses observed topology
and independent authorization.

| Station | Current behavior |
| --- | --- |
| Virtual | Each experiment has an independent session. The `cpp` backend uses supervised native workers selected by SHA-256. It exposes four Logic Analyzer channels and zero Scope or Generator channels. `ngspice` reports unavailable. |
| Physical | Missing driver reports `OFFLINE` or unavailable, zero slots and channels, and `hardware_applied=false`. Serial and USB-SPI remain placeholder adapters. |

The CSEP capture adapter can write original typed observations into a provisional NCAP3 destination. The Station's current NCAP1 reply uses per-channel temporary streams and a bounded merge after successful worker completion. This keeps native ordering across nanosecond projection.

For a qualified physical station, Start requires authorization, a fresh safe result, an executable plan for the exact station and experiment, and hardware evidence of protection and resource coverage. Bind endpoints to observed topology before applying infrastructure routing. The Physical Compiler preserves the student’s ICs and wiring. Guarded power and capture may follow only under the matching hardware permits. Safety, topology and functional correctness are separate decisions. An unknown component or a topology mismatch alone does not determine electrical safety.

Digital NCAP bytes travel in `OperationReply.capture_payload`. The accompanying `result_json` contains metadata. Software tests, test drivers and RTL simulation do not certify electrical protection, a hardware ABI, real acquisition or timing.

`ConfigureVirtualCircuit` and private Preview accept CircuitGraph 1.3 with
native project provenance. Hardware validates the exchange with the selected
Contracts DTO and compiles scalar digital and clock nets or explicit assembly
connections into the existing CNP plan. Requests with CircuitGraph 1.0–1.2
are rejected.
The binding covers the exact library ID, version and resource SHA-256,
component ID and revision, variant, and a one-to-one port map. Runtime signal
names use the authored instance and port IDs, with `.` reserved as the separator.

Supported settings include switch `state`, declared boolean contact controls,
initial levels for isolated scalar inputs, gate `delay` and clock `frequency`.
Timing uses exact whole nanoseconds. Configuration uses the
[build and start guide](../guides/getting-started.md). Hardware returns
`UNEXECUTABLE` with a private diagnostic for an unknown native binding or
unsupported graph feature. Preview can report `UNSUPPORTED` for a bound
physical part outside the bounded DC model. Authored memory execution and
multiple digital drivers remain unavailable.

On Windows, the native service starts one hash-verified worker for the
dedicated preview lane and checks an empty CNP exchange before reporting
readiness. This prepares the preview validators and private pipes. Run
workers occupy a separate pool, and supervised shutdown retires both pools.

The private `cirnet.hardware.internal.v1.SimulatorPreview` endpoint has its
own version. `Describe` advertises integer `1` and `Preview` carries graph
and result JSON as protobuf bytes. Remote reports `HARDWARE_UNAVAILABLE` for
physical preview when `Describe` returns `UNIMPLEMENTED`. A different advertised
version or a missing `Preview` after successful negotiation is a protocol
error. Hardware uses CNP1 for digital worker frames and CNP2 for plans with a
DC projection. Worker validation checks the echoed tag, request ID and
generation. Release verification exercises digital NCAP parity and powered DC
on the selected worker digest.
[Private Preview definition](../../../proto/preview.proto) · [Worker parity suite](../../../tests/simulator_parity.rs)

Native Start rejects excess work immediately, leaving RPC
threads for Stop and reset. Both invalidate pending generations. For a native
job in flight, safe acknowledgement waits for confirmed cancellation and
cleanup. Hardware rejects the acknowledgement if it cannot confirm cleanup,
leaving the owner fenced so Remote can quarantine the lease.

Rollback stops admission and drains through acknowledged safe cleanup or quarantine before restoring matching Hardware, Contracts and Simulator artifacts and consumer pins. Preserve the database, captures, leases and quarantine. Never replay Start during rollback.
