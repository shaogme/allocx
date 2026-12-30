# allocx-quota：分清客户活账、在途预留和后端保留

`no_std` 生产叶包，可直接依赖。默认只依赖 `allocx-core`，`sharded` 加入 `allocx-observe`；`shared-book` 独立启用。清单未禁止发布，归档排除 `benches/**`，不代表已经发布或解包验证。操作从 `allocx_quota` 根查找；`BudgetPort`、`Reservation`、`HoldDriver`、各切面及 `BudgetCharge` 来自 Core。

**H** = ptr 原子且为 Linux x86/x86_64/aarch64、Android aarch64 或 Windows x86_64。**J** = `sharded` + H，**G** = `shared-book` + H。门面 `quota` 导出 `allocx::quota`，`sharded-quota` 和 `shared-book` 分别选用两种并发能力；`inspect-ext` 为叶包的独立扩展，门面只弱转发。

要看客户逻辑限额，查 Q；控制移动高峰，查 O；需要知道各项余额、隔离和退款，查 B；分片闲额看 J。它们不是同一个单位，见[七个分量](../spec/budgets.md#BUDGET-AXES)。

## 接口与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `Quota::{with_access_limit,access_limit} / QuotaStats::live_accessible_bytes` | A: Release | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：默认 Quota<A> 无 E 存储且裁至请求，启用 E 的 Quota<A,1> 对所有票共享硬限；按各轴正差预留，实际结算。 | present | exported | experimental | GRANT,GRANT-MIRI | QUOTA-ADMIT,QUOTA-RESIZE | SAFE-QUOTA |
| GRANT02 | `Overlap: Allocate + Release` | A: Release | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：旧新共存和临时申请按精确请求；组合层次影响计费。 | present | exported | experimental | GRANT,GRANT-MIRI | OVERLAP-MOVE | SAFE-QUOTA |
| Q01 | `QuotaLimits / RequestedBudget / Quota::new / limits` | 默认；A: Release | RequestedBudget 是别名；用 `QuotaLimits::new(bytes, blocks)`，以 max_live_bytes、max_live_blocks 读上限。局部 Cell 不是 Sync。 | present | exported | unspecified | Base,Local | QUOTA-ADMIT | SAFE-QUOTA |
| Q02 | `Quota::stats / QuotaStats` | 默认 | 读取 live_requested_bytes 与 live_blocks，只列已提交量，不列在途。 | present | exported | unspecified | Base,Local | QUOTA-ADMIT | SAFE-QUOTA |
| Q03 | `Quota: Allocate` | 默认 | 同时预留字节和块，超限先拒绝，存量异常 CorruptState；未提交预留由 guard 回滚。 | present | exported | unspecified | LocalOps,Local | QUOTA-ADMIT | SAFE-QUOTA |
| Q04 | `Quota: Release` | 默认 | 先交还再扣账。统一伸缩只预扣正差，成功缩小才退；失败旧块及费用仍在。 | present | exported | unspecified | LocalOps,Local | QUOTA-RESIZE,C5 | SAFE-QUOTA |
| Q05 | `Quota: InPlaceResize` | A: InPlaceResize | 原地增长不占额外块；失败不换归属。 | present | exported | unspecified | LocalOps,Local | QUOTA-RESIZE | SAFE-QUOTA |
| Q06 | `Quota: Trim` | A: Trim | 独占透传，不减客户账。 | present | exported | unspecified | LocalOps | QUOTA-RESIZE | SAFE-QUOTA |
| Q07 | `Quota: Inspect` | A: Release + Inspect | 本节点活账、两项上限与下游子树，不隐式观察另一账本。 | present | exported | unspecified | LocalOps,Local | INSPECT-TREE | SAFE-QUOTA |
| Q08 | `QuotaLimits 公共字段 / Quota: Sync` | 默认 | 上限私有，不可字面量构造；下游可共享也不能直接共享本地状态。 | absent | not-exported | n/a | Base | QUOTA-ADMIT | n/a |
| B01 | `BudgetLimits::unlimited / with_overlap / with_transient / with_retained / with_metadata / with_committed / with_reservation / limit` | 默认 | overlap 同设字节与块。unlimited 仍受 usize 可表示性限制；不覆盖未接端口的成本。 | present | exported | unspecified | Axes,Hard | BUDGET-AXES | SAFE-QUOTA |
| B02 | `Book<N,Local> / Local / Gate` | 默认 | 模式封闭，单线程。new 不计账本自身；try_new_accounted 预收本体尺寸 M，超额不构造。 | present | exported | unspecified | Book,LocalMode,TypeCheck | BOOK-SLOTS | SAFE-QUOTA |
| B03 | `Book::bind / Port::index / generation / Drop` | 本地 | 固定 N 个注册槽。无槽或代次用尽为 MetadataExhausted；Lease 与 Page 冲突报 UnsupportedCoverage。带债退出不复用。 | present | exported | unspecified | Bind,Ledger,Hard | BOOK-SLOTS,BUDGET-ERROR | SAFE-QUOTA |
| B04 | `Port: BudgetPort<K>` | 本地 | try_hold 核对身份、切面和完整向量；release、quarantine、resolve 要求原所有者对准确费用负有责任。corrupt 阻止新准入。 | present | exported | unspecified | Port,Ledger,Hard | BUDGET-PORT,BUDGET-ERROR | SAFE-QUOTA |
| B05 | `Pending: HoldDriver / Drop` | 本地 | 保有原额一份。Core 原票结算；坏拆分在同一门内冻结并隔离原额，错代或余额损坏保留原账。有据清理仍可继续。 | present | exported | unspecified | Original,Holding,Fault | BUDGET-HOLD | SAFE-QUOTA |
| B06 | `Book::snapshot / owner / Inspect` | 本地 | 整账一次复制；owner(i) 越界 None，空槽是 cut 为 None 的副本。两次调用不联合。Inspect 退出门后写。 | present | exported | unspecified | Bind,Read,Frozen | BOOK-SNAPSHOT | SAFE-QUOTA |
| B07 | `Book::stop_admission / is_drained` | 本地 | 永久停止新登记和新预留，仍可退旧账；排空不包含启动费且不表示没有端口。 | present | exported | unspecified | Bind,Hard | BOOK-SLOTS | SAFE-QUOTA |
| B08 | `Shared / SharedBook<N> = Book<N,Shared>` | G | new、try_new_accounted 含义同本地；成功 Acquire CAS 后才访问，Release 退出。独占门只覆盖一个账本，不保证公平。 | present | exported | experimental | Gate,Shared,SharedModels | BOOK-SHARED,BOOK-SLOTS | SAFE-QUOTA |
| B09 | `SharedBook::bind / Port / Pending` | G | 同样的代次、切面与整向量校验。预占和结算分别受门保护，期间资源动作不持门；不因遗忘或超时退款。 | present | exported | experimental | Bind,Port,Shared,SharedModels | BUDGET-PORT,BUDGET-HOLD,BOOK-SHARED | SAFE-QUOTA |
| B10 | `SharedBook::snapshot / owner / Inspect` | G | 门内复制、门外写缓冲；owner 与快照分别取门，不能拼为同刻。 | present | exported | experimental | Bind,Shared,SharedModels | BOOK-SNAPSHOT,BOOK-SHARED | SAFE-QUOTA |
| B11 | `SharedBook::stop_admission / is_drained` | G | 受同一门保护；停止和排空是两个动作，都不取消已发票。 | present | exported | experimental | Bind,Shared | BOOK-SLOTS,BOOK-SHARED | SAFE-QUOTA |
| B12 | `BudgetSnapshot::axis / 七轴及五状态读取` | 默认 | 顶层字段私有；所有 getter 读取同一次捕获并返回值，下列示例可查。 | present | exported | unspecified | Read,Frozen,TypeCheck | BOOK-SNAPSHOT,BUDGET-AXES | SAFE-QUOTA |
| B13 | `AxisSnapshot / OwnerSnapshot / OwnerBalance` | 默认 | 子记录仍有公开字段。每轴有三份余额、合计、上限、峰值和尝试/拒绝；owner 含 generation、cut、balances。改副本不改账。 | present | exported | unspecified | Read,Frozen | BOOK-SNAPSHOT | SAFE-QUOTA |
| B14 | `BudgetSnapshot: Inspect` | 默认 | 写可用性与状态。损坏时不列逐轴值；正常按序给七个子节点，每轴九项，缓冲不足允许截断。 | present | exported | unspecified | Read,Ledger,Frozen | BOOK-SNAPSHOT,INSPECT-VALUES | SAFE-QUOTA |
| B15 | `BudgetSnapshot 顶层字段直读或赋值` | 所有配置 | 旧字段访问不再可用；`snap.committed.held` 不是新访问方式。 | removed | not-exported | n/a | Read,TypeCheck | BOOK-SNAPSHOT | n/a |
| B16 | `Shared / SharedBook` | 未开 shared-book 或非 H | 不导出共享门和类型别名；不是自动降级到 Local。 | present | not-exported | experimental | Gate,Shared | BOOK-SHARED | SAFE-QUOTA |
| O01 | `Overlap::new / try_allocate_detailed / AdmissionError::alloc_error` | 默认；A: Release，P: BudgetPort<Endpoint> | 空端点绑定。详细错误区分 Budget 与 Inner，普通 Allocate 返回投影。失败不交出新块。 | present | exported | experimental | Move,Hard | OVERLAP-MOVE,BUDGET-ERROR | SAFE-QUOTA |
| O02 | `Overlap: Allocate / Release` | 同上 | 普通申请先占 O，归还被接收后退。统一伸缩先验映射并占完整新尺寸 S，再走本层移动；显式复制辅助路径不另推断 S。 | present | exported | experimental | Move,Moving,Layers | OVERLAP-MOVE | SAFE-QUOTA |
| O03 | `NoStageResize / Overlap: InPlaceResize + NoStageResize` | 默认；下游 NoStageResize | unsafe 强证明对成功和失败都有效；`&A` 转发。独立前缀原地路径按字节差额处理。 | present | exported | experimental | NoStage,Moving | OVERLAP-INPLACE | SAFE-QUOTA |
| O04 | `Overlap: Trim` | A: Release + Trim，P: BudgetPort<Endpoint> | 独占转发，不借维护清账。 | present | exported | experimental | NoStage | OVERLAP-MOVE | SAFE-QUOTA |
| O05 | `Overlap: Inspect` | A: Inspect | 只列空汇总和下游，不混入整本账。 | present | exported | experimental | NoStage | INSPECT-TREE | SAFE-QUOTA |
| J01 | `ShardedQuota::try_new / limits / Watermarks::{GLOBAL,new} / QuotaInitError` | J，A: Release | 按有效字节与块宽校验；ZeroLanes、LimitsNotPackable、InvalidWatermarks 用 reason 区别，into_inner 取回原端点。limits 读配置值，GLOBAL 关闭信用缓存。 | present | exported | unspecified | Gate,Lanes,Pack,Shards | QUOTA-LANES | SAFE-QUOTA |
| J02 | `ShardedQuota::lane / QuotaLane` | J | 越界 None；根走第 0 片，借用句柄退出不清信用，同根允许移交。 | present | exported | unspecified | Lanes,Pair | QUOTA-LANES | SAFE-QUOTA |
| J03 | `ShardedQuota / QuotaLane: Allocate / Release` | J | 整对预留、单次压力扫描、失败退款；同根归还先下游后扣账，伸缩只扣净增。允许保守拒绝。 | present | exported | unspecified | LaneOps,Pack,Models,Pair | QUOTA-PRESSURE,QUOTA-RESIZE | SAFE-QUOTA |
| J04 | `ShardedQuota / QuotaLane: InPlaceResize` | J，A: InPlaceResize | 增长只取字节，失败留旧账；原地能力不从额度推断。 | present | exported | unspecified | LaneOps,Shards | QUOTA-RESIZE | SAFE-QUOTA |
| J05 | `ShardedQuota::reclaim_idle` | J；独占 | 收回片内空闲额度，不操作底层存储；坏账可报错。 | present | exported | unspecified | Lanes,Pack,Shards | QUOTA-PRESSURE | SAFE-QUOTA |
| J06 | `ShardedQuota: Trim` | J，A: Trim | 仅根独占透传；lane 不能维护。 | present | exported | unspecified | LaneOps | QUOTA-RESIZE | SAFE-QUOTA |
| J07 | `ShardedQuota::try_snapshot / snapshot_mut / QuotaSnapshot / SnapshotError` | J | 单试 Busy、Disabled 或 Corrupt；独占重置仍可能 Corrupt。可读 live_requested_bytes、live_blocks、cached、global。 | present | exported | unspecified | Lanes,Pack,Pair | OBSERVE-VALIDATE,OBSERVE-UNAVAILABLE | SAFE-QUOTA |
| J08 | `ShardedQuota / QuotaLane: Inspect` | J，A: Release + Inspect | lane 转根；一次读取，不可用则 live 缺失、snapshot_available 为 0。仍可写上限和子树。 | present | exported | unspecified | Diag,Shards | OBSERVE-UNAVAILABLE,INSPECT-TREE | SAFE-QUOTA |
| J09 | `diag::SNAPSHOT` | inspect-ext | 静态 `allocx-quota::snapshot` 描述符，不单独启用分片。 | present | exported | unspecified | Gate,Diag | INSPECT-DETAIL | SAFE-QUOTA |
| J10 | `ShardedQuota → diag::SNAPSHOT` | J + inspect-ext；下游 Inspect | 复用节点同一结果，Exact(1) 或不可用 Busy、Disabled、InvalidState，不重试。 | present | exported | unspecified | Diag,Shards | INSPECT-DETAIL,INSPECT-COST,OBSERVE-UNAVAILABLE | SAFE-QUOTA |
| J11 | `ShardedQuota / QuotaLane / QuotaSnapshot / SnapshotError` | 未开 sharded 或非 H | 不导出，不影响本地配额。 | present | not-exported | unspecified | Gate | QUOTA-LANES | SAFE-QUOTA |
| JE01 | `ShardedQuota::try_with_access_limit / access_limit` | J，A: Release | 显式 E=1 在整个根限每张票全部可访问字节，不只限余量。None 为默认 exact；Some(0) 不允许非零申请。Q/K 按原位宽和水位设置，E 独立为 usize。 | present | exported | experimental | JE-OPS,JE-FACADE | QUOTA-LANES,QUOTA-ADMIT | SAFE-QUOTA |
| JE02 | `ShardedQuota / QuotaLane: Allocate + Release / InPlaceResize` | J；后者仅 A: InPlaceResize | E=1 在根门内联合预留正差，门外给原端点一次机会；只结算实际 g。值/直接槽均保留唯一票；同域异片/线程在内层接收后才退款。 | present | exported | experimental | JE-OPS,JE-MODEL,JE-FACADE,JE-MIRI | QUOTA-RESIZE,C5,C8 | SAFE-QUOTA |
| JE03 | `QuotaAccessSnapshot / ShardedQuota::{try_access_snapshot,access_snapshot_mut}` | J | 一次观察同时读 quota()、live_accessible_bytes()、access_limit()。忙或禁用不提供数值；独占重置只恢复观察，不抹债。E=0 从同次请求数推导。 | present | exported | experimental | JE-OPS,JE-MODEL | OBSERVE-VALIDATE,OBSERVE-UNAVAILABLE | SAFE-QUOTA |

**与现行说明的区别。** [AX-1005 的早期候选](../decisions/AX-1005-live-grants.md)将分片配额列为只发 exact。这个结论仍适用于 `ShardedQuota::try_new`，不适用于新建的显式 E=1 完整域。没有运行时切换、从地址追认授权或跨根换票。此项是该提案的候选扩展，不是对规范的批准。可访问字节是此客户切面的逻辑量，不是 RSS、物理并存高峰或存活块的初始化字节数。显式根门没有公平或等待时间保证；只需 Q/K 的客户沿用默认构造器。


## 可复核证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| JE-OPS | `crates/allocx-quota/tests/access.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-quota --all-features --test access` | 86658d507c1285326a613ede8890c8f211d9448f | pass |
| JE-FACADE | `crates/allocx/tests/sharded_access.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test sharded_access` | 86658d507c1285326a613ede8890c8f211d9448f | pass |
| JE-MIRI | `crates/allocx/tests/sharded_access.rs`、`crates/allocx-quota/tests/access.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test sharded_access`；叶包另运行 access | 86658d507c1285326a613ede8890c8f211d9448f | pass |
| JE-MODEL | `crates/allocx-quota/src/sharded/access/models.rs`、`tests/quota-access-loom/Cargo.toml` | model | x86_64-unknown-linux-gnu | `cargo test --locked --manifest-path tests/quota-access-loom/Cargo.toml -p allocx-quota-access-model --lib sharded::access::models` | 0648e281fce1f5aed91e798cab3968ef0dc2df04d20af7094b086a6106ca710b | pass |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| Base | `crates/allocx-quota/src/lib.rs:69-164` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Gate | `crates/allocx-quota/Cargo.toml:12-28`、`crates/allocx-quota/src/lib.rs:10-57`、`crates/allocx/Cargo.toml:49-70` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| LocalOps | `crates/allocx-quota/src/lib.rs:166-341` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Axes | `crates/allocx-quota/src/metrics.rs:8-10`、`crates/allocx-quota/src/metrics.rs:161-211`、`crates/allocx-core/src/budget.rs:196-292` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Book | `crates/allocx-quota/src/book.rs:27-49`、`crates/allocx-quota/src/book.rs:157-208` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| LocalMode | `crates/allocx-quota/src/book.rs:181-224` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Bind | `crates/allocx-quota/src/book.rs:227-300` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Port | `crates/allocx-quota/src/book.rs:304-387`、`crates/allocx-core/src/budget.rs:114-172` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Ledger | `crates/allocx-quota/src/ledger.rs:147-342` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Shared | `crates/allocx-quota/src/book.rs:50-155`、`crates/allocx-quota/src/book.rs:403-454` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Read | `crates/allocx-quota/src/metrics.rs:15-159`、`crates/allocx-quota/src/metrics.rs:212-270` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Move | `crates/allocx-quota/src/overlap.rs:12-42`、`crates/allocx-quota/src/overlap.rs:56-126` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| NoStage | `crates/allocx-quota/src/overlap.rs:45-54`、`crates/allocx-quota/src/overlap.rs:130-181` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Lanes | `crates/allocx-quota/src/sharded.rs:17-144` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| LaneOps | `crates/allocx-quota/src/sharded.rs:146-269` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Pack | `crates/allocx-quota/src/sharded/ledger.rs:21-55`、`crates/allocx-quota/src/sharded/ledger.rs:120-206`、`crates/allocx-quota/src/sharded/ledger.rs:241-436` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Diag | `crates/allocx-quota/src/lib.rs:390-404`、`crates/allocx-quota/src/sharded.rs:271-341` | source-only | 见对应 cfg | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| Local | `crates/allocx-quota/tests/quota.rs:116` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-quota --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Original | `crates/allocx-quota/tests/budgets.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-quota --test budgets` | 4671b412b00732305f2c844366089947bed6bb13145ebecf2fc18ef7e2902266 | pass |
| Holding | `crates/allocx-quota/src/book.rs` | model | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-quota --lib --features shared-book` | 212a54eff55ab32c0d104d05de18d9d8ed576ecce4850de9e6351deca477ace6 | pass |
| Fault | `crates/allocx-quota/src/ledger.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-quota --lib --features shared-book` | 4d87f7e73b567fe586a5ca220c64868f5a1b890483d431570daa7bea1e27c4c6 | pass |
| Hard | `crates/allocx-quota/tests/budgets.rs:73` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-quota --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Frozen | `crates/allocx-quota/tests/budgets.rs:402` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-quota --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Moving | `crates/allocx-quota/tests/budgets.rs:205` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-quota --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| TypeCheck | `crates/allocx-quota/src/metrics.rs:79;crates/allocx-quota/src/book.rs:40` | compile-fail | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-quota --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| SharedModels | `crates/allocx-quota/src/book.rs:467` | model | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-quota --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Models | `crates/allocx-quota/src/sharded/ledger.rs:440` | model | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-quota --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Shards | `crates/allocx-quota/tests/sharded.rs:150` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 3 -p allocx-quota --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Pair | `crates/allocx/tests/accounting.rs:167` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx --all-features --test accounting --test composition --test layered_budgets` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Layers | `crates/allocx/tests/layered_budgets.rs:106` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx --all-features --test accounting --test composition --test layered_budgets` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

`cargo test` 的本包结果：11 个单元用例（含 3 个共享门和 6 个分片账本模型）、23 个集成用例与 5 个文档用例。`compile-fail / pass` 仅表示示例如期被拒绝。门面另跑 3 个集成目标，覆盖在途扣账、跨层移交、缓存与暂存；不是全平台或任意交错的证明。

Original、Holding 与 Fault 的 revision 为各源文件的 SHA-256；新模型检查整票冻结和重复快照，未在生产接口暴露损坏注入。门内转移只借用当前调用的原额及拆分；引用不离开临界区，也不改变 Core 终止命令或外部驱动契约。

## 预算票迁移（不升级版本）

使用者从 `BudgetHold::settle(H,U)` 改为原票的 `settle_parts(H,U)`；旧 `commit(H)` 只在 H 等于**入场原额**时可改 `commit_all()`，否则改 `settle_parts(H, BudgetCharge::zero())`。确有证据一分未用才调用 `confirm_unused()`；仅因函数返回 Err 不足。三者返回的是账务处置而非分配错误。适配器不得在不可逆交付之后据此抛弃资产，见[结算审查](../safety/accounting.md#SAFE-QUOTA)。

外部实现由 `BudgetPort::Pending<'a>: BudgetHold` 改为 `Driver<'a>: HoldDriver`。只有在同一账户、切面、代次已完整预占后，才可调用 unsafe `Reservation::from_admitted(driver)`。驱动保有唯一不可变原额，实行开始前/后的不同 Drop 规则；finish 消耗命令并解除 Drop，禁止复制、重入、分配或展开。实现须自行验证归属，原子处理非法拆分，不得借总账补错账。完整仓外实现见 `tests/traits-contract/tests/budget_driver.rs`；六项拒编检查见 `scripts/check-fallible-traits.sh`。逻辑 Quota/ShardedQuota 自有预留协议不受此迁移影响。

## 快照迁移

```rust
use allocx_core::BudgetAxis;
use allocx_quota::{Book, BudgetLimits};

let book = Book::<1>::new(BudgetLimits::unlimited());
let snap = book.snapshot();
assert_eq!(snap.reservation(), snap.axis(BudgetAxis::Reservation));
assert_eq!(snap.reservation().held, 0);
```

七轴依次读 `overlap()`、`blocks()`、`transient()`、`retained()`、`metadata()`、`committed()`、`reservation()`；五项状态读 `stopped()`、`corrupt()`、`sequence()`、`counters_saturated()`、`bootstrap_bytes()`。这些调用不重新进入账本。`AxisSnapshot` 仍有 `held`、`pending`、`uncertain` 等字段，不能从这个副本推断当前是否可以退款。

该实现中 `sequence` 与 `rejected` 到达 MAX 即保守标记；`attempted` 只有超过 MAX 才置 `attempted_overflow`。诊断上限与账本余额是两类量。`owner(index)` 必须结合代次和切面解释，不能用不同时刻的多次读取拼出同一张守恒表。

JE-MODEL 的 revision 为所执行 models.rs 的 SHA-256；该用例将真实下游停在已预留、尚未交付的窗口，读者必须返回 Busy，并在放行后核取消及余额。普通 workspace 单测不把依赖 Observe 的原子换成 Loom，不能替代此独立命令。

本页安全列如列出 `SAFE-QUOTA`，指[组件论证与缺口](../safety/accounting.md#SAFE-QUOTA)，不是单项安全签收。
