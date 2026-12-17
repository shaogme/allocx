# allocx-buddy：根、链接编码与目录预算

[包清单](../../crates/allocx-buddy/Cargo.toml) · [公开入口](../../crates/allocx-buddy/src/lib.rs) · [规范](../spec/buddy.md)

生产库，`no_std`，可直接依赖。默认特性为空。没有额外的系统目标门；指针宽度和布局会影响有效几何。

## 操作与配置

路径相对 `allocx_buddy::`。三个开关独立：`diagnostics` 记录路径工作，`diagnostic-events` 记录拆分合并，`inspect-ext` 负责扩展导出。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `Buddy: Allocate + Release` | 默认 | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：从活根签发至本阶末端或更低上限；同阶相容且不改位时可续签。 | present | exported | experimental | GRANT,GRANT-MIRI | BUDDY-ALLOCATE | SAFE-BUDDY |
| B01 | `BuddyOptions; Geometry::{try_new,root_limit,options,bitmap_bytes}` | 默认 | 检查根数 1 至 Directory::LIMIT、根阶 H、最小阶 m、根布局及总容量；不验证具体链接编码。 | present | exported | unspecified | GEO,META | BUDDY-GEOMETRY | SAFE-BUDDY |
| B02 | `Geometry::metadata_plan<C>; MetadataPlan, Offsets, Links, Native` | 默认 | 链接类型封闭。验证最小块可放两个链接、全表可表示；失败 UnsupportedLayout，不取表。 | present | exported | unspecified | GEO,META | BUDDY-GEOMETRY,BUDDY-DIRECTORY | SAFE-BUDDY |
| B03 | `Index16 / Index32` | 显式选用 | 紧凑链头和双链接须在所有根上保留空哨兵；超限拒绝，不自动升级。 | present | exported | experimental | GEO,META | BUDDY-GEOMETRY | SAFE-BUDDY |
| B04 | `Metadata; Inline<N,MAP,ORDERS,C>::new / Default; Inline4K / Inline64K` | 默认 | N 须与计划相等，每根图与各阶头均须足量；不足先报 MetadataExhausted。策略令牌本身不等于表的空间。 | present | exported | unspecified | ST,META | BUDDY-DIRECTORY | SAFE-BUDDY |
| B05 | `Borrowed::new / into_buffer` | 默认 | 借入原首址的完整缓冲；短表 MetadataExhausted，错位 UnsupportedLayout。 | present | exported | unspecified | ST,META | BUDDY-DIRECTORY | SAFE-BUDDY |
| B06 | `Allocated::new / into_allocator` | A: Release | 安全入口，单独申请表；失败或解绑按原指针与请求交还。 | present | exported | unspecified | ST,META | BUDDY-DIRECTORY | SAFE-BUDDY |
| B07 | `BudgetedDirectory::new / into_parts` | Metadata 端口 | 按实际表预留量准入；首根失败可撤销绑定，清退至零不退表费。 | present | exported | unspecified | ST,META | BUDDY-DIRECTORY | SAFE-BUDDY |
| B08 | `Buddy<S,M>::try_new_in` | S: ExtentSource；M: Metadata | 参数为来源、几何、策略。先表后首根；发布拒绝归还原租约并解绑。 | present | exported | unspecified | BIND,META | BUDDY-DIRECTORY | SAFE-BUDDY |
| B09 | `BuddyInitError::{alloc_error,stage,budget,into_parts}; Budget, InitStage, StorageKind` | 默认 | 区分布局、根数、图、头、长度、对齐、表申请、取根和发布；保留后端域及可选差额，两输入均可取回。 | present | exported | unspecified | ST,BIND,META | BUDDY-DIRECTORY | SAFE-BUDDY |
| B10 | `Buddy: Allocate / Zeroed` | 默认 | 超根 UnsupportedLayout；有效请求递归忙 WouldBlock；无可用块且根数达限 Exhausted，否则尝试增长并保留来源错误。 | present | exported | unspecified | GROW,OPS,META | BUDDY-ALLOCATE | SAFE-BUDDY |
| B11 | `Buddy: Release::release` | 默认 | unsafe，按当前精确请求恢复阶；成员位确认后摘链，只在同根内合并，不回调来源。 | present | exported | unspecified | FREE,OPS,JOINT | C5,BUDDY-COALESCE | SAFE-BUDDY |
| B12 | `Buddy: Release::try_resize / InspectableRelease` | 默认 | unsafe。当前实现可在同阶活块上保留原偏移；跨阶或重排用分离复制。成功只认返回指针与新请求，失败保留原块。 | present | exported | unspecified | CORE,RESIZE,REUSE,PROVENANCE | C5,C8,C11,BUDDY-ALLOCATE | SAFE-BUDDY |
| B13 | `Buddy: Trim` | 默认 | 无活块的完整根摘出后才归还。报告按原长度，错误保留已完成部分。 | present | exported | unspecified | EXIT,OPS,JOINT | C9,BUDDY-RETIRE | SAFE-BUDDY |
| B14 | `Buddy::try_into_parts / Drop` | 默认 | Released 返回 (S,M)；有活块、清退错误或残根均可得到 Busy(self)。析构只尝试空根。 | present | exported | unspecified | EXIT,META | BUDDY-RETIRE | SAFE-BUDDY |
| B15 | `Buddy::try_reclaim_free` | S: ReclaimFree | 向来源转发目标，保留来源的报告与错误，不自动退根。 | present | exported | unspecified | EXIT,JOINT | BUDDY-RETIRE | SAFE-BUDDY |
| B16 | `Buddy::try_purge_step` | S: PurgeStep | 另需受限维护能力，传递 limits，不等于清退。 | present | exported | unspecified | EXIT | BUDDY-RETIRE | SAFE-BUDDY |
| B17 | `Buddy::{metadata_usage,root_count,capacity,live_blocks}; MetadataUsage; Inspect` | 默认 | 分别给表、句柄、受管容量与实际租约保留量；基础观察在借用冲突时不填精确零。 | present | exported | unspecified | OBS,META | BUDDY-GEOMETRY,BUDDY-DIRECTORY | SAFE-BUDDY |
| B18 | `Buddy::{membership_checks,lookup_branches}` | feature = "diagnostics" | 只计伙伴成员检查与索引分支；不包含整个请求成本。 | present | exported | unspecified | OBS,OPS | BUDDY-COALESCE | SAFE-BUDDY |
| B19 | `diag::{LARGEST_BLOCK,FREE_BLOCKS,FREE_BYTES,SPLITS,MERGES,CHECKS,BRANCHES}` | feature = "inspect-ext" | 最大块按掩码；绝对阶空闲块与空闲总字节共享按需扫描，预算不足不强制执行。 | present | exported | unspecified | SCAN,DETAIL | BUDDY-COALESCE | SAFE-BUDDY |
| B20 | `diag::SPLITS / MERGES 的历史读数` | inspect-ext + diagnostic-events | 开采集才有历史；未采集不视为零。 | present | exported | unspecified | SCAN,OPS,DETAIL | BUDDY-ALLOCATE,BUDDY-COALESCE | SAFE-BUDDY |
| B21 | `diag::CHECKS / BRANCHES 的读数` | inspect-ext + diagnostics | 取路径计数；溢出标饱和，与拆分合并历史分开。 | present | exported | unspecified | SCAN,OPS | BUDDY-COALESCE | SAFE-BUDDY |
| B22 | `Buddy: Send` | S: Send 且 M: Send | 移动不改变根；不直接提供 Sync。 | present | exported | unspecified | EXIT,DOC | C10,BUDDY-DIRECTORY | SAFE-BUDDY |
| B23 | `Buddy<S, const N> / 两参 try_new_in / try_growing_in / 静态 metadata_layout` | 所有配置 | 改用显式绑定和几何计划，不沿用旧参数位置。 | removed | not-exported | n/a | BIND,EXPORT | BUDDY-DIRECTORY | n/a |
| B24 | `InPlaceResize` | 所有配置 | 没有同址调整承诺。 | absent | not-exported | n/a | FREE,CORE | C8 | n/a |

