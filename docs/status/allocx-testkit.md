# allocx-testkit：合规用例、故障注入与有界模型

测试包，仅作开发依赖，`publish=false`，不经门面导出。没有 Cargo 特性，直接依赖
`allocx-core`，使用 `std`、原子和宿主堆；不是生产后备分配器。路径省略
`allocx_testkit::`。下表「宿主」指具有所需标准库和原子类型的测试环境；
没有按 feature 隔离不支持的模块。安全列 `n/a` 不代表测试替身可违反
[分配器契约](../spec/core.md#CORE-CONFORMANCE)，也不证明被测实现安全。

## 合规运行器

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `GrantRecorder / GrantFault` | 宿主 | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：固定记录核对指针、请求与长度，另外观察输入 ceiling 和成功代次；在移交前注入拒绝或回调。 | present | exported | experimental | GRANT,GRANT-MIRI | CORE-CONFORMANCE | SAFE-TESTKIT |
| T01 | `AllocatorFactory::{create,supports}` | 宿主，Allocator 实现 Release | 新建干净实例或返回 AllocError；supports 描述布局支持域，不判断当前容量 | present | exported | unspecified | T-CONF,T-RUN | CORE-CONFORMANCE | SAFE-TESTKIT |
| T02 | `ConformanceOptions`、`ConformanceRunner::{new,run}`、`CaseFailure`、`ConformanceReport` | 宿主，F: AllocatorFactory | 先检操作数、并发活块数上限、大小和对齐，非法不创建。支持域内可资源耗尽或因 Backend 跳过；域外须报 UnsupportedLayout | present | exported | unspecified | T-CONF,T-RUN | CORE-CONFORMANCE,CORE-ERROR | SAFE-TESTKIT |
| T03 | `CapabilityConformanceRunner::{new,run_resize}`、`CapabilityReport` | 宿主，F: AllocatorFactory | 固定增长、收缩、提高对齐，核对前缀和出错后旧块；不覆盖任意多段重排 | present | exported | unspecified | T-CAP,T-RUN | CORE-RESIZE,CORE-CONFORMANCE | SAFE-TESTKIT |
| T04 | `CapabilityConformanceRunner::run_in_place_resize` | 宿主，F::Allocator: InPlaceResize | 检查同址与前缀；跳过不计成功 | present | exported | unspecified | T-CAP,T-RUN | CORE-RESIZE | SAFE-TESTKIT |
| T05 | `CapabilityConformanceRunner::run_trim` | 宿主，F::Allocator: Trim | 检查零目标及活块，另存 trim_result；报告不证明物理回收 | present | exported | unspecified | T-CAP,T-RUN | CORE-TRIM | SAFE-TESTKIT |
| T06 | `CapabilityConformanceRunner::run_inspect` | 宿主，F::Allocator: Inspect | 仅比对已报告的活块数与字节数；缺席可通过，峰值只验下界 | present | exported | unspecified | T-CAP,T-RUN | INSPECT-VALUES,CORE-CONFORMANCE | SAFE-TESTKIT |
| T07 | `InspectStatsExt::inspect_stats` | 宿主，Inspect + ?Sized | blanket；只取首节点统计，缺失时返回默认未知，不累加后代 | present | exported | unspecified | T-ROOT,T-RUN | INSPECT-TREE | SAFE-TESTKIT |
| T08 | `allocx_testkit` | thumbv6m-none-eabi | 依赖标准库，实测 E0463；不能通过关闭默认特性得到裸机版本 | present | compile-error | n/a | T-THUMB | CORE-CONFORMANCE | SAFE-TESTKIT |

## 包装器

令 `F` 表示 `FaultInjectingAllocator<A>`，`T` 表示 `TracingAllocator<A>`。两者并不等价。
`F` 使用默认替换路径，会再次调用外层申请；`T` 直接转发整次改容。
同样的上游和请求，故障注入位置或需要的记录槽数都可能不同。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| T09 | `F::{new,requests_seen,into_inner}` | 宿主 | 接管或取回 A；可选非零、从 1 开始的故障序号。计数饱和，不把序号视为永久唯一 | present | exported | unspecified | T-FAULT | CORE-CONFORMANCE | SAFE-TESTKIT |
| T10 | `F: Allocate` | 宿主，A: Allocate | 先计数，匹配则返回 Exhausted 且不触及内层 | present | exported | unspecified | T-FAULT,T-RUN | CORE-CONFORMANCE,C4 | SAFE-TESTKIT |
| T11 | `F: Release` | 宿主，A: Release | unsafe 归还精确转发；未覆盖 try_resize，默认替换可触发注入失败，旧块保留 | present | exported | unspecified | T-FAULT,T-DOMAIN | CORE-RESIZE,C5 | SAFE-TESTKIT |
| T12 | `T::{new,into_inner}`、`TraceEvent` | 宿主 | 预留有界事件区，失败 Exhausted 且不返 A。超限停止并置标志；事件带序号和请求，不存用户字节或裸地址 | present | exported | unspecified | T-TRACE,T-RUN | CORE-CONFORMANCE | SAFE-TESTKIT |
| T13 | `T::try_snapshot`、`TraceSnapshot` | 宿主 | 返回独立副本，复制可以分配；毒化报 CorruptState，保留空间失败报 Exhausted | present | exported | unspecified | T-TRACE,T-RUN | CORE-CONFORMANCE | SAFE-TESTKIT |
| T14 | `T::is_overflowed` | 宿主 | 正常和锁毒化时都读已有 overflowed 位；不能用 false 证明轨迹完整 | present | exported | unspecified | T-POISON | CORE-CONFORMANCE | SAFE-TESTKIT |
| T15 | `T: Allocate` | 宿主，A: Allocate | 返回内层结果，成功事件不携指针 | present | exported | unspecified | T-TX,T-RUN | CORE-CAPABILITY | SAFE-TESTKIT |
| T16 | `T: Release` | 宿主，A: Release | 先归还再记录；完整转发 try_resize，按单次事件记映射段数而非实际映射 | present | exported | unspecified | T-TX,T-RUN | CORE-RESIZE,C6 | SAFE-TESTKIT |
| T17 | `F / T: InPlaceResize` | 宿主，A: InPlaceResize | 直接转发原地路径，普通分配注入点不参与；T 另记录一次结果 | present | exported | unspecified | T-FAULT,T-TX | CORE-RESIZE | SAFE-TESTKIT |
| T18 | `F / T: Trim` | 宿主，A: Trim | 独占转发，保留部分进度；T 另记目标和结果 | present | exported | unspecified | T-FAULT,T-TX | CORE-TRIM | SAFE-TESTKIT |
| T19 | `F / T: Inspect` | 宿主，A: Inspect | 独立外层节点附计数，内层保持子树，不合算 | present | exported | unspecified | T-FAULT,T-TX,T-RUN | INSPECT-TREE | SAFE-TESTKIT |

`is_overflowed` 的注释称锁毒化视为溢出，但分支实际读取旧标志。这里只记录差异，
不把注释或当前分支当作新保证。未人为触发毒化。

## 模型

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| T20 | `ModelConfig`、`ModelFactory::new`、`ModelAllocator::{new,config,supports}` | 宿主 | 实例创建时备齐固定记录和整块区域；几何非法报 UnsupportedLayout，储备不足报 Exhausted | present | exported | unspecified | T-MODEL,T-RUN | CORE-CONFORMANCE | SAFE-TESTKIT |
| T21 | `ModelAllocator: Allocate` | 宿主 | 声明域外拒绝；无记录槽与无连续区间分别报 MetadataExhausted、Exhausted；锁毒化报 CorruptState | present | exported | unspecified | T-ALLOC,T-RUN | CORE-ERROR,C4 | SAFE-TESTKIT |
| T22 | `ModelAllocator: Release::release`、Drop | 宿主 | 按指针和请求移除对应记录；锁不可用时保守退出。有活记录时 Drop 不释放整块区域 | present | exported | unspecified | T-ALLOC | C5,C6 | SAFE-TESTKIT |
| T23 | `ModelAllocator: Release::try_resize` | 宿主 | 另找不交叠区间，按调用者给定映射复制后复用原记录槽；失败不提交 | present | exported | unspecified | T-MOVE,T-DOMAIN | CORE-RESIZE,C8 | SAFE-TESTKIT |
| T24 | `ModelAllocator: InPlaceResize` | 宿主 | 核对新对齐、末端和其他记录后才原址替换请求 | present | exported | unspecified | T-MOVE,T-RUN | CORE-RESIZE,C8 | SAFE-TESTKIT |
| T25 | `ModelAllocator: Trim` | 宿主 | 固定整区，正常完成量为零；非零目标且锁毒化时返回零进度错误 | present | exported | unspecified | T-OBS,T-RUN | CORE-TRIM | SAFE-TESTKIT |
| T26 | `ModelAllocator: Inspect` | 宿主 | 区长同时用于保留、预留、提交三种模型口径；锁错返回未知，不反映 OS 驻留 | present | exported | unspecified | T-OBS,T-RUN | INSPECT-VALUES | SAFE-TESTKIT |

## 证据

本机默认运行 15 个单元用例和 3 个域用例。T-I686 只交叉检查；裸机条目记实际构建失败，
不是“负测通过”或生产包失败。泛型运行器未穷举任意供应方和并发交错。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
| T-ROOT | crates/allocx-testkit/src/lib.rs:1-37 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-CONF | crates/allocx-testkit/src/conformance.rs:6-59,105-217,298-373 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-CAP | crates/allocx-testkit/src/capabilities.rs:15-27,62-537,562-621 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-FAULT | crates/allocx-testkit/src/fault.rs:13-122 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-TRACE | crates/allocx-testkit/src/trace.rs:40-198 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-POISON | crates/allocx-testkit/src/trace.rs:200-205 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-TX | crates/allocx-testkit/src/trace.rs:222-315 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-MODEL | crates/allocx-testkit/src/model.rs:16-23,51-102,402-425 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-ALLOC | crates/allocx-testkit/src/model.rs:181-253 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-MOVE | crates/allocx-testkit/src/model.rs:254-363 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-OBS | crates/allocx-testkit/src/model.rs:367-399 | source-only | std | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| T-RUN | crates/allocx-testkit/src/conformance.rs:482; crates/allocx-testkit/src/capabilities.rs:670; crates/allocx-testkit/src/model.rs:461; crates/allocx-testkit/src/trace.rs:354; crates/allocx-testkit/src/fault.rs:131 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-testkit | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| T-DOMAIN | crates/allocx-testkit/tests/domain.rs:62,194,201 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-testkit | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| T-I686 | crates/allocx-testkit/src/lib.rs:1 | compile | i686-unknown-linux-gnu | cargo check --locked --offline -p allocx-testkit --all-features --target i686-unknown-linux-gnu | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| T-THUMB | crates/allocx-testkit/src/lib.rs:1 | compile | thumbv6m-none-eabi | cargo check --locked --offline -p allocx-testkit --all-features --target thumbv6m-none-eabi | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | fail |

本页安全列如列出 `SAFE-TESTKIT`，指[组件论证与缺口](../safety/core.md#SAFE-TESTKIT)，不是单项安全签收。
