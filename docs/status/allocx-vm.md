# allocx-vm：映射、页表与失败进度

[包清单](../../crates/allocx-vm/Cargo.toml) · [公开入口](../../crates/allocx-vm/src/lib.rs) · [规范](../spec/vm.md)

生产库，`no_std`，可直接依赖。默认特性为空。`diagnostics` 记录批次和查找工作，`inspect-ext` 导出指标，二者独立。

## 操作与配置

路径相对 `allocx_vm::`。H 指小端、64 位指针且 `target_abi = ""` 的 Linux GNU/musl（`target_vendor = "unknown"`）、Android Bionic 上的 x86_64/aarch64，或 Windows desktop GNU/MSVC 上的 x86_64（`target_vendor = "pc"`）；L 指 H 中的 Linux。裸 Linux、x32/ILP32、大端、UWP 和未验证的 ABI/运行库变体不在 H 内。页态符号采用 [R、C、L、Q](../spec/vm.md#VM-PAGES)，与预算的 V（预留）、C（激活）、M（元数据）分开。方法未写限定类型时属于 `VmSource`。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| V01 | `VmMode, PageState, PageLayout, PageOffsets, PageLayoutError, VmMetadata` | H | try_new 规划，layout、mode、page_count、alignment_pages、offsets 查看，validate 检查类型、长度、起始对齐；不申请映射。 | present | exported | unspecified | PLAN,MODEL | VM-PLAN | SAFE-VM |
| V02 | `VmPlan::try_new / try_aligned; VmOptions, PurgePolicy` | H | 默认手动维护、最大批长 256 页；批长非零，水位 0≤low<high≤页数。仅 Runs 允许至多两个不同、比页大且为二次幂的额外字节对齐。 | present | exported | unspecified | OPTIONS,MODEL | VM-PLAN | SAFE-VM |
| V03 | `VmSource::try_new / try_with_options` | H，Unmetered | Flat 独占借入页状态数组，可配置批长和策略；失败保留元数据。 | present | exported | unspecified | INIT,NATIVE | VM-PLAN | SAFE-VM |
| V04 | `VmSource::try_indexed_in` | H，Unmetered | 按 Bitmap/Runs 计划借入已对齐的 MaybeUninit 字节区，不静默改用 Flat。 | present | exported | unspecified | INIT,PLAN | VM-PLAN | SAFE-VM |
| V05 | `VmSource::try_new_budgeted / try_with_options_budgeted` | H，BudgetPort<Vm> | Flat 计量，先为整页预留量与完整表准入，拒绝不预留映射。 | present | exported | unspecified | INIT,RES,JOINT | VM-PLAN | SAFE-VM |
| V06 | `VmSource::try_indexed_budgeted_in` | H，BudgetPort<Vm> | 按完整借区计元数据，写入只用已核布局前缀；失败保留清理责任。 | present | exported | unspecified | INIT,RES,MODEL | VM-PLAN | SAFE-VM |
| V07 | `VmInitError::{error,cleanup_bytes,try_cleanup}` | H | 失败后只有仍确定持有原地址才重试清理；未知解除不重试。 | present | exported | unspecified | ERR,MODEL | VM-CLOSE | SAFE-VM |
| V08 | `VmInitError::into_metadata / into_parts / Drop` | H | 前者交回完整输入；后者还交回端口。最后一次可行清理不是已退清的保证。 | present | exported | unspecified | ERR,MODEL | VM-PLAN,VM-CLOSE | SAFE-VM |
| V09 | `page_states → PageStates::{len,is_empty,get,iter,copy_to,as_slice}` | H | 逻辑只读视图，仅 Flat 有原生切片；失权后视图只代表历史，短输出拒绝。 | present | exported | unspecified | VIEW,PLAN,MODEL | VM-PAGES | SAFE-VM |
| V10 | `page_size / mapping_state / reserved_bytes / confirmed_reserved_bytes; MappingState` | H | 预留长度与激活量不同。失权后前者保留上界，精确预留量为 None。 | present | exported | unspecified | VIEW,STATE,MODEL | VM-CLOSE | SAFE-VM |
| V11 | `committed_bytes / commit_bounds; CommitBounds` | H | 给确认量、上界、差额及 exact；有 Q 或失权时 committed_bytes 不可得，失权下界为零。 | present | exported | unspecified | VIEW,BOUNDS,MODEL | VM-PAGES | SAFE-VM |
| V12 | `leased_pages / committed_free_pages / quarantined_pages / active_leases / purge_due` | H | 区分页数、租约笔数及维护需求；不可用时不能从计数推测地址存续。 | present | exported | unspecified | VIEW,STEP,MODEL | VM-PAGES | SAFE-VM |
| V13 | `last_failure → BatchFailure` | H | 完成页数是本操作累计，另记失败批的位置、尝试量、未知量和当时边界；成功不自动清除历史。 | present | exported | unspecified | VIEW,BOUNDS,ACT | VM-ACTIVATE | SAFE-VM |
| V14 | `BoundedExtentSource::max_extent_len` | H | 整页向上取整且不越 isize 上界，不能表示返回 Unsupported；不是可取得保证。 | present | exported | unspecified | LEASE | VM-PLAN | SAFE-VM |
| V15 | `try_acquire_detailed → Extent / ActivationError` | H | 整段可写才发布。失败保留 error、可选 budget、已确认与新隔离字节；仅 Q 阻断可报告 Repair，不自动修复。 | present | exported | unspecified | LEASE,ACT,MODEL | VM-ACTIVATE | SAFE-VM |
| V16 | `ExtentSource::try_acquire` | H | 成功同一租约；失败只给 SourceError，不足以还原进度。 | present | exported | unspecified | LEASE,NATIVE | VM-ACTIVATE | SAFE-VM |
| V17 | `ExtentSource::release_extent` | H | unsafe，原整笔 L→C，无后端调用，未退激活费用。页态不能证明两个相邻租约可拼。 | present | exported | unspecified | LEASE,NATIVE,JOINT | VM-RECLAIM | SAFE-VM |
| V18 | `try_decommit_free / ReclaimFree; ReclaimReport, ReclaimError` | H | 从低址回收 C，忽略水位；错误附已确认进度、隔离字节和原因。剩余激活量不是请求差额。 | present | exported | unspecified | MAINT,REPORT,REC | VM-RECLAIM | SAFE-VM |
| V19 | `try_purge_step / PurgeStep; PurgeLimits, StepStop, MaintenanceReport, MaintenanceError` | H | 维护页、调用、检查三项分别限额。水位控制；游标最多绕行一周，失败批之后续扫。 | present | exported | unspecified | STEP,REPORT,REC | VM-RECLAIM | SAFE-VM |
| V20 | `try_repair` | H | 半开区间内仅显式重新激活 Q，不改变 purge 游标；失败保留部分进度。 | present | exported | unspecified | STEP,REC,MODEL | VM-RECLAIM | SAFE-VM |
| V21 | `try_reactivate_quarantined` | H | 字节目标的便捷入口，压缩为 ActivationError，无法保留全部故障种类。 | present | exported | unspecified | MAINT | VM-RECLAIM | SAFE-VM |
| V22 | `try_close` | H | 有活租约则拒绝。已确认解除重置表和计数，表仍绑定；不确定解除永久失权。 | present | exported | unspecified | CLOSE,STATE,NATIVE,MODEL | VM-CLOSE | SAFE-VM |
| V23 | `try_into_metadata → VmFinish` | H | Closed 返回全表，Retry 返回来源与错误，Lost 仅退表并附预留、激活上界，无旧地址。 | present | exported | unspecified | CLOSE,STATE,MODEL | VM-CLOSE | SAFE-VM |
| V24 | `VmPlacement, VmPlacementKind, supports_placement, try_configure_placement, VmPlacementError` | L | 需 Ready 且全 R。Default 不调用非默认策略安装；其他策略失败可 Poisoned。 | present | exported | unspecified | POL,STATE,OS | VM-PLAN,VM-CLOSE | SAFE-VM |
| V25 | `supports_placement / try_configure_placement` | H 非 L | 只支持 Default；其他策略不能替换成近似实现。 | present | exported | unspecified | POL,OS | VM-PLAN | SAFE-VM |
| V26 | `try_reset_placement` | H | 对 Poisoned 尝试先解除，VacantAfterReset 可重试预留。成功重建相位与游标，清除上次失败。 | present | exported | unspecified | POL,STATE,MODEL | VM-CLOSE | SAFE-VM |
| V27 | `query_placement → usize / VmPlacementQueryError` | L | 映射内有效地址的单页查询，不解引用、不迁页；未驻留或权限不足可 Unavailable。 | present | exported | unspecified | POL,OS | VM-PAGES | SAFE-VM |
| V28 | `query_placement` | H 非 L | 有入口但后端不实现观测，合法范围亦可返回 Unsupported。 | present | exported | unspecified | POL,OS | VM-PAGES | SAFE-VM |
| V29 | `VM_BACKEND_DOMAIN; VmOperation::source_error_code; VmError` | H | 域 Custom(128) 的操作码 1–6 对应 Reserve、Commit、Decommit、Release、SetPlacement、Repair，不是 errno。 | present | exported | unspecified | ERRCODE | VM-ACTIVATE | SAFE-VM |
| V30 | `VmSource: Inspect` | H | 只读保留、激活和租约，未知量不冒充精确值。 | present | exported | unspecified | OBS,NATIVE | VM-PAGES | SAFE-VM |
| V31 | `activity / index_stats / longest_run_pages; VmActivity, PageIndexStats` | H + feature = "diagnostics" | 工作量与饱和状态；最长可租段按字节对齐查询，非法对齐或映射不可用返回 None；未建列可扫描。 | present | exported | unspecified | GATE,DIAG | VM-PAGES | SAFE-VM |
| V32 | `diag::{LONGEST,BOUNDS,COMMITS,DECOMMITS,REPAIRS,FAILURES,ISOLATED,REPAIRED,WIDTHS,PEAK_FREE,PEAK_Q}` | feature = "inspect-ext"，含 H 外 | 仅描述符导出不要求 VM 后端；这不等于有一个可构造的源。 | present | exported | unspecified | GATE,ID,TD | VM-PAGES | SAFE-VM |
| V33 | `Inspect 扩展读数` | H + inspect-ext | 未建列对齐按页数预扣扫描量；未开 diagnostics 时活动计数 Disabled，不记零。 | present | exported | unspecified | OBS,DIAG | VM-PAGES | SAFE-VM |
| V34 | `VmActivity, PageIndexStats, activity, index_stats, longest_run_pages` | H 未开 diagnostics | 没有上述导出。 | present | not-exported | unspecified | GATE,DIAG | VM-PAGES | SAFE-VM |
| V35 | `diag` | 未开 inspect-ext | 即使有路径计数也没有描述符。 | present | not-exported | unspecified | GATE | VM-PAGES | SAFE-VM |
| V36 | `VmSource 等主体` | H 外；实测 i686 与 Thumb | 单包 check 可过，主体被裁剪；消费者导入 E0432，不能据此宣称支持。 | present | not-exported | unspecified | GATE,IC,TC,IT,TT | VM-PLAN | SAFE-VM |
| V37 | `外部可替换的 VmBackend / Reservation` | 全部 | 只有内部实现，脚本化测试后端不是公开插件接口。 | absent | not-exported | n/a | GATE,OS | VM-PLAN | n/a |
| V38 | `活租约打洞、来源级拆租或 resize、大页来源协议` | 全部 | 没有这些公开能力；只接受原始整租约。 | absent | not-exported | n/a | GATE,LEASE,MAINT | VM-RECLAIM | n/a |

## 先看映射状态，再读页表

例：六页全 R，批长 3。第一批全部成功，第二批有一页确认、一页未知、一页确认未变。该次申请失败，页态为 `CCCCQR`，确认激活 4 页、上界 5 页、活租约 0。若第二批只有笼统的失败且没有任何已知进度，按整批未知记 `CCCQQQ`。这是状态推演；[故障模型](../../crates/allocx-vm/src/model.rs)和[脚本化回执](../../crates/allocx-vm/src/recovery.rs)不等于真实内核逐页报告。

Linux/Android 用私有匿名映射、修改保护、丢弃和解除；丢弃不等于撤销写权限。Windows 以保留、提交、去提交和解除区分生命周期。关闭后即使页表重置为 R，也没有可再用的映射。便利修复把错误折叠到 Commit 类别；需要区分关闭与后端失败时应读 `try_repair` 的详细错误和映射状态。

## 搜索与维护的计量单位

对 N 页记 `m=ceil(N/64)`，h 为从 m 开始逐次向上除 64 至 1 所得各项之和（不含 m），t 为不小于 m 的最小二次幂。下式仅为[当前布局](../../crates/allocx-vm/src/pages/layout.rs)的最小前缀，非 ABI，也不含句柄、借区余量。

| 模式 | 元数据字节 | 仅定位候选的路径 |
| --- | --- | --- |
| Flat | N | 遇障碍跳过，最坏 O(N) |
| Bitmap | 8(2m+2h) | 单页自然对齐走摘要；一般区间仍可能 O(N) |
| Runs，d 个对齐列 | round_up8(8(2m+h)+4(3+d)(2t−1)) | 自然对齐或已有列按树定位并在叶内核对；缺列使用一般搜索 |

所有模式都按真实映射首址的页号校准对齐。连续 R 子段长度分别为 rᵢ，单批上限 k，成功激活调用量为 `Σ ceil(rᵢ/k)`；全 C 可为零。步进中的检查单位是 Flat 的页或索引模式限界后的基本字，不含所有摘要维护。诊断批宽桶为 1、2–16、17–256、257+ 页，计调用而非退租次数。

## 目标导入复核

在仓库外建两个最小消费者，分别命名为 desc 和 ty，依赖本地 `allocx-vm`，禁默认特性，只启用 `inspect-ext`。两者的库根第一行均为 `#![no_std]`，第二行分别为 `pub use allocx_vm::diag::LONGEST;` 和 `pub use allocx_vm::VmSource;`。下列消费者命令从各自目录执行。IT、TT 的 pass 只表示命中预期导入错误，不是类型可用；IC、TC 的 check 各有未用依赖警告。另见 [NUMA 的真实编译失败](allocx-numa.md)。

## 证据

源码定位以 `344263e` 为准。本轮在文档候选基线 `0b31a08` 使用 Rust 1.100.1；本包代码与 `344263e` 相同。清单未禁止发布，不代表已发布或通过独立归档验证。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PLAN | crates/allocx-vm/src/pages/layout.rs:16–240，crates/allocx-vm/src/pages.rs:36–115,122–362 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OPTIONS | crates/allocx-vm/src/protocol.rs:479–623 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| INIT | crates/allocx-vm/src/vm_source.rs:73–248 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RES | crates/allocx-vm/src/reservation.rs:185–266 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ERR | crates/allocx-vm/src/reservation.rs:48–164 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | crates/allocx-vm/src/vm_source.rs:251–361 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BOUNDS | crates/allocx-vm/src/protocol.rs:324–376 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ACT | crates/allocx-vm/src/vm_source.rs:445–600 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| LEASE | crates/allocx-vm/src/vm_source.rs:660–795 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| MAINT | crates/allocx-vm/src/vm_source.rs:604–656,797–816，crates/allocx-vm/src/vm_source/maintenance.rs:29–142 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STEP | crates/allocx-vm/src/vm_source/maintenance.rs:144–272 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| REPORT | crates/allocx-vm/src/protocol.rs:381–470,628–702 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CLOSE | crates/allocx-vm/src/vm_source.rs:44–63,403–426 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STATE | crates/allocx-vm/src/reservation.rs:17–45,301–415 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| POL | crates/allocx-vm/src/protocol.rs:16–58,111–191，crates/allocx-vm/src/vm_source.rs:126–131,256–284 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OS | crates/allocx-vm/src/backend.rs:63–148,180–236,289–487 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ERRCODE | crates/allocx-vm/src/protocol.rs:60–107,147–170,193–320 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OBS | crates/allocx-vm/src/vm_source.rs:817–859，crates/allocx-vm/src/vm_source/observation.rs:31–133 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DIAG | crates/allocx-vm/src/vm_source.rs:367–383，crates/allocx-vm/src/protocol.rs:713–811，crates/allocx-vm/src/pages.rs:776–850 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| GATE | crates/allocx-vm/src/lib.rs:5–128 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| NATIVE | crates/allocx-vm/src/vm_source.rs:871–1003（仅 native 模块） | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-vm` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| MODEL | crates/allocx-vm/src/model.rs，crates/allocx-vm/src/pages.rs:469–765（含计量和未确认解除） | model | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-vm --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| REC | crates/allocx-vm/src/recovery.rs:95–657（批次故障、维护与游标） | model | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-vm --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| JOINT | crates/allocx/tests/budget_vm.rs，crates/allocx/tests/engines.rs | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx --all-features --test vm_retention --test engines --test budget_vm --test arena_tail -j 3` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| IC | crates/allocx-vm/src/lib.rs:5–97 | compile | i686-unknown-linux-gnu | `cargo check --locked --offline --all-features --target i686-unknown-linux-gnu -p allocx-vm` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| TC | crates/allocx-vm/src/lib.rs:5–97 | compile | thumbv6m-none-eabi | `cargo check --locked --offline --all-features --target thumbv6m-none-eabi -p allocx-vm` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| ID | crates/allocx-vm/src/lib.rs:99–109，desc | compile | i686-unknown-linux-gnu | `cargo check --offline --lib --target i686-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| TD | crates/allocx-vm/src/lib.rs:99–109，desc | compile | thumbv6m-none-eabi | `cargo check --offline --lib --target thumbv6m-none-eabi` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| IT | crates/allocx-vm/src/lib.rs:72–97，ty，预期 E0432 | compile-fail | i686-unknown-linux-gnu | `cargo check --offline --lib --target i686-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| TT | crates/allocx-vm/src/lib.rs:72–97，ty，预期 E0432 | compile-fail | thumbv6m-none-eabi | `cargo check --offline --lib --target thumbv6m-none-eabi` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-VM`，指[组件论证与缺口](../safety/vm-numa.md#SAFE-VM)，不是单项安全签收。
