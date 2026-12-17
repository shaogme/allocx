# allocx-stats：数清穿过这一层的调用

`no_std` 生产叶包，可直接依赖。默认只依赖 `allocx-core`。未禁止发布，排除 `benches/**`，没有据此认定已发布或独立解包可用。表内从 `allocx_stats` 根查找；门面 `stats` 导出 `allocx::stats`。

**H** = ptr 原子且为 Linux x86/x86_64/aarch64、Android aarch64 或 Windows x86_64。**A** = `atomic` + H，依赖 `allocx-observe`；**L** = `quota-lanes` + H，另启 A 与 `allocx-quota/sharded`。对应门面开关为 `atomic-stats`、`quota-stats-lanes`。`inspect-ext` 转给 Core，门面只弱转发。这些开关不能从有原子指令或有底层分配器推断出来。

## 接口与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `AccessSnapshot / Stats::with_access_tracking / AtomicStats / StatsLane` | 原子端点另需 atomic-stats | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：默认只记精确请求，透明转发上限。Stats<A, 1> 另列访问量、余量与峰值。仅观测，不作授权或准入。 | present | exported | experimental | GRANT,GRANT-MIRI | STATS-BOUNDARY,STATS-PEAK | SAFE-STATS |
| T01 | `Stats<A>::new / inner` | 默认；A: Release | Cell 记录本层变化，本身非 Sync。inner 返回共享引用；绕过包装器的调用不入账，不能据此错层交还。 | present | exported | unspecified | Base,Local | STATS-BOUNDARY,C5 | SAFE-STATS |
| T02 | `Stats: Allocate / Release` | 默认 | 仅成功随请求增减 live；最终申请错误一次计失败总量，每种类别至多一次。统一伸缩失败另计，旧块不变。 | present | exported | unspecified | Ops,Local | STATS-BOUNDARY,STATS-FAILURES | SAFE-STATS |
| T03 | `Stats: InPlaceResize` | A: InPlaceResize | 成功调差额；失败独立计数，不改旧请求。 | present | exported | unspecified | Ops,Local | STATS-FAILURES | SAFE-STATS |
| T04 | `Stats: Trim` | A: Trim | 独占转发；含部分进度的错误仍记一次，保留原报告。 | present | exported | unspecified | Ops | STATS-FAILURES | SAFE-STATS |
| T05 | `Stats: Inspect` | A: Release + Inspect | MemoryStats 汇总含失败与峰值；另写 7 种错误和 3 种操作失败计数，截断不抹去节点饱和状态。 | present | exported | unspecified | LocalTree,Local | INSPECT-TREE,INSPECT-VALUES,STATS-FAILURES | SAFE-STATS |
| T06 | `AtomicStats<A,N=1>::try_new / lane / StatsInitError::into_inner` | A；下游须 Release，共享另须 Sync | 显式选 PeakMode；零片返原分配器。根使用片 0；lane 越界 None，只选择外层片。 | present | exported | unspecified | Gate,Root,Parallel | STATS-LANES | SAFE-STATS |
| T07 | `PeakMode::{Off,Exact}` | A | 枚举默认 Off，不提供峰值。Exact 从本次原子提交值更新高水位，溢出粘住；不是各片峰值和。 | present | exported | unspecified | Peak,PeakModel | STATS-PEAK | SAFE-STATS |
| T08 | `AtomicStats<ShardedQuota<A,N,E>,N>::quota_lane` | L | 同时选择两层同编号 lane，越界 None；E=0 与显式 E=1 均支持。它不选择物理片，两层仍然分别读。 | present | exported | unspecified | Gate,Root,Pair,PairAccess | STATS-LANES,OBSERVE-VALIDATE | SAFE-STATS |
| T09 | `AtomicStats / StatsLane: Allocate / Release` | A | 同一根跨片可归还。记录净变化的模余数而非每片活量。伸缩失败和最终分配失败分开。 | present | exported | unspecified | Atom,Count,Parallel,Pair | STATS-BOUNDARY,STATS-LANES,STATS-FAILURES | SAFE-STATS |
| T10 | `AtomicStats / StatsLane: InPlaceResize` | A；下游 InPlaceResize | 成功按大小差调整，失败原值与本层活账不变，记录原地失败。 | present | exported | unspecified | Atom,Parallel | STATS-FAILURES | SAFE-STATS |
| T11 | `AtomicStats: Trim` | A；下游 Trim | 仅根独占，失败归第 0 片，不改变活账。 | present | exported | unspecified | Atom,Parallel | STATS-FAILURES | SAFE-STATS |
| T12 | `AtomicStats::try_snapshot / SnapshotError` | A | 只试一次；Busy、Disabled 不提供数值；不把单个模余数解释为 live。 | present | exported | unspecified | Root,Count,Busy | OBSERVE-VALIDATE,OBSERVE-UNAVAILABLE | SAFE-STATS |
| T13 | `AtomicStats::snapshot_mut / AtomicSnapshot` | A；独占捕获 | 重置探针并直接返回副本。可读 stats、三类操作失败；failed_category 对合并或未知标志返回 None。 | present | exported | unspecified | Root,Count,Parallel | OBSERVE-UNAVAILABLE,STATS-FAILURES | SAFE-STATS |
| T14 | `AtomicStats / StatsLane: Inspect` | A；下游 Inspect | 复用一次根统计读取，失败时动态字段缺失、snapshot_available 为 0；节点可写则仍访问子树。 | present | exported | unspecified | Tree,Busy | INSPECT-VALUES,OBSERVE-UNAVAILABLE | SAFE-STATS |
| T15 | `diag::SNAPSHOT` | inspect-ext | 静态描述符 `allocx-stats::snapshot`，Category/Code/Scalar/Current。仅有名字不表示存在样本。 | present | exported | unspecified | Def | INSPECT-DETAIL | SAFE-STATS |
| T16 | `AtomicStats / StatsLane → diag::SNAPSHOT` | A + inspect-ext；下游 Inspect | 成功 Exact(1)，不可用给原因；窗口 Node，不给子树共同快照。 | present | exported | unspecified | Tree,Busy | INSPECT-DETAIL,INSPECT-COST,OBSERVE-UNAVAILABLE | SAFE-STATS |
| T17 | `AtomicStats / StatsLane / AtomicSnapshot / SnapshotError` | 无 atomic 或非 H | 并发类型不导出，基本 Stats 仍可用。 | present | not-exported | unspecified | Gate | STATS-LANES | SAFE-STATS |
| T18 | `AtomicStats::quota_lane` | A，未启 quota-lanes | 仍可选普通统计片；无配额联动方法。 | present | not-exported | unspecified | Gate,Root | STATS-LANES | SAFE-STATS |
| T19 | `StatsLane: Trim` | A | 借用句柄不提供根的独占维护能力。 | absent | not-exported | n/a | Atom | STATS-LANES | n/a |

