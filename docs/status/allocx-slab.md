# allocx-slab：区分页定位、槽查找和页归还

[包清单](../../crates/allocx-slab/Cargo.toml) · [公开入口](../../crates/allocx-slab/src/lib.rs) · [规范](../spec/slab.md)

生产库，`no_std`，可直接依赖。默认特性为空。仅 `window` 引入可选来源依赖；有效布局依目标字长而异。

## 操作与配置

路径相对 `allocx_slab::`。`Slab` 与 `WindowSlab` 是公开 `Engine` 的两个别名。页面来源与目录存储是独立选择；窗口、不带上游回调的工作量计数、诊断导出和事件采集各有开关。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `Slab / WindowSlab: Allocate + Release` | 通用；窗口另需 slab-window | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：只授权槽载荷，不含步长填充。同槽续签按精确请求更新诊断。 | present | exported | experimental | GRANT,GRANT-MIRI | SLAB-SLOTS | SAFE-SLAB |
| S01 | `SlabOptions; PageLayout::{try_new,slots,stride,data_offset,bitmap_words,summary_levels,level_words}` | 默认 | 非零槽和合法 Layout；不够一槽拒绝。bitmap_words 含摘要不含活数，越层返回 None。 | present | exported | unspecified | PAGE,BASE | SLAB-GEOMETRY | SAFE-SLAB |
| S02 | `IndexedPlan::{try_new,directory_layout,limit,page_layout}` | 默认 | 按可同时登记的页数 N。N=0 报 MetadataExhausted；超 2³¹−1、总槽数或布局不可表示则 UnsupportedLayout。 | present | exported | unspecified | PLAN,BASE | SLAB-DIRECTORY | SAFE-SLAB |
| S03 | `WindowPlan::{try_new,directory_layout,limit,page_layout}` | feature = "window" | 按位置含洞，N≤u32::MAX，起点须页对齐，端点、总槽数、表布局均受检。 | present | exported | unspecified | PLAN,WIN | SLAB-WINDOW | SAFE-SLAB |
| S04 | `WindowPlan, WindowSlab` | 未开 window | 没有导出，非运行期的“不支持”。 | present | not-exported | unspecified | ROOT | SLAB-WINDOW | SAFE-SLAB |
| S05 | `Inline<N>::new; Engine::metadata_layout` | 内联 | 布局为内联状态，非整个句柄；普通默认容量为 16 页。 | present | exported | unspecified | PLAN,BIND,BASE | SLAB-DIRECTORY | SAFE-SLAB |
| S06 | `Borrowed::new / into_buffer` | 默认 | 传上限与完整借区；短表与错位分别拒绝，额外尾部不扩容，取回全区。 | present | exported | unspecified | STORE,BASE | SLAB-DIRECTORY | SAFE-SLAB |
| S07 | `Allocated::new / into_allocator` | R: Release | 策略令牌安全构造；独立表实际绑定见专用 unsafe 入口。 | present | exported | unspecified | STORE,BASE | SLAB-DIRECTORY | SAFE-SLAB |
| S08 | `Slab::try_new_in / try_indexed_in` | 通用供页 + 内联或借入 | 前者固定 Inline<16>。后者显式策略；均不在构造时取页。 | present | exported | unspecified | BIND,BASE | SLAB-DIRECTORY | SAFE-SLAB |
| S09 | `Slab::try_indexed_allocated_in` | 通用供页 + 独立目录 | unsafe；一次取表，调用者证明表与数据全程不相交、析构不相互失效且不递归。 | present | exported | unspecified | BIND,BASE | SLAB-DIRECTORY | SAFE-SLAB |
| S10 | `WindowSlab::try_in_window` | window + 窗口供页 + 内联或借入 | 按基址定位，起点不必有映射；窗口外租约原样退回，长尾仍属原租约。 | present | exported | unspecified | BIND,MODE,WIN,JOINT | SLAB-WINDOW | SAFE-SLAB |
| S11 | `WindowSlab::try_window_allocated_in` | window + 窗口供页 + 独立目录 | unsafe；隔离义务覆盖完整租约，在窗口外的尾部也不例外。 | present | exported | unspecified | BIND,WIN | SLAB-WINDOW,SLAB-DIRECTORY | SAFE-SLAB |
| S12 | `SlabInitError::{stage,budget,alloc_error,into_parts}; Budget, StorageKind, InitStage` | 默认 | 区分页、容量、窗口、表布局、借区大小、对齐与表申请；可取双方输入与可选差额。 | present | exported | unspecified | ROOT,PLAN,BASE | SLAB-DIRECTORY | SAFE-SLAB |
| S13 | `SlabInitError::into_upstream` | 仅内联 | 只取上游，不会舍弃外部策略。 | present | exported | unspecified | ROOT | SLAB-DIRECTORY | SAFE-SLAB |
| S14 | `BudgetedDirectory::new / into_parts` | Metadata 端口 | 按实际绑定量结算，保留本地或独立组合的安全边界；解绑才退。 | present | exported | unspecified | STORE,WIN | SLAB-DIRECTORY | SAFE-SLAB |
| S15 | `BudgetedPages::new / into_parts` | 普通 Release + Page 端口 | 预留页长和页内前缀两项；归还原请求后冲销。 | present | exported | unspecified | CHARGE,WIN | SLAB-RETIRE | SAFE-SLAB |
| S16 | `BudgetedPages 窗口供给` | window + BoundedExtentSource + Page 端口 | 用报价上界准入，按实租全长与前缀结算。未计量窗口只需 ExtentSource。 | present | exported | unspecified | CHARGE,MODE,WIN | SLAB-WINDOW,SLAB-RETIRE | SAFE-SLAB |
| S17 | `Engine: Allocate / Zeroed` | 默认 | 超规格 UnsupportedLayout，忙 WouldBlock；需增页且满表才 MetadataExhausted。两次回调后都要重查空槽。 | present | exported | unspecified | OPS,FULL | SLAB-SLOTS | SAFE-SLAB |
| S18 | `Engine: Release::release` | 默认 | unsafe；先有合法归还，才由原页和槽偏移维护占用与页队列；不回调上游。 | present | exported | unspecified | OPS,FULL | C5,SLAB-SLOTS | SAFE-SLAB |
| S19 | `Engine: Release::try_resize / InspectableRelease` | 默认 | unsafe。当前实现在原槽内支持同偏移调整；换位走分离复制，失败保留旧指针、请求和内容。 | present | exported | unspecified | CORE,RESIZE,REUSE,PROVENANCE | C5,C8,C11,SLAB-SLOTS | SAFE-SLAB |
| S20 | `Engine: Trim` | 默认 | 仅确认空页，按上游整个持有物计量，错误保留进度。 | present | exported | unspecified | CLOSE,FULL,JOINT | C9,SLAB-RETIRE | SAFE-SLAB |
| S21 | `Engine::try_into_parts / Drop; CloseOutcome` | 默认 | Busy 原样保留不清退，Failed 交回引擎与 TrimError，Released 交回上游与策略。析构不代管活槽。 | present | exported | unspecified | CLOSE,BASE | SLAB-RETIRE | SAFE-SLAB |
| S22 | `Engine::{metadata_usage,slot_capacity_per_page,page_count}; MetadataUsage; Inspect` | 默认 | 表的最小布局、实际预留、控制区、句柄、整份页面与活槽分别记录，不能重计内联表或页头。 | present | exported | unspecified | OBS,WIN | SLAB-DIRECTORY,SLAB-GEOMETRY | SAFE-SLAB |
| S23 | `Work; Engine::work / diagnostics` | feature = "diagnostics" | work 只含释放定位探测和选槽读数；详情另计传播、初始化与整页收发。 | present | exported | unspecified | PAGE,OBS,FULL | SLAB-SLOTS | SAFE-SLAB |
| S24 | `diag::{EMPTY_PAGES,OCCUPANCY,PREFIX,REQUESTED,TAIL,VACANT,WASTE}` | feature = "inspect-ext" | 目录扫描预扣 N。未采事件时内部碎片只给区间，空槽空间另计。 | present | exported | unspecified | OBS,DETAIL | SLAB-GEOMETRY | SAFE-SLAB |
| S25 | `diag::REQUESTED / WASTE 精确读数` | inspect-ext + diagnostic-events | 同槽成功按精确请求先减旧再加新。记账失真后仍不可用；不从页数反推请求量。 | present | exported | unspecified | OBS,RESIZE,PROVENANCE | SLAB-GEOMETRY | SAFE-SLAB |
| S26 | `Engine: Send` | 上游与策略均 Send | 可移动，不直接提供 Sync；外层同步是另一能力。 | present | exported | unspecified | CLOSE,DOC,FULL | C10,SLAB-DIRECTORY | SAFE-SLAB |
| S27 | `Slab<A,const N> / 旧页头沿用` | 全部 | 改为存储策略类型；已有活槽不能直接重解释。 | removed | not-exported | n/a | ROOT | SLAB-DIRECTORY | n/a |
| S28 | `InPlaceResize` | 全部 | 没有原地增缩保证。 | absent | not-exported | n/a | CORE,OPS | C8 | n/a |

