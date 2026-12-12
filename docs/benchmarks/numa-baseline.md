# NUMA placement baseline

Measured on 2026-12-03 with `cargo bench -p allocx-numa --bench placement`.

## Host and method

- CPU: AMD Ryzen 9 7950X, 1 socket, 16 cores / 32 logical CPUs.
- Topology: one online NUMA node (`node 0`); Linux reports CPUs `0-31` on that node.
- OS: Linux `7.2.13-xanmod1`, x86_64; page size 4096 bytes.
- Compiler: Rust `1.100.1` stable; optimized Cargo bench profile.
- No CPU affinity was set. Both policies were run by the benchmark thread on the same host.
- Each trial reserved and touched 128 MiB. First-touch writes one byte per page. Read scan walks one byte per 64-byte cache line for four passes. The region exceeds the host's 64 MiB L3 cache.
- The benchmark queried the first page with Linux `move_pages`; all ten trials reported node 0.

## Results

| Policy | First-touch time, median (range) | Read scan, median (range) | Observed node |
| --- | ---: | ---: | ---: |
| OS default | 35.215 ms (34.792–42.803 ms) | 20,495.9 MiB/s (19,570.5–22,299.0 MiB/s) | 0 in 5/5 trials |
| Preferred node 0, strict | 41.639 ms (41.561–42.493 ms) | 19,854.9 MiB/s (19,583.2–20,442.9 MiB/s) | 0 in 5/5 trials |

The OS accepted both policies and the placement query observed node 0. Since the host exposes only one NUMA node, this measurement validates real policy installation and placement observation but cannot measure remote-node access or compare local against remote memory. The timings are a small single-host baseline with no CPU pinning; they do not show a performance advantage for either policy.

## Two-node QEMU validation

Measured on 2026-12-03 in the repository's NixOS 26.11 QEMU guest, kernel `6.18.66`, Rust `1.100.1`, with two virtual NUMA nodes, one vCPU per node, and 2 GiB total memory. QEMU used KVM acceleration. Each run allocated and touched 128 MiB with the process CPU pinned to the reader node and the external process memory policy bound to the other node. Linux `move_pages` observed the requested memory node in all 5 trials in each direction.

| Memory node | Reader node | First-touch median (range) | Read scan median (range) | Placement query |
| --- | ---: | ---: | ---: | --- |
| 0 | 1 | 45.527 ms (44.981–47.762 ms) | 20,255.0 MiB/s (18,126.6–20,717.6 MiB/s) | node 0 in 5/5 trials |
| 1 | 0 | 45.184 ms (44.877–49.003 ms) | 20,878.0 MiB/s (19,262.6–21,359.9 MiB/s) | node 1 in 5/5 trials |

This run validates placement observation and remote-read execution across the guest's virtual topology. It is not a measurement of physical NUMA locality, and it does not replace a native multi-node hardware benchmark. The benchmark requested `Default`; the external `numactl` policy selected each memory node.

Query failures are reported as unavailable by the library rather than inferred from the requested policy. Do not make physical cross-node performance claims from the QEMU timings.
