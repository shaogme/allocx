# allocx-arena：末块与帧退出的选择

[包清单](../../crates/allocx-arena/Cargo.toml) · [公开入口](../../crates/allocx-arena/src/lib.rs) · [规范](../spec/arena.md)

生产库，`no_std`，可直接依赖。默认特性为空；无独立系统目标门。

## 操作与配置

路径相对 `allocx_arena::`。默认即能使用三种尾策略。`inspect-ext` 控制诊断描述符，`diagnostic-events` 控制附加记账。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A01 | `Arena<S,P=Bump,N=1>; TailPolicy, Bump, TailResize, TailReclaim` | 默认 | 策略封闭，构造仍传值；默认不追踪尾块，另两种最多记一块。Arena 不是 Sync。 | present | exported | unspecified | BASE,POLICY,TEST | ARENA-SEGMENTS,ARENA-TAIL | SAFE-ARENA |
| A02 | `Arena::try_new_in` | N=1 | 首段按传入请求取得，实际租约全长可用。 | present | exported | unspecified | INIT,TEST | ARENA-SEGMENTS | SAFE-ARENA |
| A03 | `Arena::try_chunked_in` | 默认 | 首段按阶取得，最多 N 段。零目录或非法阶拒绝；超出单段的请求不能跨段分配。 | present | exported | unspecified | INIT,TEST,JOINT | ARENA-SEGMENTS | SAFE-ARENA |
| A04 | `ArenaInitError::{error,alloc_error,into_source}` | 默认 | 能取原来源和错误，首段发布失败先归还租约。 | present | exported | unspecified | INIT,TEST | ARENA-SEGMENTS | SAFE-ARENA |
| A05 | `Arena::{metadata_layout,capacity,used,live_blocks,chunk_count,blocked_scopes}` | 默认 | 布局只指内联状态。段数含备用，used 含填充与失效空洞；阻断累计不随帧回退。 | present | exported | unspecified | VIEW,TEST | ARENA-SEGMENTS,ARENA-SCOPE | SAFE-ARENA |
| A06 | `Arena::try_reset; ArenaResetError` | 默认 | 独占复位；有活块返回 OutstandingAllocations，不退租、不析构元素。 | present | exported | unspecified | VIEW,TEST | ARENA-RETIRE | SAFE-ARENA |
| A07 | `Arena::try_scope; Scope::try_scope` | 默认 | 顶层需独占。暂停的父帧或来源忙时 WouldBlock；深度溢出 MetadataExhausted。 | present | exported | unspecified | SCOPE,REENTRY | ARENA-SCOPE | SAFE-ARENA |
| A08 | `ScopeOutcome<R>; Drop for Scope` | 默认 | Rewound 与 OutstandingAllocations 都交回 R。遗留块阻断祖先，展开也检查；无 abort 清理保证。 | present | exported | unspecified | SCOPE,JOINT | ARENA-SCOPE | SAFE-ARENA |
| A09 | `Arena / Scope: Allocate, Zeroed` | 默认 | 来源回调忙或帧暂停不可前进。先试顶段，再备用；分段根层还可复用栈中整空段。已无可增段时 Exhausted。 | present | exported | unspecified | GROW,REENTRY | ARENA-SEGMENTS,ARENA-SCOPE | SAFE-ARENA |
| A10 | `Arena / Scope: Release::release` | 默认 | unsafe；仅归还本域块。来源回调和子帧期间仍可归还；匹配末块仅 TailReclaim 退含填充的游标。 | present | exported | unspecified | TAIL,REENTRY,JOINT | C5,ARENA-TAIL | SAFE-ARENA |
| A11 | `Arena / Scope: Release::try_resize` | 默认 | unsafe；同偏移映射才有机会改末块，未命中退回原端点分配、复制、释放，失败留旧块。 | present | exported | unspecified | TAIL,TEST,JOINT | C8,ARENA-TAIL | SAFE-ARENA |
| A12 | `Arena: Trim` | 默认 | 整空段按原长释放，非零目标可超出，错误携已完成量。 | present | exported | unspecified | RET,JOINT | C9,ARENA-RETIRE | SAFE-ARENA |
| A13 | `Arena::try_into_source / Drop` | 默认 | Released 给 S；有活块或清退失败则 Busy 返回引擎。析构尝试清退空段，不猜测遗忘块。 | present | exported | unspecified | RET,TEST | ARENA-RETIRE | SAFE-ARENA |
| A14 | `Arena::try_reclaim_free` | S: ReclaimFree | 原样转发目标、进度和错误，不先退段。 | present | exported | unspecified | RET | ARENA-RETIRE | SAFE-ARENA |
| A15 | `Arena::try_purge_step` | S: PurgeStep | 受限维护，原样转发，不先退段。 | present | exported | unspecified | RET,JOINT | ARENA-RETIRE | SAFE-ARENA |
| A16 | `Arena: Inspect` | 默认 | 读取 live_blocks 与租约实长；内部借用冲突用未知值。 | present | exported | unspecified | OBS,TEST | ARENA-SEGMENTS | SAFE-ARENA |
| A17 | `diag::{USED,CAPACITY,BLOCKED,REQUESTED,PADDING,DEAD}` | feature = "inspect-ext" | 导出六个定义；前两者读位置，BLOCKED 为累计计数，饱和与下界另报。 | present | exported | unspecified | OBS,TEST | ARENA-SCOPE | SAFE-ARENA |
| A18 | `diag 扩展读数 REQUESTED / PADDING / DEAD` | inspect-ext + diagnostic-events | 采集请求量；后两项按需共享段扫描，预算不足或计数失真不推算精确值。 | present | exported | unspecified | OBS,TEST | ARENA-SCOPE | SAFE-ARENA |
| A19 | `diag` | 未开 inspect-ext | 无描述符；只有 inspect-ext 而无事件时上行三项不可当作精确零。 | present | not-exported | unspecified | OBS | ARENA-SCOPE | SAFE-ARENA |
| A20 | `任意公开 checkpoint / Scope: Trim / InPlaceResize` | 全部 | 帧标记不对外；作用域不能清退段；尾部优化不是保证原地调整。 | absent | not-exported | n/a | BASE,TAIL,RET | ARENA-SCOPE,ARENA-TAIL | n/a |