## 如何估算目录

每根有 `L = 2^(H−m)` 个叶位，每根图占 `ceil((2L−1)/8)` 字节，总表至少放 N 份。另有每根的租约、计数、键和索引、共用链头及填充。内联图超配按实际步长计，外借区按全长计，最小表布局不含句柄中的控制区。不能把内联表再加到句柄大小上。

`Inline4K` 与 `Inline64K` 分别是 `Inline<1,64,9>` 和 `Inline<1,1024,13>`。紧凑 q 位编码要求 `N × L ≤ 2^q − 1`。例如 H=16、m=4、N=16 共 65,536 个叶位，几何本身可以成立，`Index16` 却没有空哨兵可用。[几何及恢复测试](../../crates/allocx-buddy/tests/metadata.rs)分别覆盖这两类判断。

选块、归还的成本受地址定位深度及 H−m 阶跨度约束，不含取根、表初始化、回调和按需统计。改容另外检查 k 段映射，最坏 O(k²)，同阶命中不走空闲链。[引擎组合测试](../../crates/allocx/tests/engines.rs)另验同根合并与完整租约。

[精确预留回归](../../crates/allocx/tests/same_class_resize.rs)中，64 KiB 根只剩最后一块 4 KiB 时，24 B 元素的向量从 128 项预留到 129 项不再申请第二块。170→171 项超过这一阶，仍可能失败。多给的地址空间不代表可读写容量；常规增长策略和外层准入不变。

