# allocx-source：来源协议和整段预算

生产包，`no_std`，可直接路径依赖，只依赖 `allocx-core`。`default=[]`，无其他叶包特性；
未禁发布，未验证独立发布归档。以下路径省略 `allocx_source::`；门面需 `source` 才提供
`allocx::source`。规范见 [来源](../spec/source.md)。表中的「基础」不要求额外目标或特性。
安全列 `n/a` 不豁免方法的 unsafe 前提，尤其不允许用非法裸部件试探检查器。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| S01 | `SourceError`、`From<BudgetError>`、`alloc_error` | 基础 | 非穷尽；区分耗尽、布局、配额、元数据、损坏和后端。Closed 与 Limit 都投影成配额错误；后端保留域和码，不可反推预算轴 | present | exported | unspecified | S-ERR | SOURCE-LEASE,BUDGET-ERROR | SAFE-SOURCE |
| S02 | `Extent::from_raw_parts`、`ExtentError` | 基础 | unsafe；长度须在 1 到 isize::MAX，基址满足二次幂对齐且区间稳定可写。InvalidLength 或 InvalidAlignment 是防御性检查，不验证生存期 | present | exported | unspecified | S-RAW | SOURCE-LEASE,C11 | SAFE-SOURCE |
| S03 | `Extent::{base,len,is_empty,align}` | 基础 | 只读几何信息，有效段永不为空；无 Clone、Copy 或自动归还的 Drop，也不持有来源借用 | present | exported | unspecified | S-RAW,S-BUF | SOURCE-LEASE | SAFE-SOURCE |
| S04 | `ExtentSource::try_acquire` | 基础 | unsafe trait，安全地独占调用。成功取得稳定整段；Err 不变更既有租约，不交出新租约 | present | exported | unspecified | S-LEASE,S-BUF | SOURCE-LEASE,C4 | SAFE-SOURCE |
| S05 | `ExtentSource::release_extent` | 基础 | unsafe；派生块均已结束，原来源一次消费完整活租约，不分配、不展开、无 Result | present | exported | unspecified | S-LEASE,S-BUF | SOURCE-RETURN | SAFE-SOURCE |
| S06 | `SourceOutcome<S,A>` | 基础 | Released(S) 交回来源；Busy(A) 保留原对象和未完成义务，不能丢作 WouldBlock | present | exported | unspecified | S-OUT,S-ARENA | SOURCE-RETURN | SAFE-SOURCE |
| S07 | `ReclaimFree::try_reclaim_free` | 来源实现该独立 unsafe trait | 按粒度限制目标；Report 和 Error 由来源定义，只计后端接受量，部分失败也保留活租约 | present | exported | unspecified | S-MAINT | SOURCE-MAINTENANCE | SAFE-SOURCE |
| S08 | `PurgeStep::try_purge_step` | 来源实现该独立 unsafe trait | 接受关联 Limits，按步返回进度或带已完成量的错误；不先 trim、不转授访问 | present | exported | unspecified | S-MAINT | SOURCE-MAINTENANCE | SAFE-SOURCE |
| S09 | `BoundedExtentSource::max_extent_len` | 来源实现该 unsafe trait | 上界含未用后缀，不取得或激活；共享状态可变仍须保守，未知可拒绝 | present | exported | unspecified | S-OFFER,S-ARENA | SOURCE-OFFER | SAFE-SOURCE |
| S10 | `ExtentOffer::{prepare,max_len}` | `S: BoundedExtentSource` | 独占绑定请求，低于请求长度为 CorruptState；放弃不取租约、不计费 | present | exported | unspecified | S-OFFER,S-ARENA | SOURCE-OFFER | SAFE-SOURCE |
| S11 | `ExtentOffer::take` | 同 S10 | 一次性消费；超报价先归还未发布整段再报 CorruptState；普通 take 不代收预算 | present | exported | unspecified | S-OFFER | SOURCE-OFFER,SOURCE-RETURN | SAFE-SOURCE |
| S12 | `ExtentOffer::try_take_page` | 同 S10 且 `P: BudgetPort<Page>` | 前缀大于请求则 Unsupported；同时计整段和前缀，成功后页 owner 持有两项直至整段归还 | present | exported | unspecified | S-PAGE,S-SLAB | SOURCE-OFFER,BUDGET-HOLD | SAFE-SOURCE |
| S13 | `BudgetedExtents::{new,retained_bytes}` | `S: BoundedExtentSource`、`P: BudgetPort<Lease>` | 只计经此包装新取得的完整租约，初值为零，不接管 S 之前的外部租约 | present | exported | unspecified | S-WRAP,S-ARENA | SOURCE-OFFER,BUDGET-PORT | SAFE-SOURCE |
| S14 | `BudgetedExtents::new` | 仅有 `S: ExtentSource`，未证明上界 | 类型约束拒绝，不能用请求长度冒充报价 | present | compile-error | unspecified | S-NEG | SOURCE-OFFER | SAFE-SOURCE |
| S15 | `BudgetedExtents: ExtentSource::try_acquire` | 同 S13 | 上界相加溢出返回 QuotaExceeded；先预占、再开始、按实结算。确定未交付与展开后结果不明分开 | present | exported | unspecified | S-PAGE,S-WRAP,S-ARENA | SOURCE-OFFER,BUDGET-HOLD | SAFE-SOURCE |
| S16 | `BudgetedExtents: ExtentSource::release_extent` | 同 S13 | unsafe；先交还整段，后退回本账户原份额；减法下溢标损坏，不伪造退款 | present | exported | unspecified | S-WRAP,S-ARENA | SOURCE-RETURN,BUDGET-HOLD | SAFE-SOURCE |
| S17 | `BudgetedExtents::try_into_parts` | 同 S13 | 尚有本层租约时 Busy(self)，清零才 Released((S,P)) | present | exported | unspecified | S-WRAP,S-ARENA | SOURCE-RETURN | SAFE-SOURCE |
| S18 | `BudgetedExtents: ReclaimFree` | 同 S13 且 `S: ReclaimFree` | 转发内层结果，不用后端维护量改写租约费用 | present | exported | unspecified | S-WRAP | SOURCE-MAINTENANCE | SAFE-SOURCE |
| S19 | `BudgetedExtents: BoundedExtentSource` | 同 S13 | 不再提供嵌套报价；包装后不能据内层上界继续套用 | absent | not-exported | n/a | S-WRAP | SOURCE-OFFER | n/a |
| S20 | `BudgetedExtents: PurgeStep` | 同 S13，即使内层有 PurgeStep | 只转发 ReclaimFree，不自动开放逐步维护 | absent | not-exported | n/a | S-WRAP | SOURCE-MAINTENANCE | n/a |