## 两个容易混淆的结果

- 来源授予 96 KiB 对齐区间。单段构造管理 96 KiB；分段按 16 阶构造仅管理 64 KiB。即使二者的 `N` 都是 1，退租仍都按 96 KiB 计。
- 依次分配 a、b，再释放 b、a，`TailReclaim` 也不保证回到零。子帧释放父域旧块后，回退不能用旧快照复活这块。事件开启时的填充快照只恢复与位置相关的统计，不改变活块判定。

[重入测试](../../crates/allocx-arena/tests/source_reentry.rs)检查旧块释放、递归忙和冗余租约；[嵌套与展开](../../crates/allocx/tests/arena_tail.rs)另验阻断、父域与类型化所有者。

## 证据

源码定位以 `344263e` 为准。本轮在文档候选基线 `0b31a08` 使用 Rust 1.100.1；本包代码与 `344263e` 相同。清单未禁止发布，不代表已发布或通过独立归档验证。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| BASE | crates/allocx-arena/src/lib.rs:8–26,406–442 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| POLICY | crates/allocx-arena/src/policy.rs:3–127 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| INIT | crates/allocx-arena/src/lib.rs:31–58,444–502 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | crates/allocx-arena/src/lib.rs:505–548 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SCOPE | crates/allocx-arena/src/lib.rs:339–382,552–587,722–758 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| GROW | crates/allocx-arena/src/lib.rs:121–207,590–640,760–770,811–816 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| TAIL | crates/allocx-arena/src/lib.rs:210–336,644–679,772–800,819–847 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RET | crates/allocx-arena/src/lib.rs:680–714,803–807,851–875 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OBS | crates/allocx-arena/src/lib.rs:877–990 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| TEST | crates/allocx-arena/tests/arena.rs，crates/allocx-arena/tests/retained.rs，crates/allocx-arena/tests/model.rs | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-arena --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| REENTRY | crates/allocx-arena/tests/source_reentry.rs | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-arena` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| JOINT | crates/allocx/tests/arena_tail.rs，crates/allocx/tests/engines.rs，crates/allocx/tests/vm_retention.rs | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx --all-features --test vm_retention --test engines --test budget_vm --test arena_tail -j 3` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-ARENA`，指[组件论证与缺口](../safety/engines.md#SAFE-ARENA)，不是单项安全签收。