## 选槽读取与更新

令 P 为页字节数，W 为机器字位数，T 为填充后的槽步长。页取满足下式的最大正槽数 S：

```text
q₀ = ceil(S / W)
q₀ ≤ 2 时 h = 0；否则 qᵢ₊₁ = ceil(qᵢ / W)，直到 qₕ = 1
offset = align_up((1 + Σ qᵢ) × sizeof(usize), slot_align)
offset + S × T ≤ P
```

已有可用页的定位读取上界分两段：**h=0 时是 q₀ 个字；h>0 时是 h+1 个字**。例：64 位，P=128，槽长和对齐均为 1，得到 S=104、offset=24、q₀=2、h=0。前 64 个槽被占后，第 65 个槽要查看两个字，不能统一写成 h+1。位变化向上传播最多 h 层，另计重读和修改；新页直接占槽 0，初始化不是查找。

[占用图实现](../../crates/allocx-slab/src/bitmap.rs)和[实页工作量测试](../../crates/allocx-slab/tests/slab.rs)区分这几项工作。普通页按页号经 Patricia 查找；窗口仅需位置、原租约与队列，不另留通用索引列。窗口 O(1) 的是定位，不是整次归还。

占用六桶为 0、(0,25%]、(25%,50%]、(50%,75%]、(75%,100%)、100%。有 l 个活槽时，无请求历史只能估计内部碎片在 `[l × (T − slot_size), l × (T − 1)]`；有精确请求量才可用 `l × T − 请求和`。页尾不含窗口租约在 P 之外的尾部。