## 证据

代码定位按实现基线；运行证据按候选父提交。该包没有单元测试，编译拒绝由 doctest 实测；
S-CHECK 仅检查裸机编译。租约行为另由 Buffer 来源、Arena 与 Slab 消费者验证。没有实测所有 OS、失败或损坏分支。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| S-ERR | crates/allocx-source/src/lib.rs:18-91,194-206 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| S-RAW | crates/allocx-source/src/lib.rs:93-140 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| S-LEASE | crates/allocx-source/src/lib.rs:142-160 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| S-MAINT | crates/allocx-source/src/lib.rs:162-192 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| S-OUT | crates/allocx-source/src/lib.rs:208-215 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| S-OFFER | crates/allocx-source/src/bounded.rs:7-27,46-73 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| S-PAGE | crates/allocx-source/src/bounded.rs:74-113 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| S-WRAP | crates/allocx-source/src/bounded.rs:29-44,115-186 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| S-NEG | crates/allocx-source/src/bounded.rs:33 | compile-fail | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-source | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| S-BUF | crates/allocx-buffer/tests/source.rs:19 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-buffer | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| S-ARENA | crates/allocx-arena/tests/retained.rs:110,151,192,220; crates/allocx-arena/tests/source_reentry.rs:93 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-arena --test retained --test source_reentry | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| S-SLAB | crates/allocx-slab/tests/directory.rs:486,588 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-slab --all-features | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| S-CHECK | crates/allocx-source/Cargo.toml:1 | compile | thumbv6m-none-eabi | cargo check --locked --offline -p allocx-source --all-features --target thumbv6m-none-eabi | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-SOURCE`，指[组件论证与缺口](../safety/engines.md#SAFE-SOURCE)，不是单项安全签收。