## 证据

早期源码定位以 `344263e` 为准，`0b31a08` 为同版测试记录。改容证据单列 `347e5cb`：原生 Rust 1.100.1，严格来源 Miri 0.1.0（`995a63205e`）。行号和结论以各行版本为准。清单未禁止发布，不代表已发布或通过独立归档验证。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| RESIZE | crates/allocx-buddy/src/lib.rs:252–270,438–466；crates/allocx-buddy/src/engine.rs:308–335 | source-only | 同上表 | n/a | 347e5cbb3e720a1e4c4398148588564847fd264a | unknown |
| REUSE | crates/allocx/tests/same_class_resize.rs | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test same_class_resize` | 347e5cbb3e720a1e4c4398148588564847fd264a | pass |
| PROVENANCE | crates/allocx-buddy/src/lib.rs（第二根、相邻借用和窄指针） | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-buddy --all-features --lib resize_` | 347e5cbb3e720a1e4c4398148588564847fd264a | pass |
| GEO | crates/allocx-buddy/src/geometry.rs:14–225 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| EXPORT | crates/allocx-buddy/src/lib.rs:1–39 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ST | crates/allocx-buddy/src/storage.rs:20–97,121–235,241–360,494–634 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BIND | crates/allocx-buddy/src/lib.rs:58–106,183–238 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| GROW | crates/allocx-buddy/src/lib.rs:241–250,341–369,385–405；crates/allocx-buddy/src/engine.rs:239–302 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| FREE | crates/allocx-buddy/src/lib.rs:407–416；crates/allocx-buddy/src/engine.rs:121–238,303–343 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CORE | crates/allocx-core/src/contracts.rs:69–84,105–210；crates/allocx-core/src/capabilities.rs:13–15 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| EXIT | crates/allocx-buddy/src/lib.rs:304–338,371–381,420–445；crates/allocx-buddy/src/engine.rs:344–369 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OBS | crates/allocx-buddy/src/lib.rs:110–126,253–302,447–484 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SCAN | crates/allocx-buddy/src/lib.rs:714–738；crates/allocx-buddy/src/engine.rs:465–559 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| META | crates/allocx-buddy/tests/metadata.rs:55,143,164,214,312,380,451,483,547,605 | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-buddy` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| OPS | crates/allocx-buddy/tests/buddy.rs，crates/allocx-buddy/src/lib.rs（根内、跨根与清退测试） | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-buddy --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| DOC | crates/allocx-buddy/src/lib.rs:134–182，crates/allocx-buddy/src/storage.rs:129–138 | compile-fail | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-buddy` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| DETAIL | crates/allocx-buddy/tests/buddy.rs（detail_scans_maps_once_and_accounts_levels） | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --offline --locked -p allocx-buddy -p allocx-slab --features inspect-ext --test buddy --test slab detail_` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| JOINT | crates/allocx/tests/engines.rs，crates/allocx/tests/vm_retention.rs | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx --all-features --test vm_retention --test engines --test budget_vm --test arena_tail -j 3` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-BUDDY`，指[组件论证与缺口](../safety/engines.md#SAFE-BUDDY)，不是单项安全签收。