## 可复核证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| Gate | `crates/allocx-stats/Cargo.toml:12-28`、`crates/allocx-stats/src/lib.rs:5-31`、`crates/allocx/Cargo.toml:49-79` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Base | `crates/allocx-stats/src/lib.rs:105-109`、`crates/allocx-stats/src/lib.rs:208-221` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Ops | `crates/allocx-stats/src/lib.rs:223-329` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| LocalTree | `crates/allocx-stats/src/lib.rs:42-83`、`crates/allocx-stats/src/lib.rs:331-374` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Root | `crates/allocx-stats/src/atomic.rs:98-122`、`crates/allocx-stats/src/atomic.rs:337-406` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Peak | `crates/allocx-stats/src/atomic.rs:43-53`、`crates/allocx-stats/src/atomic.rs:240-277` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Count | `crates/allocx-stats/src/atomic.rs:132-170`、`crates/allocx-stats/src/atomic.rs:281-325` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Atom | `crates/allocx-stats/src/atomic.rs:408-536` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Tree | `crates/allocx-stats/src/atomic.rs:538-579` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Def | `crates/allocx-stats/src/lib.rs:476-490` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Local | `crates/allocx-stats/tests/stats.rs:53` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-stats --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| PeakModel | `crates/allocx-stats/src/atomic.rs:582` | model | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-stats --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Parallel | `crates/allocx-stats/tests/atomic.rs:136` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-stats --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Busy | `crates/allocx-stats/tests/atomic.rs:197` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-stats --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| PairAccess | `crates/allocx/tests/sharded_access/handoff.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test sharded_access` | 86658d507c1285326a613ede8890c8f211d9448f | pass |
| Pair | `crates/allocx/tests/accounting.rs:125` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx --all-features --test accounting --test composition --test layered_budgets` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本包共 7 个单元用例（含两个峰值 Loom 模型）及 8 个集成用例通过。门面另跑了共享额度与统计联动。即便联动句柄能让两层选中同一片，`try_snapshot` 成功也只证明[单次读取的共同窗口](../spec/inspection.md#OBSERVE-VALIDATE)，不是两个节点的联合事务。

本页安全列如列出 `SAFE-STATS`，指[组件论证与缺口](../safety/accounting.md#SAFE-STATS)，不是单项安全签收。