[单槽回归](../../crates/allocx/tests/same_class_resize.rs)中，页长 64 B、槽 25 B、对齐 8 B、步长 32 B。17→24→25 B 不取新页，26 B 仍不支持；步长尾部不是容量。若队列需要移动一段或两段，单槽不足时仍要拒绝，保留原来的顺序和头部。

## 证据

早期源码定位以 `344263e` 为准，`0b31a08` 为同版测试记录。改容证据单列 `347e5cb`：原生 Rust 1.100.1，严格来源 Miri 0.1.0（`995a63205e`）。行号和结论以各行版本为准。清单未禁止发布，不代表已发布或通过独立归档验证。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
| RESIZE | crates/allocx-slab/src/lib.rs:351–381,587–612,771–810；crates/allocx-slab/src/bitmap.rs:168–188 | source-only | 同上表 | n/a | 347e5cbb3e720a1e4c4398148588564847fd264a | unknown |
| REUSE | crates/allocx/tests/same_class_resize.rs | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test same_class_resize` | 347e5cbb3e720a1e4c4398148588564847fd264a | pass |
| PROVENANCE | crates/allocx-slab/tests/directory.rs（多活槽、窗口洞、请求总账和窄指针） | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-slab --all-features --test directory` | 347e5cbb3e720a1e4c4398148588564847fd264a | pass |
| ROOT | crates/allocx-slab/src/lib.rs:1–56,88–128,177–219 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PAGE | crates/allocx-slab/src/bitmap.rs:16–158,176–358 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PLAN | crates/allocx-slab/src/storage.rs:26–90,249–393 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STORE | crates/allocx-slab/src/storage.rs:397–607,609–725 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BIND | crates/allocx-slab/src/lib.rs:426–554 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| MODE | crates/allocx-slab/src/mode.rs:116–270 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CHARGE | crates/allocx-slab/src/mode.rs:272–355 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OPS | crates/allocx-slab/src/lib.rs:239–395,556–593,680–717 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CLOSE | crates/allocx-slab/src/lib.rs:397–424,644–676,720–749 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CORE | crates/allocx-core/src/contracts.rs:69–84,105–210；crates/allocx-core/src/capabilities.rs:13–15 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| OBS | crates/allocx-slab/src/lib.rs:596–640,751–952 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BASE | crates/allocx-slab/tests/directory.rs:101,139,185,239,296,315 | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-slab` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| DOC | crates/allocx-slab/src/lib.rs:149–177，crates/allocx-slab/src/storage.rs:94–129 | compile-fail | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-slab` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| WIN | crates/allocx-slab/tests/directory.rs:355,395,466,486,540,588 | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-slab --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| FULL | crates/allocx-slab/tests/slab.rs:272,364,408,492,531,594,661,717，crates/allocx-slab/src/bitmap.rs:388–530 | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-slab --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| DETAIL | crates/allocx-slab/tests/slab.rs:717 | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --offline --locked -p allocx-buddy -p allocx-slab --features inspect-ext --test buddy --test slab detail_` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| JOINT | crates/allocx/tests/engines.rs:366,408 | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx --all-features --test vm_retention --test engines --test budget_vm --test arena_tail -j 3` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-SLAB`，指[组件论证与缺口](../safety/engines.md#SAFE-SLAB)，不是单项安全签收。
