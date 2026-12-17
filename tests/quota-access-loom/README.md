# Sharded access accounting under Loom

Run `cargo test --locked --offline --manifest-path tests/quota-access-loom/Cargo.toml -p allocx-quota-access-model --lib sharded::access::models`. The library paths select the actual Quota and Observe sources. Only this unpublished test workspace compiles Observe as a dependency with its Loom atomics: ordinary `cargo test -p allocx-quota` instruments the gate and the request/access ledgers, **not** the dependency's observation words.

Each model has two lanes and two threads, with preemption bound 2 (3 for the impossible-minimum counterexample), 1,000 branches per execution and no iteration/time cap by default. Run without externally set `LOOM_*` limits. This is bounded exploration, not a proof for arbitrary lane counts, preemptions, clients or untrusted backends. Native scoped-thread and Miri handoffs complement it with actual payloads and provenance.
