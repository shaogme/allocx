# allocx-shard：同一根上分配，归还只认原片

`no_std` 生产叶包，可直接依赖，默认仅 `allocx-core`。未禁止发布，`benches/**` 排除在归档外；不是已发布或打包验证。下表以 `allocx_shard` 为根；门面 `sharded-allocator` 导出 `allocx::shard`。所有模式均遵守[同根边界](../spec/sharding.md#SHARD-ROOT)。

- **W**：默认 `Windows<N>`。**D**：`owner-table`，门面 `shard-owner-table`，独立启用 `allocx-sync/parking-mutex`；动态目录为实验路径。**F**：`pools`，门面 `sharded-pools`，另需 Buddy、Buffer、Slab 与同一锁特性，构造结果使用 W，不隐含 D。
- D 和 F 都要求 **L**：64 位小端、空 ABI、ptr 与 32 位原子，且为 Linux x86_64/aarch64 GNU 或 musl、Android aarch64 空 env、Windows PC x86_64 MSVC 或 GNU。以[锁的实际目标门](../../crates/allocx-sync/src/lib.rs#L16-L37)为准。`inspect-ext` 直接启 Core，弱转发给已选的 Buddy、Slab、Sync，不引入 D 或 F。
- 未加说明的根为 `ShardedAllocator<A,N,H=FixedHome,M=Windows<N>>`。下表“通用”指 W 及 D 适用的相同基本操作，D 具体路径成熟度仍为实验。`Routing` 是私有实现协议，不是开放给用户的安全扩展点。

## 接口与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `ShardedAllocator / ShardLane: Allocate + Release` | 后端实现 Release | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：只在新申请选片，旧块按登记归还。替换须先登记新授权。 | present | exported | experimental | GRANT,GRANT-MIRI | SHARD-RETURN | SAFE-SHARD |
| GRANT02 | `Windows / GrantWindows / Bucket` | windows 基础；另有 pools 或 owner-table | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：普通窗裁至请求，受控池证明全段；动态表按基址、请求和实际非零 g 退役，按完整桶计费。 | present | exported | experimental | GRANT,GRANT-MIRI | SHARD-WINDOW,SHARD-TABLE | SAFE-SHARD |
| S01 | `HomeHint::{hint,accepts} / FixedHome::new` | 通用 | 默认 0；固定值绑定时校验，动态值对 N 取模。提示 panic 在本次取资源前传播；不在归还时调用。 | present | exported | unspecified | Hint,WinRun | SHARD-HINT | SAFE-SHARD |
| S02 | `ProbePolicy / ConfigError / BuildError::{cause,into_parts}` | 通用 | 默认 OnlyHome，ProbeExhausted 的 attempts 包含首片。拒绝空组、无效提示或次数。通用构造错误可取回原端点组与提示。 | present | exported | unspecified | Hint,WinRun | SHARD-ROOT,SHARD-PROBE | SAFE-SHARD |
| S03 | `Window::{new,start,bytes} / Windows / ShardedAllocator::{try_windows,window}` | W；A: Release，H: HomeHint | 描述符可先建；`unsafe` 绑定时检非空、不溢出、有序互斥。窗口无效或重叠报告索引。全生命周期覆盖另证；查询越界 None。 | present | exported | unspecified | Root,W,WinRun | SHARD-ROOT,SHARD-WINDOW | SAFE-SHARD |
| S04 | `ShardedAllocator::lane / ShardLane` | 通用 | 越界 None；借用同根的固定起点，不是 DomainMember 证书。 | present | exported | unspecified | Root,Ops,Neg | SHARD-HINT,SHARD-ROOT | SAFE-SHARD |
| S05 | `ShardedAllocator / ShardLane: Allocate` | W | 按累计纯耗尽环探。候选对齐、整段落窗才交付；越窗 CorruptState，原端回滚，停止探测。 | present | exported | unspecified | Ops,W,WinRun | SHARD-PROBE,SHARD-WINDOW | SAFE-SHARD |
| S06 | `ShardedAllocator / ShardLane: Release` | W | 等宽连续窗口直接计算，否则二分，再核完整范围；用调用者原指针归还。统一伸缩可跨片迁移，失败保留原块。 | present | exported | unspecified | Ops,W,WinRun | SHARD-WINDOW,SHARD-RETURN,C5 | SAFE-SHARD |
| S07 | `Bucket::new / OwnerTable / ShardedAllocator::try_table` | D + L | `unsafe` 独占一张桶数非零且无有效记录的表，每桶 K 非零，总容量可表示。InvalidTable 或 OccupiedBucket 终止，不改旧表。 | present | exported | experimental | Table,Bind,DirRun | SHARD-ROOT,SHARD-TABLE | SAFE-SHARD |
| S08 | `BudgetedOwnerTable / ShardedAllocator::try_budgeted_table` | D + L；P: BudgetPort<Metadata> | `unsafe` 同一绑定义务；整段先占 M，绑定成功才提交；TableBudget 携详细错误，失败撤票。Drop 退绑定额而不代收客户块。 | present | exported | experimental | Table,Bind,DirRun | SHARD-TABLE,BUDGET-PORT | SAFE-SHARD |
| S09 | `ShardedAllocator / ShardLane: Allocate` | D + L | 端点取块后再锁桶登记。满桶报 MetadataExhausted 并退块，不借别桶；重复活地址优先报 CorruptState，保旧记录不盲退。 | present | exported | experimental | Ops,Table,DirRun | SHARD-PROBE,SHARD-TABLE | SAFE-SHARD |
| S10 | `ShardedAllocator / ShardLane: Release` | D + L | 匹配原址、准确请求和有效片号后锁内摘除，解锁再还；不重复清扫。默认伸缩同时保有新旧登记，满桶可使其失败。 | present | exported | experimental | Ops,Table,Reuse | SHARD-RETURN,C5 | SAFE-SHARD |
| S11 | `ShardedAllocator::try_trim_shard` | 通用；A: Trim | 独占选一片，越界 None；成功或部分失败原样返回。不是 OS 回收确认。 | present | exported | unspecified | Ops,PoolRun | SHARD-MAINTAIN | SAFE-SHARD |
| S12 | `ShardedAllocator::inspect` | 通用；A: Inspect | 根下按片号追加独立节点与各端子树，非全局同刻。 | present | exported | unspecified | Ops,PoolRun | SHARD-MAINTAIN,INSPECT-TREE | SAFE-SHARD |
| S13 | `FixedPools::STRIDE / try_buddy / BuddyPool / PoolError` | F + L | 每片独占 64 KiB，按 64 KiB 对齐，额外前缀至多 65535 B。私有 BufferSource → 单根 Buddy → AllocMutex。配置、算术、空间、引擎错误均不发布半成品。 | present | exported | unspecified | Factory,PoolRun | SHARD-POOLS | SAFE-SHARD |
| S14 | `FixedPools::try_slab / SlabPool` | F + L | 每片由私有 Buddy 供页，仅锁外层 Slab，页大于 STRIDE 拒绝。某片初始化失败逆序退已建前缀。 | present | exported | unspecified | Factory,PoolRun | SHARD-POOLS | SAFE-SHARD |
| S15 | `FixedPools` | 未开 pools | 包能使用 W，未导出工厂。 | present | not-exported | unspecified | Gate | SHARD-POOLS | SAFE-SHARD |
| S16 | `OwnerTable / BudgetedOwnerTable` | 未开 owner-table | 不导出动态目录。 | present | not-exported | experimental | Gate | SHARD-TABLE | SAFE-SHARD |
| S17 | `FixedPools` | pools，非 L | 依赖的阻塞锁不支持目标，构建失败，不会退化为无锁池。 | present | compile-error | unspecified | Gate,PoolBad | SHARD-POOLS | SAFE-SHARD |
| S18 | `OwnerTable` | owner-table，非 L | 同一阻塞锁门槛，独立启用也失败。 | present | compile-error | experimental | Gate,DirBad | SHARD-TABLE | SAFE-SHARD |
| S19 | `整根 Trim / InPlaceResize；ShardLane: Inspect / DomainMember` | 全部配置 | 仅有按片维护；不借片号承诺原地、独立子树或跨容器转接。 | absent | not-exported | n/a | Ops,Neg | SHARD-MAINTAIN,SHARD-ROOT | n/a |

## 可复核证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
| Gate | `crates/allocx-shard/Cargo.toml:12-31`、`crates/allocx-shard/src/lib.rs:37-63`、`crates/allocx-sync/src/lib.rs:110-132`、`crates/allocx/Cargo.toml:49-78` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Hint | `crates/allocx-shard/src/policy.rs:11-135` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Root | `crates/allocx-shard/src/lib.rs:65-145`、`crates/allocx-shard/src/lib.rs:231-237` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| W | `crates/allocx-shard/src/windows.rs:48-151` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Ops | `crates/allocx-shard/src/lib.rs:233-400` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Bind | `crates/allocx-shard/src/lib.rs:147-231` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Table | `crates/allocx-shard/src/table.rs:16-173` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Factory | `crates/allocx-shard/src/pools.rs:16-200` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| WinRun | `crates/allocx-shard/tests/windows.rs:201` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-shard --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| DirRun | `crates/allocx-shard/tests/table.rs:69` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-shard --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Reuse | `crates/allocx-shard/tests/table.rs:245` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-shard --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| PoolRun | `crates/allocx-shard/tests/pools.rs:159` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-shard --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Neg | `crates/allocx-shard/src/lib.rs:18` | compile-fail | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-shard --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| PoolBad | `crates/allocx-sync/src/lib.rs:132` | compile-fail | i686-unknown-linux-gnu | `cargo check --locked --offline --target i686-unknown-linux-gnu -p allocx-shard --features pools` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| DirBad | `crates/allocx-sync/src/lib.rs:132` | compile-fail | i686-unknown-linux-gnu | `cargo check --locked --offline --target i686-unknown-linux-gnu -p allocx-shard --features owner-table` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本机全特性 20 个单元及集成用例、6 个文档用例通过，含编译负例。`compile-fail / pass` 指如预期被拒绝；两次 i686 检查都命中 `allocx-sync parking-mutex is unsupported on this target`，不是原生运行。动态表测试专门覆盖一槽不足与旧释放返回之前另一片同址重用。`AtomicPtr` 只是表内的指针载体，桶锁保护登记；不能推出客户载荷已经同步。

本页安全列如列出 `SAFE-SHARD`，指[组件论证与缺口](../safety/routes.md#SAFE-SHARD)，不是单项安全签收。
