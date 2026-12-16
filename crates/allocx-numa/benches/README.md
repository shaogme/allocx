# NUMA placement suite

Run on Linux via the [workspace controller](../../../docs/benchmarks/README.md).
The target is `numa_ops`, variant `placement`, no Cargo features.
Each invocation needs a fresh output path outside the checkout.

```sh
out=$(mktemp -d)
python3 scripts/bench.py run -p allocx-numa --part native --size smoke --out "$out/native"
python3 scripts/bench.py verify --input "$out/native"
```

- **native** (default): `numa.default.first-touch.v1` and `numa.default.read.v1`
  time the inherited OS policy, not necessarily a local allocation. The six
  `numa.native.*.v1` metrics cases independently exercise Default (strict),
  LocalAtFault, Preferred, Bind, Interleave and Preferred at the largest
  representable node ID (4095). Non-default policies use BestEffort. The
  requested target defaults to 0; override it with `--param target-node=N`.
  Bind and Interleave use a singleton mask to exercise policy setup, not
  cross-node striping. The high-node probe exposes fallback on typical
  hosts; it does not assume a rejection. Each lease probes the first page.
- **remote** (real hardware): supply `--cpu C --param reader-node=R --param
  target-node=T`. The pinned CPU must belong to R, and R and T must differ.
  `numa.remote.{first-touch,read,placement}.v1` require strict Bind(T) and
  actual observation of T on **every** page in each trial. Fail rather than
  timing an unverified remote path. Node parameters are integers 0..4095.
- **guest**: CI uses `scripts/bench.py numa-guest` to run each direction
  under external `numactl --physcpubind=C --membind=T`. The
  `numa.guest.remote-read.v1` case inherits that policy via strict Default;
  it cannot silently fix a broken launch by installing its own Bind.
  Use `--part guest --size smoke --lanes metrics --seed 1` with the same
  CPU and node arguments. The same strict CPU and per-page observation
  checks apply. This is functional evidence only, **not** a timing lane.

## Denominators and evidence

`smoke` uses 1 MiB, `small` 128 MiB; `--items N` selects N native pages
(1 page to 128 MiB). No full gate. Every iteration starts with a fresh
flat VM reservation, installs policy, activates one whole lease and writes
one alternating seed-derived marker per page. Returning the lease must
leave the pages CommittedFree; closing must release the reservation.
Committed bytes are not RSS. Fresh reservations do not imply cold CPU caches.

Absolute time spans exclude VM work, policy, placement queries, validation
and release. First touch counts pages written. Reads happen after filling the
entire range and querying placement; four passes each load one byte per
64-byte stride. The denominator is **byte loads**, not bytes of memory
traffic. The expected checksum is computed analytically from the seed and
page count. Cache hits and kernel page migration remain possible: node
queries are snapshots, not proof that every load crossed a NUMA link.

Each metrics case records five independent reservations per seed after
preflight. Join by case, seed and `index` (1..5). Policy codes follow the [NUMA contract](../../../docs/spec/numa.md): Default/LocalAtFault/Preferred/Bind/Interleave = 0/1/2/3/4;
`placement_result` = 0 accepted or 1 degraded; only degraded trials have
`degradation_reason` = 1 unsupported backend or 2 backend rejected.
`first-touch` records page size and count separately from `read` or
`remote-read` loads/checksum. Native missing observations have an empty
value, status `unsupported` and reason, never a synthetic node 0. For strict
paths, `target_node`, `reader_node` and `observed_node` share the
`remote-read` stage. The observed ID comes from the query, emitted only
when all pages agree. A query failure or mismatch fails the run.
