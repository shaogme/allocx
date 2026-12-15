# RFC 0004: Composition — Buddy、Slab、Size Classes、Quota、Route 与 Sync

- **Feature Name:** `allocx_composition`
- **Status:** Implemented；Buddy、Slab 的现行构造、预算、索引与回收协议见 [RFC 0006](RFC-0006-indexed-engines.md)，下文保留 M3 原始接口作为历史记录。
- **RFC:** 0004
- **Created:** 2026-12-01
- **MSRV:** Rust 1.100.1 (stable)
- **Edition:** 2024
- **Depends on:** [RFC 0000: allocx](RFC-0000-allocx.md), [RFC 0001: Core](RFC-0001-core.md), [RFC 0002: Bootstrap](RFC-0002-bootstrap.md), [RFC 0003: Collections](RFC-0003-collections.md)
- **Scope:** M3 allocator engines and policy wrappers; deterministic layout routing, fallback ownership, quotas, and synchronized access

> 本 RFC 是独立第三方 Rust 项目的规范，不是 Rust 官方 RFC。文中的 MUST、MUST NOT、SHOULD、SHOULD NOT 和 MAY 分别表示强制、禁止、建议、反建议和可选。M3 实现、自动化验收、性能基线及独立 unsafe review 已完成；第 16.2 节记录验收依据。Core 的 unsafe 契约以 RFC 0001 为准，M1 source/arena 所有权以 RFC 0002 为准，集合的 typed ownership 以 RFC 0003 为准。本文对 M3 组合组件的定义优先于 RFC 0000 的概要描述；M4 平台阻塞锁不在本 RFC 验收范围内。

## 目录

- [1. 摘要与决策](#1-摘要与决策)
- [2. 背景、目标与非目标](#2-背景目标与非目标)
- [3. 术语与组合模型](#3-术语与组合模型)
- [4. 共通契约](#4-共通契约)
- [5. Crate 边界与依赖](#5-crate-边界与依赖)
- [6. Buddy](#6-buddy)
- [7. Slab](#7-slab)
- [8. Size classes](#8-size-classes)
- [9. Route](#9-route)
- [10. Quota](#10-quota)
- [11. Sync](#11-sync)
- [12. 组合配方与顺序语义](#12-组合配方与顺序语义)
- [13. 错误、释放与安全边界](#13-错误释放与安全边界)
- [14. Feature、no_std 与分发](#14-feature-no_std-与分发)
- [15. 验证与性能要求](#15-验证与性能要求)
- [16. 实施顺序与验收](#16-实施顺序与验收)
- [17. 取舍与延期](#17-取舍与延期)
- [18. 参考](#18-参考)

## 1. 摘要与决策

本 RFC 将 M3 的 allocator composition 定为一组职责狭窄、可按值或借用组合的实现。它们通过 RFC 0001 的 `Allocate + Release` 和 RFC 0002 的 `ExtentSource` 连接。工作区的 Buddy、Slab、SizeClasses、Quota、Route 和 SpinLock 已通过第 16 节所列自动化、性能与 unsafe review 验收；resize 使用 Core `Release::try_resize` 的统一 range contract，各 wrapper 按分配域、路由、额度和同步边界转发或调用自身默认 helper，并保留独立可选 `InPlaceResize` 与 Core `Inspect` 树输出。不会加入统一的万能 allocator trait，也不要求集合依赖任何具体 backend。

决策如下：

1. `Buddy` 从一个显式 source 获取单个、按根阶数对齐的二次幂 extent。它使用每阶 intrusive free list，free-list link 位于空闲块自身；初始化和运行时不使用全局堆。M3 首版不自动扩展 extent。
2. `Slab` 从任意 `Release` 上游按需获取固定大小的 slab page。page header 和位图内嵌在 page 中；槽位按固定 `slot_size`/`slot_align` 切分，释放通过 page 链表和位图定位。空 page 可由 `Trim` 归还上游。
3. `SizeClasses` 依据不可变、经校验的 `(slot_size, slot_align)` 表选择最小的兼容 class；无兼容 class 时使用显式 large-object backend。由于 release 可从原始 `AllocRequest` 重算相同 class，不需要每块 owner header。
4. `Fallback` 仅在显式允许的错误上尝试次级 backend。因为相同布局可能来自不同 backend，它在返回 payload 前写入固定 owner header，并在 release 时按 tag 调回原 backend。不得通过扫描地址范围推断 owner。
5. `Quota` 的默认记账单位是客户请求的字节数和活块数。先预留、调用 inner、失败回滚；release 在 inner 逻辑释放后扣账。配额包在不同层级时含义不同，不得把 client live budget 和 backend retained budget 混称。
6. M3 的 `SpinLock<A>` 串行化 `A: Send`，但不要求 `A: Sync`。lock 不创建集合级并发访问保证，也不在临界区执行用户回调。无目标原子支持时不导出 spin implementation。
7. allocator 元数据只能内联、存放在受管理 extent/page 中，或由调用方显式提供；不得借助 Rust 全局 allocator 或 `alloc`。失败路径必须保留旧活块；release 不分配、不 unwind。
8. M3 v1 不提供多 extent buddy、线程本地 cache、无锁 remote-free、运行时可变路由、NUMA、硬实时或标准 allocator API 互操作。
9. 本 RFC 的同步范围限于 M3 `SpinLock`。M4 将按 RFC 0000 路线图提供非自旋阻塞互斥锁，并分别提供平台原始锁后端与高层锁/allocator wrapper；这不改变 M3 验收边界。

推荐的可回收堆形状为：

```text
PageSource  -> Buddy_pages -> Slab per class --\
                                                SizeClasses -> Quota -> SpinLock
LargeSource -> Buddy_large -------------------/
```

箭头表示下游获取存储；图中 `Quota` 与 `SpinLock` 是可选的访问/策略包装。实际类型可能通过借用同一个 `Buddy` 给多个 `Slab`，并由 `SizeClasses` 持有这些 backend 的唯一可变借用。在线程共享组合中，需使路由器以 `dyn Release + Send` 持有可移动 backend handles，再由外层 lock 串行访问。该结构不创建默认堆，也不意味着每个应用都应使用所有层。

## 2. 背景、目标与非目标

### 2.1 背景

RFC 0001 固定了非零 `AllocRequest`、`AllocError`、`Allocate`/`Release` 和可选能力。RFC 0002 已实现 `ExtentSource`、独占借用 buffer 与单 extent arena。RFC 0003 的集合只需 `Release`，并且通过原始布局将确切 owner 交还给同一分配域。M3 需要补齐可逐块回收的通用块管理、固定大小热点分配、按布局路由、预算和线程同步。

当前源码已包含 `allocx-buddy`、`allocx-slab`、`allocx-classes`、`allocx-quota`、`allocx-route` 和 `allocx-sync`，以及 RFC 0002/0003 的既有组件。该事实只说明源码已落地，不代表本 Draft 已通过所有 conformance、安全审查或目标平台验收。

### 2.2 目标

- 为 buddy 与 slab 定义可审核的内存布局、分配/释放、失败与回收语义。
- 定义同时考虑 size 与 alignment 的确定性 size-class 算法。
- 区分 deterministic route 与需要显式 owner metadata 的 fallback route。
- 把 quota 的计费单位、失败回滚、并发更新和包装次序说清楚。
- 定义基于 Core trait 的同步 wrapper 与其 `Send`/`Sync` 条件。
- 保持生产依赖 `no_std`、无 `alloc`、无隐式全局状态，并让组件可以独立使用。

### 2.3 非目标

本 RFC 不定义 VM/page source、物理连续分配、NUMA placement、对象 cache、统计 crate、统一 `Allocator` trait、resize specialization、动态插件注册、GC、跨 slab 批量对象析构、lock-free 算法或整个程序无 panic 的保证。

## 3. 术语与组合模型

### 3.1 层级

| 层 | 本 RFC 中的类型 | 输入/输出 | 负责的状态 |
| --- | --- | --- | --- |
| Source | `ExtentSource` | extent request / 唯一 extent owner | 粗粒度来源 lease |
| Engine | `Buddy`, `Slab` | byte request / byte block | 空闲块、page、slot |
| Class router | `SizeClasses` | byte request / byte block | 固定尺寸/对齐映射 |
| Route wrapper | `ByLayout`, `Fallback` | byte request / byte block | backend 选择或 owner tag |
| Policy | `Quota` | byte request / byte block | 活请求预算 |
| Access | M3 `SpinLock` | byte request / byte block | 临界区与状态同步 |
| Consumer | RFC 0003 collections | typed value / collection | 初始化、元素所有权与析构 |

`Extent` 不是 block；`Buddy`/`Slab` 提供的 block 不是已初始化的 `T`。只有 collection/typed owner 知道哪些字节已成为有效值。

### 3.2 组合只保证明确的能力

实现 `Allocate + Release` 即可调用默认 `Release::try_resize`；只有覆盖该完整入口的实现才能提供快速 resize，但它仍须保持 ranges、owner 和错误原子性契约。实现 Release 不会自动得到 `InPlaceResize`、`Trim`、`Inspect`、reset、线程安全、OS 回收或 NUMA 约束。`Slab` 提供 `Trim`；`SpinLock` 可在 inner 满足相应 bound 时独占转发 Trim，Quota 可条件转发 Trim，且不扣减客户 live quota；跨多个 backend 的 router 不把各域的回收量合并成单一 Core `TrimReport`。`QuotaStats` 是 quota 自身的精确 accessor；完整 Core Inspect 树则在 `A: Inspect` 时包含 quota 本地节点和 inner 子树。Inspect 每个节点单独快照，全树不默认原子一致。由于 Trim 要求独占 `&mut`，仍由路由器借用的 slab 不能同时直接 trim；应用需结束相关借用后维护 backend。

### 3.3 分配域

同一类型、同一配置、相同地址范围或相同 `Clone` 值都不能证明两个 allocator 是同一分配域。每个返回 block 必须通过最初分配它的 handle/route 释放。不能从 request 单独确定 backend 的组件必须保存 owner 证据。

## 4. 共通契约

所有 M3 allocator 实现均遵循 RFC 0001 的 C1–C11 约束，以及以下规则：

- `AllocRequest` 非零且布局已验证。组件对派生大小、对齐、stride、bitmap 和 offset 的运算仍须 checked arithmetic。
- 成功分配只在完成全部可能失败的检查和 metadata/source 获取后提交状态。失败不得覆盖既有活块、丢失 owner 或留下无主新 block。
- 成功返回的指针从原始 `Extent`/上游 block 指针派生；整数地址只可用于有界范围比较、索引和相对 offset 计算，不得据此制造可解引用 pointer。
- 错误路径不得要求另一次可能失败的分配来回滚。所有 allocator 元数据不从 `std`/`alloc` 全局堆取得。
- `Release::release` 精确接收原始 `AllocRequest`，不得 unwind、调用用户代码或获取新内存。内部 free-list、bitmap、quota 更新须是有界且不失败的操作。
- 若实现具有 `Sync`，通过共享引用的并发 allocate/release/inspect 必须同步所有可变 metadata。若没有同步则保持 `!Sync`，不能仅因方法签名使用 `&self` 声称线程安全。
- 初始化失败应把 source/upstream handle 及固定大小原因交还调用方，除非该构造器明确接受销毁输入 owner 的语义。

错误统一使用 Core 固定大小 `AllocError` 摘要。`kind()` 表示最终错误类别，flags 保存摘要中出现过的类别集合，首末 cause 保存边界原因；它们只用于诊断，不表示完整尝试树或改变失败原子性。`WouldBlock` 仅用于分配状态未改变的非阻塞操作。`ExtentSource` 错误按 RFC 0002 映射：`Exhausted` 映射为 `Exhausted`，`Unsupported` 映射为 `UnsupportedLayout`，`Backend { domain, code }` 原样映射为带相同 domain/code 的 Backend cause。不得把可恢复 OOM 转成 panic。

## 5. Crate 边界与依赖

### 5.1 Package 职责

| Crate | 职责 | 直接生产依赖 | 主要 API |
| --- | --- | --- | --- |
| `allocx-buddy` | 一个 extent 上的 buddy block engine | `allocx-core`, `allocx-source` | `Buddy`, `BuddyOptions`, `BuddyInitError` |
| `allocx-slab` | 固定 class 的多 page slot pool | `allocx-core` | `Slab`, `SlabOptions`, `SlabInitError` |
| `allocx-classes` | 不可变 size/alignment class 表 | `allocx-core` | `SizeClass`, `SizeClasses` |
| `allocx-quota` | live requested bytes/blocks 限额 | `allocx-core` | `Quota`, `QuotaLimits`, `QuotaStats` |
| `allocx-shard` | 同构端点分片与稳定归还 | 默认 `allocx-core`，可选 `allocx-sync`、`allocx-buffer`、`allocx-buddy`、`allocx-slab` | `ShardedAllocator`、`ShardLane`、`FixedPools`、`Bucket` |
| `allocx-route` | deterministic layout route 与 tagged fallback | `allocx-core` | `ByLayout`, `Fallback`, `FallbackPolicy` |
| `allocx-sync` | 原子自旋锁 wrapper | `allocx-core` | `SpinLock`（有 `target_has_atomic = "8"` 时） |
| `allocx` | 选择性 re-export 与 feature 转发 | 各启用的 crate | `buddy`, `slab`, `classes`, `quota`, `route`, `sync` |

`allocx-slab` 以 `Release` 上游取得 page，不依赖 `ExtentSource`；使用 `Buddy` 只是常见组合。`allocx-classes` 的路由项通过泛型 `&mut A` 表达异质 backend，默认 `A = dyn Release`；Core trait object-safe，因此此处动态分发仅发生在 class 边界，非强制。唯一可变借用固定了每个 backend 的 owner 与配置，也使 `A = dyn Release + Send` 的路由表可交给外层 `SpinLock`，而不要求 backend 自身为 `Sync`。用户也可以用嵌套 `ByLayout` 静态组合避开该表。

### 5.2 依赖方向

```mermaid
flowchart TD
    F[allocx facade] --> B[allocx-buddy]
    F --> S[allocx-slab]
    F --> C[allocx-classes]
    F --> Q[allocx-quota]
    F --> R[allocx-route]
    F --> Y[allocx-sync]
    B --> Core[allocx-core]
    B --> Source[allocx-source]
    S --> Core
    C --> Core
    Q --> Core
    R --> Core
    Y --> Core
    Source --> Core
```

组合对象由应用创建。crate 间不互相依赖，不引用 facade，不把具体 buddy/slab 类型写入集合 crate；RFC 0003 集合仍只依赖 Core 和其内部 raw 工具。RFC 0002 要求尚未开始实现的 package 不必提前加入 workspace；每个 M3 package 实际开工时再显式加入 workspace 和 facade feature。

## 6. Buddy

### 6.1 表示与初始化

`Buddy<S>` 管理从 `S: ExtentSource` 取得的一段固定 extent。source 必须能提供 root-size 对齐的有效范围；使用 `BufferSource` 时，调用方应提供足够对齐的 storage，或留出对齐 padding 后仍有完整 root bytes。source 返回的 extent 在 `Buddy` 移动时也必须保持稳定；不能安全满足该条件的自引用 source 不得按普通可移动 `ExtentSource` 使用。构造参数只描述根阶数和最小阶数：

```rust
pub struct BuddyOptions {
    pub root_order: u32,
    pub min_order: u32,
}

pub struct Buddy<S: ExtentSource> {
    // 私有：source、extent、各 order 的 free-list head、活块计数
}

pub struct BuddyInitError<S> {
    // 私有：source 与 AllocError
}

impl<S> BuddyInitError<S> {
    pub const fn alloc_error(&self) -> AllocError;
    pub fn into_source(self) -> S;
}

impl<S: ExtentSource> Buddy<S> {
    pub fn try_new_in(
        source: S,
        options: BuddyOptions,
    ) -> Result<Self, BuddyInitError<S>>;

    pub fn capacity(&self) -> usize;
    pub fn live_blocks(&self) -> usize;
}
```

根大小为 `1 << root_order`，根对齐也等于根大小。构造必须验证 shift 不溢出、根大小可构造为 `Layout`、`root_order < usize::BITS`、`min_order <= root_order`，且最小块能容纳一个对齐的 intrusive free-list link。验证通过后向 source 请求 size/alignment 均为 root size 的 `AllocRequest`。若 source 返回更大的 extent，只把以 base 开始的根块交给 buddy 管理，保留完整 `Extent` owner，销毁时完整归还它；未纳入根块的尾部仍由该 owner 保留，不计入 `capacity()`。

若 `try_acquire` 失败，`BuddyInitError` 保留 source，并将 `SourceError` 按 §4 映射为固定大小 `AllocError`；所有可能导致失败的选项验证须在获取 extent 前完成。成功获取 extent 后，初始化 free-list head 不再有可失败步骤。

初始化只需把根块登记到 root order free list。free list heads 是 `Buddy` 内固定长度状态；free node 的单向 link 写在空闲块起始处。已分配块中没有 free-list metadata。该表示不按每个最小块建立 side table，也不从堆申请位图。

### 6.2 请求分级

对请求 `r` 计算：

```text
need = max(r.size, r.align, 1 << min_order)
block_size = checked_next_power_of_two(need)
order = log2(block_size)
```

若 `order > root_order` 或 `r.align > root_size`，返回 `UnsupportedLayout`。若 order 可表达但没有该阶或更高阶空闲块，返回 `Exhausted`。每个 block 的大小和基址自然满足其 order 对齐，因此 `block_size >= r.align` 且 root 按 root size 对齐时，返回地址满足请求对齐。

### 6.3 分配与拆分

分配先验证目标 order 和活块计数增量；若 live-block 计数无法表示下一值，返回 `MetadataExhausted` 且不修改 free list。然后找到最小的 `found_order >= order` 且 free list 非空的阶。若不存在，状态不变并返回 `Exhausted`。从该阶移除一个块；每次二分时将未使用的右半块加入下一低阶 free list，直至目标阶，再返回左半块。所有分裂阶段无新的资源获取或用户代码，因此完成最初检查后不会失败。只有在 block 已从正确 free list 取出时提交活块计数。

### 6.4 释放与合并

release 使用精确原始 request 重算 block order。以 root base 为坐标，`buddy_offset = block_offset XOR block_size`；该 XOR 只算整数 offset。实现通过 root base pointer 派生候选指针，并在相同 order 的 free list 中查找该 buddy。只有找到空闲 buddy 才将其移出 list、选择较低 offset 继续向上合并。找不到时，把当前块作为该阶 free node 插回。查找最坏需要扫描该阶 free list；v1 不承诺常数时间，也不要求 side metadata。

Core `Release` 的 unsafe 前置条件保证 pointer/request 来自本 buddy、仍活且唯一。健壮性检查可在 debug/test harness 检测范围、阶边界和计数状态；不得在正式 release 中 panic。对违反 unsafe 前置条件的调用，不能靠猜测地址或修复 free list 保证安全。

### 6.5 生命周期、能力与限制

Buddy v1 不按需向 source 取第二个 extent，因此其 allocation 热路径和释放路径不调用 `ExtentSource`。不实现 `Trim`：唯一根块是其整个容量，release 仅使其可复用；只有 buddy 销毁且没有活块时才将 extent 交回 source。若 buddy 销毁时活块计数非零，MUST NOT 将 extent 交还给要求无派生块的 source；按 RFC 0002 的 source 生命周期规则结束 owner，允许底层资源按 source 契约保留或泄漏。

内部状态经 `&self` 修改，使用 `Cell`/`UnsafeCell` 时 `Buddy` 默认 `!Sync`。在完成 pointer、free-list 与 source 移动审计后，允许为 `S: Send` 的 `Buddy<S>` 提供 `Send`，使其可被 `SpinLock` 包装；不得提供直接 `Sync`。M3 v1 限制为单根 extent，无 metadata 外置模式、无多根 grow/trim、无 buddy 自身并发。

## 7. Slab

### 7.1 固定 class 与 page 布局

每个 `Slab<A>` 只服务一个不可变 `(slot_size, slot_align)` class。它从 `A: Release` 申请固定大小、按该大小对齐的 slab page。page size 必须是非零二次幂，以便向上游申请满足的对齐；它可以和底层 buddy order 配合。

```rust
pub struct SlabOptions {
    pub slot_size: usize,
    pub slot_align: usize,
    pub slab_size: usize,
}

pub struct SlabInitError<A> {
    // 私有：upstream 与 AllocError
}

impl<A> SlabInitError<A> {
    pub const fn alloc_error(&self) -> AllocError;
    pub fn into_upstream(self) -> A;
}

pub struct Slab<A: Release> {
    // 私有：upstream、固定布局、page list、活槽计数
}

impl<A: Release> Slab<A> {
    pub fn try_new_in(
        upstream: A,
        options: SlabOptions,
    ) -> Result<Self, SlabInitError<A>>;

    pub fn slot_capacity_per_page(&self) -> usize;
    pub fn page_count(&self) -> usize;
}
```

构造检查 `slot_size > 0`、`slot_align` 为二次幂、`slab_size` 为二次幂且可构造有效布局，并要求 `slot_align <= slab_size` 且 `slab_size >= align_of::<PageHeader>()`，使 page base 同时满足 slot 与 header 对齐。stride 为 `align_up(slot_size, slot_align)`。一个 page 由固定 header、`ceil(slot_count / 8)` 字节 bitmap、对齐 padding 和 slot 区组成。构造以 checked arithmetic 求出最大正 `slot_count`，确保所有 header、bitmap 和 slot 都落在 page 内；零槽位或任意算术溢出返回 `UnsupportedLayout`。由于 header/bitmap 放在 page 内，不需要 side allocator。

header 保存 page 链接与本页 live slot count；bitmap 每槽一位，1 表示已分配，0 表示可用。所有字段及 bitmap 初始值均由 slab 初始化。page block 的精确上游 request 固定为 `{ size: slab_size, align: slab_size }`，在该 `Slab` 生命周期内保持不变。

### 7.2 分配

请求必须满足 `request.size <= slot_size` 且 `request.align <= slot_align`，否则返回 `UnsupportedLayout`。先检查全局及目标 page 的 live-slot 计数可递增；计数无法表示时返回 `MetadataExhausted`，不改变 bitmap 或 page list。再扫描已有 page 找到 bitmap 中的首个空位。若没有空位，先检查 page count 增量可表示（否则同样返回 `MetadataExhausted`），再向 upstream 申请一个 page；上游失败时 slab 原状态不变。page request 和索引计算都在链入 page 前准备好。获得 page 后初始化 header/bitmap，置首槽为占用，再将 page 链入并返回从 page base 派生的 slot pointer。

分配只在 slot 已被标记占用后成功。返回地址满足 slot alignment，覆盖至少 class slot size 字节；padding 不得和相邻 slot 重叠。新 page 的所有可失败准备必须在写入已链接状态前完成，初始化本身无用户回调且不能失败。

### 7.3 释放

release 先按 page 链表扫描，以 pointer address 做范围判断，定位包含该 slot 的 page；不把地址扫描当作分配域证明，真正的 owner 仍是此 slab 自身及 Core release 前置条件。通过 page base 派生 slot 起点，检查相对 slot 起点的差值是 stride 的整数倍且索引小于 slot count，然后清 bitmap 并递减 page/全局活槽计数。该查找不依赖 request 来猜 page；request 只用于验证其布局仍适配固定 class。

page list 线性扫描和每页 bitmap 查找是 v1 明确接受的复杂度。未来可引入独立索引，但必须显式预算其 metadata、失败原子性与 owner 生命周期；不得未经独立设计将 `addr & mask` 当作 provenance 或 page ownership。

### 7.4 Trim 与销毁

`Slab<A>` 实现 Core `Trim`。`try_trim(&mut self, target_bytes)` 从链表移除 live slot count 为零的 page，并用其原始固定 page request 对 upstream `Release` 一次。报告的 `bytes_released` 是返还给 upstream 的 page bytes，不表示返还 OS；`blocks_released` 是 page 数。只要 page 已全空，释放过程没有新的可失败步骤；目标可以因页粒度而略超出，若无空 page 则返回零报告。

`Trim` 必须保持所有有 live slot 的 page 及其中 pointer/provenance 原样。`target_bytes == 0` 时不做工作。slab 析构可以归还空 page；若有活槽，不得把仍有派生 block 的 page 释放到 upstream。集合 owner 若持有 `&Slab`，Rust 借用规则保证 slab 不会先于它安全销毁；被 `mem::forget` 的 owner 可能留下资源保留，但不会自动析构未知 `T`。

### 7.5 线程边界

page list、header、bitmap 和计数由 `&self` 操作且初版不加锁，因此 `Slab` 是 `!Sync`。如果 `A: Send` 且内部指针仅指向其分配域中的稳定 page，可在完整审计后实现 `Send`，从而可由外层 `SpinLock` 同步。不能为 Slab 直接添加 `Sync`。

## 8. Size classes

### 8.1 配置与确定性选择

size class 同时限制可用字节和对齐。每个 class 由 `slot_size` 与 `slot_align` 描述，并关联一个能为该 class 提供 `Release` 的 backend：

```rust
pub struct SizeClass<'a, A: Release + ?Sized = dyn Release> {
    pub slot_size: usize,
    pub slot_align: usize,
    pub allocator: &'a mut A,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ClassTableError {
    InvalidSize,
    InvalidAlignment,
    UnsortedOrDuplicate,
}

pub struct SizeClasses<
    'a,
    const N: usize,
    A: Release + ?Sized = dyn Release,
> {
    // 私有：不可变 class array 与 large-object backend
    // `A = dyn Release + Send` 可由外层 SpinLock 跨线程串行访问
}

impl<'a, const N: usize, A: Release + ?Sized> SizeClasses<'a, N, A> {
    pub unsafe fn try_new(
        classes: [SizeClass<'a, A>; N],
        large: &'a mut A,
    ) -> Result<Self, ClassTableError>;
}
```

`SizeClass` 是纯描述 DTO，持有对应 backend 的唯一可变借用；`SizeClasses` 表字段私有，构造后不能变更或重排。`try_new` 是 `unsafe`：若构造成功，调用方必须保证所有 class backend 与 large-object backend 在同时存活的分配上覆盖互不重叠的地址范围，包括移动 resize 暂时同时持有新旧 block 的阶段。Core 单个 backend 的分配域契约无法保证不同 backend 之间不重叠。backend 引用类型为泛型 `A: Release + ?Sized`，默认使用 `dyn Release`。跨线程组合可选 `A = dyn Release + Send`，把整个路由器移入 `SpinLock`；唯一借用可随路由器移动，且避免要求各 backend 单独 `Sync`。若 `A` 也实现 `Sync`，路由器的 auto-trait 仍须符合该 trait 的并发契约。构造验证每个 class 的 size 非零、alignment 是二次幂，且表按 `(slot_size, slot_align)` 字典序升序；相同 pair 重复时拒绝。Backend 实例须能接受其 class 范围；这由调用方配置保证，若某次请求实际返回 `UnsupportedLayout`，该错误原样传播。

对于请求 `r`，选择第一个满足 `r.size <= slot_size && r.align <= slot_align` 的项；因此先按 slot size 选最小合适尺寸，再在同尺寸中选最小合适 alignment。若无项匹配，则将原始 request 交给 large backend。表为空时所有请求都交 large backend。选择规则只读取 request 与不可变配置，不读地址或动态状态。

同一 class 若需并发分片，可把完整的分片器作为该 class 的端点；反过来也可以在各片内配置相同的确定性分类。不能把只接受不同布局的引擎当作可轮询的同构备用片。两层路由的配置一旦发布均不可替换。

### 8.2 Release 与对象归属

`SizeClasses` 实现 `Allocate + Release`。release 使用完全相同的原始 request 再算一次 class，因此必须命中最初相同的 entry 或 large backend。class 表和 backend 引用在 allocator/任何活 block 期间不能变更。由于选择唯一且可重复，无需在 payload 中添加 owner header。

class backend 的临时 `Exhausted` 不会自动改投更大 class 或 large backend；这可能导致较大 bin 尚有空间但小 bin 已满，属于确定 class 隔离的策略结果。需要跨 backend retry 时显式使用 `Fallback`，并接受该 wrapper 的 owner-header 成本。

`SizeClasses::Release::try_resize` 对相同 backend 将完整 pointer/request/ranges 转发给该 backend 的 unified resize；跨 class 或 large backend 时在 wrapper 边界调用默认 helper，使新 request 经新 class 分配、旧 request 经旧 class 释放。不会捕获 inner `UnsupportedLayout` 并重试。失败保留旧 block、内容和 class owner。它不提供 `InPlaceResize` 或聚合 `Trim`。当被遍历的 backend 都实现 `Inspect` 时，router 输出自身节点及按 class/large backend index 标记的子树；普通 `Allocate + Release` bounds 不要求 `Inspect`。

### 8.3 典型表

下表仅为说明，非规范默认值：

| slot size | slot alignment | backend |
| ---: | ---: | --- |
| 16 | 8 | `Slab` class 16/8 |
| 16 | 16 | `Slab` class 16/16 |
| 32 | 16 | `Slab` class 32/16 |
| 64 | 16 | `Slab` class 64/16 |
| 128 | 32 | `Slab` class 128/32 |
| — | — | 大对象 `Buddy` 或其他显式 `Release` |

小于 class size 的请求仍以原始 request 交给该 slab；slab 的 slot payload 至少覆盖请求，但 Core release 始终使用原 request。size-class 表、slot 内部碎片与 quota 的计费不能混淆。

## 9. Route

### 9.1 Deterministic `ByLayout`

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LayoutBoundsError {
    ZeroSize,
    InvalidAlignment,
}

pub struct LayoutBounds {
    max_size: usize,
    max_align: usize,
}

impl LayoutBounds {
    pub fn try_new(max_size: usize, max_align: usize)
        -> Result<Self, LayoutBoundsError>;
}

pub struct ByLayout<A: Release, B: Release> {
    // 私有：primary、固定 bounds、secondary
}

impl<A: Release, B: Release> ByLayout<A, B> {
    pub const unsafe fn new(primary: A, bounds: LayoutBounds, secondary: B) -> Self;
}
```

`ByLayout::new` 是 `unsafe`：调用方必须保证两个 backend 返回的同时存活 block 地址范围互不重叠；移动 resize 会在复制期间同时持有旧、新 block。`LayoutBounds::try_new` 要求 `max_size > 0` 且 `max_align` 是二次幂。`ByLayout<A, B>` 将满足 `request.size <= max_size && request.align <= max_align` 的布局交给 primary，其余布局交给 secondary。两条路径均由固定规则唯一确定；primary 返回 `Exhausted` 时不会自动改投 secondary。bounds 在所有活 block 存在期间不变。release 从原始 request 重算 branch，因此不需要 per-block metadata。若选定 backend 不支持该布局，原样返回对应错误。

`ByLayout::Release::try_resize` 在 old/new request 选择同一 backend 时转发完整 range 操作；跨 route 时在 wrapper 边界调用默认 helper，使新 block 经 new request 的 route 分配，旧 block经 old request 的 route 释放。helper 的 allocation error 原样返回且不再重试。若两个 backend 均实现 `InPlaceResize`，wrapper 也可条件实现该能力：只有 old/new request 路由到同一个 backend 才调用它，跨 route 返回 `UnsupportedLayout` 且不改变旧 block。backend 都实现 `Inspect` 时，router 节点会包含 primary/secondary 的标记子树。

实际 class 表优先用 RFC 0004 §8 的 `SizeClasses`；`ByLayout` 适合少量异质路径，例如“小布局走 slab，大布局走 buddy”。M3 不提供受不透明闭包驱动的 selector，避免每次操作调用用户代码、panic 或改变路由结果。

### 9.2 `Fallback<A, B>` 与 owner header

```rust
#[repr(C)]
struct OwnerHeader {
    backend: u8,
    payload_offset: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FallbackPolicy {
    // 私有：Exhausted、UnsupportedLayout、QuotaExceeded、WouldBlock 的重试开关
}

impl FallbackPolicy {
    pub const fn new(
        retry_exhausted: bool,
        retry_unsupported_layout: bool,
        retry_quota_exceeded: bool,
        retry_would_block: bool,
    ) -> Self;
}

pub struct Fallback<A: Release, B: Release> {
    // 私有：primary、secondary、固定 retry policy 和 Cell<FallbackStats>
}

pub struct FallbackStats { /* fixed counters with per-counter saturation flags */ }

impl<A: Release, B: Release> Fallback<A, B> {
    pub const unsafe fn new(primary: A, secondary: B, policy: FallbackPolicy) -> Self;
}
```

`Fallback::new` 是 `unsafe`：调用方必须保证两个 backend 的同时存活完整分配 block（包含内部 header）地址范围互不重叠。移动 resize 在复制期间也会同时持有旧、新 block。Fallback 的分配结果不能只由原始 request 决定：A 和 B 可对同一布局都成功。因此每个返回 payload 前必须带固定大小 header，记录 backend tag 与 payload 相对 backend block base 的 offset。header 不计入调用方可用 payload，不初始化或写入 payload 字节。

分配布局按以下步骤计算，所有算术 checked：

1. `header_align = align_of::<OwnerHeader>()`；`base_align = max(request.align, header_align)`。
2. `offset = align_up(size_of::<OwnerHeader>(), request.align)`，并保证 `offset >= size_of::<OwnerHeader>()`。
3. `total_size = offset + request.size`；验证 `{ size: total_size, align: base_align }` 可构造成有效 `AllocRequest`，否则返回 `UnsupportedLayout`；再向所选 backend 申请该 request。
4. 若成功，从 backend base 加 offset 得到 payload；header 放在紧邻 payload 之前的保留区（`base + offset - size_of::<OwnerHeader>()`），并记录 tag 与 offset。该位置按 `header_align` 对齐，且完全位于 backend block 内。

release 通过 payload 前的 header 读取 tag/offset，减回原始 backend base，用相同函数和原始 request 重建 backend request，再交给标记的 backend release。指针减法必须保持在同一原始 allocation provenance 内；不得把整数地址转回 pointer。header tag 只能取已配置的 backend 值，格式在活 block 期间固定。

若 owner-header 布局算术溢出，返回 `UnsupportedLayout` 且不尝试 backend。A 成功后不得再申请任何 metadata。A 失败且符合 retry policy 才尝试 B；B 成功则写 B tag，并只把 A 的失败记入 route-local retry/recovery counters。若 B 也失败，返回 `B_error.with_prior(A_error)`：最终类别来自 B，首 cause 来自 A，flags 合并两侧类别，failure count 饱和相加；中间原因未逐项保留时标记 `context_truncated`。若未触发 retry，原样返回 A 的完整摘要。`Fallback::diagnostics()` 提供固定大小快照，不要求 backend 实现 Inspect；若两个 backend 都实现 Inspect，Fallback 节点还输出本地 counters 和两个 backend 子树。所有诊断都不分配动态错误字符串。

### 9.3 Retry policy

默认仅对 `Exhausted` 与 `UnsupportedLayout` 重试 B。`QuotaExceeded`、`WouldBlock` 各自有独立显式开关；`MetadataExhausted`、`CorruptState` 和 `Backend` 永不重试。对于带聚合 flags 的 primary error，只有当其中每个类别都被 policy 允许时才调用 B；不能让最终 `Exhausted` 掩盖此前的 quota、WouldBlock 或状态错误。显式 quota retry 只切换局部 backend 分支，不形成共享预算；显式 WouldBlock retry 仍要求 primary 失败前未改变分配状态。状态损坏和 metadata 枯竭不得被包装成“空间不足”。

Fallback 通过 owner header 精确识别旧 block 的 backend；它继承 `Release::try_resize` 默认 helper，让新 payload 通过自身 `try_allocate` 建立新 header，再复制调用方 ranges，并按旧 header 调用自身 `release`。新分配失败时旧块、header 和 owner tag 均保持不变。v1 不提供 `InPlaceResize`，因为 header、payload offset 和 owner tag 在调整布局后的安全性尚未建立；也不提供单一聚合 `Trim`，以免合并不同 backend 的回收报告。

### 9.4 缓存与 domain route 的边界

M3 不提供由裸地址范围查找 owner 的通用 route，也不提供调用时动态改变 backend 的 API。若后续加入跨线程 cache、NUMA 或分区路由，必须各自定义稳定 owner 元数据、所有权转移、remote free、关闭/trim 与失败协议；不能仅添加一个 route tag 就宣称具备这些能力。

### 9.5 allocx-shard：选片与归属分离

`ShardedAllocator<A, N, H, M>` 按值持有 N 个顺序固定的 `A: Release`，不暴露内层可变访问、可交换锁或独立可修改的 owner map。N 非零，可以不是二次幂。通用构造接收现成端点，必须由调用方证明：

- 任意并发交错、合法别名、trim 与后续增长均没有同时存活的完整存储重叠或元数据别名。包括内层 header、尾部、回退块及 resize 暂存的新旧两块。端点的移动或外部句柄不能改变既有域，不能形成回调或锁依赖环。
- `unsafe try_windows` 还要求每片始终从其指定的非空半开区间交付完整用户范围，包含新的根、页和备用来源。地址排序与片号一致；区间互斥、端点不溢出，可有洞，不得重派。共享上游本身不能证明这一点。构造失败返回错误位置、原端点与提示；窗口和策略可复制。安全实例见 [RFC 0006](RFC-0006-indexed-engines.md#固定分片使用受控来源)。
- `unsafe try_table` 不要求固定地址；借用未占用的 `&mut [Bucket<K>]`，桶数、K 均非零且乘积可表示。一次成功登记持有实际成功片号、带 provenance 的指针和精确请求。地址仅作哈希和相等比较，绝不用于重造指针；不读取 payload。每个地址只访问一个固定桶，最多检查 K 个槽。预算按实际 `size_of::<Bucket<K>>()` 计入锁、对齐和空槽。

**申请。** 只有新分配在获取内部资源前调用一次 `HomeHint::hint`，任意动态提示取模到合法范围。调用方可传入 worker、任务、CPU 或 NUMA 映射；不能声称改变内存放置。静态 `FixedHome` 在构造时校验，默认 0。显式 `lane(i)` 越界返回 `None`，合法时绕开提示回调。选择器不得重入、隐式分配或 panic；若 panic，在本次取得块前传播。把分片器放在其他锁内时只能用符合外层约束的固定选择。此处允许调用动态提示，是因为归还不依赖它；并未放宽 §8、§9.1 的确定性约束。

默认 `OnlyHome`。显式 `ProbeExhausted { attempts: k }` 限制包括首选在内的最多 k 个不同端点（1 ≤ k ≤ N），依次环绕；上次尝试结束才进入下一片，不同时持有两个片锁。仅当 `flags() == ErrorFlags::EXHAUSTED` 时继续，目录不足、配额、布局不支持、条件等待、混合错误等立即停止。最终按 `later.with_prior(earlier)` 合并。次数限制并非时间界限，也不能代替租户隔离。

**提交和回滚。** 原始请求不变，片内 `BlockGuard` 暂持块。W 在该片窗口内检验对齐与完整范围，失败按原片原请求退回并报 `CorruptState`。D 在片内操作返回后才锁桶，登记成功即解锁、解除 guard 并交付。即使全表仍有空槽，目标桶满也要先解锁再按原片退回，返回 `MetadataExhausted`，不再探测。重复活地址表示底层契约已损坏，不覆盖记录也不释放可疑块，隔离并报告 `CorruptState`。所有正常失败均保留既有活块。

**归还。** C5 提供同域、唯一、仍活的块起点和精确请求。W 以等宽连续区间的算术索引或有序区间二分定位，再核对完整范围。D 在一个桶锁内精确匹配并摘记录，解锁后才调用原端点；归还后绝不再按旧地址清理，避免抹除已经复用的记录。传入的是调用方交回的有效指针，不是缓存中的旧别名。无有效归属时隔离，不猜片、不回调、不扫描用户内存。该防御措施不豁免 C5。析构不扫表回收用户块；非空目录拒绝重新绑定。

**维护与组合。** 保留 Core 默认 resize：先校验完整 range 映射，通过当前根或 lane 申请新块，成功后在无锁状态复制指定范围，再按原 owner 归还旧块。失败时不得提早让出旧目录槽；即使长度不变也可能需要额外槽和双块容量。不声明 `InPlaceResize`。清零只覆盖用户字节。仅对 `A: Trim` 提供独占的 `try_trim_shard`，透传部分完成量，不承诺跨片原子性。Inspect 采用根、片号和内层节点，未知量保持未知，逐片观测不是一致快照。每片配额与外层全域配额不同；缓存命中不意味着底层块已释放，flush 也不等于 trim。

## 10. Quota

### 10.1 预算定义

```rust
pub struct QuotaLimits {
    pub max_live_bytes: usize,
    pub max_live_blocks: usize,
}

pub struct QuotaStats {
    // 私有：live requested bytes 与 live blocks
}

impl QuotaStats {
    pub const fn live_requested_bytes(self) -> usize;
    pub const fn live_blocks(self) -> usize;
}

pub struct Quota<A: Release> {
    // 私有：inner、限额、当前 live requested bytes 与 blocks
}

impl<A: Release> Quota<A> {
    pub const fn new(inner: A, limits: QuotaLimits) -> Self;
    pub fn stats(&self) -> QuotaStats;
}
```

v1 默认只计 Core request 的逻辑活块：`request.layout().size()` 与块数。padding、buddy rounding、slab slack、owner header、尚未 trim 的空 page 和 source 预留不计入此 quota。若需限制这些资源，应把另一份 quota 放在相应下游层级，并依据该层收到的 request 解释其含义。计数与限额均为 `usize`；在不变量 `live <= max` 下，`try_allocate` 先用剩余额度判断是否超限，再更新计数。请求超出任一维度（包括加法将溢出的情形）返回 `QuotaExceeded`；M3 v1 的 quota 没有单独的 metadata 资源，因此不会把计数溢出误报为 `MetadataExhausted`。若发现已有计数大于其限额，则返回 `CorruptState` 且不调用 inner。

### 10.2 Allocate 的预留与回滚

`Quota<A>` 的分配顺序为：

1. 检查当前计数未超过限额，并计算两项剩余额度；内部计数违反该不变量时返回 `CorruptState`，inner 不可见该请求。
2. 若请求字节数或一个 block 超过对应剩余额度，返回 `QuotaExceeded`，状态不变且不调用 inner。额度检查证明后再递增计数，不会发生计数溢出。
3. 建立不分配的 RAII reservation guard，再调用 `inner.try_allocate(request)`。
4. 成功则 disarm guard 并保留账目；返回错误或 unwind 时由 guard 精确回滚两项。

非并发 `Quota` 可用 `Cell`/`UnsafeCell` 保持逻辑简单，并默认 `!Sync`。RAII guard 只借用 quota 的计数状态，不拥有 inner block，因此 unwind 时只撤销 reservation；inner allocator 若在返回前自行破坏 Core 契约，属于其实现错误。inner 不得回调到同一 quota。计数上限可以为 `usize::MAX`；先比较剩余额度再递增，避免回绕。

### 10.3 Release

`release(ptr, request)` 先将相同 pointer 和 request 交给 inner release，随后扣除 request size 与一个 block。根据 Core unsafe 前置条件，每个被 quota 接受的 block 只能释放一次，计数不会合法下溢。该操作不获取锁以外的新资源、不 unwind。

Quota 对所有 `A: Release` 覆盖 unified `try_resize`：只计客户 request 的净变化。扩大时先检查并预留 byte 差额，再把完整 ranges 转发给 inner；inner 的任意错误撤销预留并原样返回；成功后提交新尺寸。缩小时先让 inner 成功，再退还差额。块数不变。Quota helper 不将临时双块峰值纳入逻辑 quota；额度充足不意味着 inner resize 一定成功。`A: InPlaceResize` 时仍以相同记账时序条件转发该独立能力。

### 10.4 并发

不能用两个独立原子 `fetch_add` 实现 bytes 与 blocks 的预留；两个维度必须作为一笔事务检查并提交。v1 不为 `Quota` 单独实现 `Sync`。跨线程共享时将整个 quota 放到 `SpinLock<Quota<A>>` 中，由一把锁保护计数与 inner 调用。锁覆盖 inner 分配期间，因此不会出现并发超额提交。这种串行路径保留完整字宽的两维限额。

### 10.5 ShardedQuota

启用 `allocx-quota/sharded`（facade：`sharded-quota`）。`ShardedQuota<A, N>::try_new(inner, limits, marks)` 要求 N 非零，失败可从错误取回原 inner。根调用用 0 号片；`lane(i)` 越界返回 `None`。同一个根的所有片是同一个分配域，可交接唯一 owner 和原 request；索引、配置、底层对象相同不足以证明两个根同域。分片只是空闲额度的缓存，不是指针路由。没有 TLS、回调、块头或线程退出清算。不得让 inner 回调同一个包装层。

**编码。** 记用户上限为 (B,K)。请求非零，故有效上限 M=(B,min(B,K))；任一维为零时 M=(0,0)。`limits()` 仍报告用户值。有效字节和块数的有效位数之和不能超过 `usize::BITS`，否则返回 `LimitsNotPackable`。块数在低位，字节在高位，每次解码后逐维检查和加减，再用一次强 CAS 替换整个字，不允许跨字段借位。例如 32 位可编码 (2²⁰−1,2¹²−1)，不能编码 (2²⁰,2¹²)。`Watermarks::new(low, high)` 要求逐维 0≤low≤high≤M；`GLOBAL` 直接使用全局余额。

**守恒。** 对字节、块数分别有：

```text
M = G + Σ C[i] + L + R + T
G: 全局空闲    0 ≤ C[i] ≤ high: 片内空闲
L: 已提交活账   R: 在途预留   T: 搬运中、尚未发布的空闲额度
```

初始只有 G=M。分配从一个余额字以一次 CAS 扣除完整 (size,1) 转入 R；增长仅扣 (delta,0)。本片未命中才向 G 申请，可同时取出不超过 low 缺口的余量补片，增长不预取块数。G 不足时最多扫描一次所有片，将每片余额用 swap 取出再归还 G，最后仅按请求重试 G。搬运先减源再加目的，期间只有当前栈帧持有 T，不调用 inner。归还量本身大于 high 时直接退回 G，否则仅将超过 high 的分量回落至 low，溢出部分退 G。任何合法迁移都只在非负各项间移动，因此 L+R≤M，两维超额量均为零。余额 ABA 只重新出现可互换的额度，不授予指针所有权。

inner 成功后 R 转入 L，失败或可展开的分配路径由 guard 将 R 退回 G。release 和缩小时先等 inner 完成再转出 L。显式 `try_resize_via_allocate_copy_release` 仍通过接收者产生两块临时账目；净增量承诺只覆盖统一 resize 和独立 in-place 接口。发现不可能的编码或超限加法后隔离可疑余额、阻断新预留并报告 `CorruptState`，不能撤销已完成的 inner 操作或阻止合法 release。独占 `reclaim_idle` 只收拢空闲额度；`Trim` 仅从根独占转发。

**有限扫描不是严格串行准入。** 例如 M=(128,2)、low=(32,0)、high=(64,1)，两片各有 (64,1)。扫描取走 0 号片后该片又申请并归还 (1,1)，留下 (33,1)。扫完另一片时 G=(95,1)，即使 live 为零，本次 (120,1) 仍返回 `QuotaExceeded`；静止后下一次扫描可成功。预留持有者停顿或并发搬运也可导致保守拒绝。CAS 可重试，单次操作不保证公平或等待有界，inner 自有锁不受影响。成功的节点快照排除了在途写者，故 R=T=0，可按 M−G−ΣC[i] 精确恢复 L。见 [观察协议](RFC-0005-advanced.md#104-atomicstats)。

### 10.6 分层预算与覆盖边界

设计依据：《allocx 分层内存预算：分别限制客户请求、操作峰值与后端保留》。
各层按**有权交还资源的 owner**收费，不在最外层估算内层代价。下列数值有重叠，
不能相加，均不是进程 RSS 或物理驻留上限。

| 视角 | 申请前的计费依据 | 何时下降 |
|---|---|---|
| Q：客户请求 | `RequestedBudget` 即 `QuotaLimits`，字节和块；统一 resize 只加净增长 | 原请求成功缩小或归还 |
| O：端点重叠 | `Overlap` 看到的每份原始请求和块；替换期间同时计旧、新 | 旧请求已交还下游；原地路径另见下文 |
| S：事务 | 明确计划的替换 N 或已有表重建 N+I，整笔预留；不是“全程序临时空间” | 事务清理或交付，不含长期持有 |
| R：保留 | `BudgetedExtents` 先预留可证明的最大租约，再按实际长度；或 `BudgetedPages` 计完整页 | 真的归还租约或页；同一本账不叠加 Lease 与 Page |
| M：元数据 | 目录、登记表、已知前缀、控制区、迁移索引等明确存储；不猜 OS 或上游私有开销 | 对应存储释放或解绑；静态登记仍保留 |
| C：激活 | 需要新激活的页，未知结果继续占账 | 确认撤销激活，或已证实释放整段 |
| V：保留地址 | 按实际页几何取整的 reservation | 确认释放地址空间 |

`Quota<Overlap<A, P>>` 中，64→96 B 移动只需要 Q=(96,1)，却要
O=(160,2)、S=96。O=159、块限 1 或 S=95 均可拒绝且保留旧块。
同尺寸重排或缩小仍可能移动，受控 `try_resize` 总是先校验 ranges，预留完整新
尺寸的 S，再经过本端点申请、复制、归还。不会把未知的 `inner.try_resize`
当作原地操作。显式 `try_resize_via_allocate_copy_release` 是两次普通操作，
受接收端 O 约束，不推断 S；若接收端是 Q 也可能按两块拒绝。只有
`unsafe NoStageResize` 证明成功和失败均不更换块、不另开暂存，独立的
`try_resize_in_place` 才能按正差额收 O、成功缩小后退款。地址相同不构成证明。

```rust
use allocx_core::Endpoint;
use allocx_quota::{Book, BudgetLimits, Overlap, Quota, RequestedBudget};

fn checked<A: allocx_core::Release>(inner: A) {
    let book = Book::<1>::new(BudgetLimits::unlimited()
        .with_overlap(160, 2).with_transient(96));
    let port = book.bind::<Endpoint>().unwrap();
    let _domain = Quota::new(Overlap::new(inner, port), RequestedBudget::new(96, 1));
}
```

`Book<N>` 固定 N 个注册槽，默认单线程，无隐式堆；`shared-book` 在支持的平台
提供 `SharedBook<N>`。槽只在余额为零且端口正常归还后复用，代次不绕回；
遗忘票、遗忘 owner 或带债退出均不放宽上限。已有活块不能按零余额热插入。
`try_new_accounted` 按账本自身 `size_of` 一次性预收 M，普通 `new` 不计调用方
提供的账本；这限制绑定而不是用来阻止调用方预先分配存储。多 owner 的同一轴
须选取互不重复的切面；不同轴完全可以描述同一部分存储。例如 shard 表由
`try_budgeted_table` 对实际表空间收费，不因此替内部各自的根、页或动态目录付费。

逐轴不变量如下；同一个端口的一笔向量在同一临界区内检查、提交。不同层可以
依次预留，失败时反向清理未使用的票，不保证端到端一次原子准入。

```text
charged = held + pending + uncertain <= limit
add <= limit - charged
peak_held <= peak_charged <= limit
```

检查先于资源动作。无法证实的结果隔离在 uncertain，不允许凭超时冲销。
错代、非法分拆、超额退款会冻结准入；旧 owner 仍可完成已证实的合法清理。
`stop_admission` 后，待所有访问停止，再用 `is_drained` 核对除自身 bootstrap
以外无欠账；静态缓存元数据等仍存活时不会报告排空。`snapshot` 一次取同一账本
的精确值，`owner(index)` 分解各槽，`Inspect` 在退出临界区后再写定长输出。
`attempted` 含失败尝试，有独立溢出位；拒绝只计首个不足维度，不等于最终用户
请求失败次数。计数器饱和不放宽余额；`corrupt` 后不可据快照声称精确可用量。

共享门仅在账本内用 Acquire/Release 串行转移，绝不跨越下游、OS、用户回调
或遍历。非公平、非无锁，不支持异步取消、信号或中断重入。它和
`ShardedQuota` 的片内信用各自守恒。`Route` 或备用端点需要同一受控切面覆盖
所有分支；不得把 QuotaExceeded、MetadataExhausted 或 CorruptState 当作
Exhausted 绕过。`Overlap` 和共享账本是显式、实验性的严格限额路径，不作为
默认分配快路径；见[分层预算实测与适用范围](../benchmarks/layered-budgets.md)。

## 11. Sync

### 11.1 `SpinLock<A>`

```rust
pub struct SpinLock<A> {
    // 私有：AtomicBool 与 UnsafeCell<A>
}

impl<A> SpinLock<A> {
    pub const fn new(inner: A) -> Self;
}
```

`SpinLock<A>` 是 `no_std` 的互斥访问 wrapper；初版使用目标支持的原子标志和 acquire/release 顺序，并以 RAII guard 保证 unwind 时解锁。它不使用 OS mutex、不分配内存、不提供公平性，也不提供 wait-free/实时保证。

- 构造接受一个 `A`，不要求 `A: Sync`。
- `Allocate` 实现要求 `A: Allocate + Send`；整个 `try_allocate` 在锁内调用 inner。
- `Release` 实现要求 `A: Release + Send`；release 在锁内完成，必须等待锁而不能返回 `WouldBlock`。
- `Release::try_resize` 在 `A: Release + Send` 时经共享锁转发完整操作，并在默认 helper 的 allocate、ranges copy、release 全程持同一把锁。`InPlaceResize`、`Inspect` 仍按 inner trait 和 `A: Send` 条件转发；`Trim` 在 `A: Trim + Send` 时经独占 `&mut self` 路径访问 inner，不重复加锁。`Send` 是满足包装器 `Release` 超 trait bound 所需，不是独占 Trim 路径的同步需要。
- wrapper 可实现 `Send + Sync`，前提是 inner 的 `Send` 边界满足；所有访问 inner 的路径都经过同一把锁。不能因锁保护 allocator metadata 而声称返回的 payload 仍需持锁访问。
- `SpinLock<Quota<A>>` 可以安全跨线程维护双维 quota；`SpinLock<Buddy<S>>` 可以同步一个本身 `!Sync` 的 buddy（需 `S: Send`）。

v1 的 `try_allocate` 使用阻塞自旋 lock；不提供基于 try-lock 的 Core 实现。将 lock contention 变成 `WouldBlock` 只能由独立命名的非阻塞 API 暴露，并且该 API 不能替代 `Release` 的必达路径。

`Inspect` 持锁直到该 SpinLock 节点及其 inner 子树写入完成；这为该锁覆盖的子树提供稳定遍历窗口，不代表锁外的其他节点与其处于同一时刻。

本节只定义 M3 的 `SpinLock`，不把 M4 平台阻塞实现纳入本 RFC 的 API 或验收。M4 的 `RawMutex`、`Mutex`/guard、allocator forwarding、target backend 和 no-allocation 要求以 [RFC 0005: M4 Advanced](RFC-0005-advanced.md) 为准；RFC 0004 的 M3 边界与验收不因此改变。

按 [RFC 0008](RFC-0008-allocation-domain.md)，凡转发分配能力的锁都不得从共享引用暴露可替换后端的 guard。`SpinLock` 保持私有 guard；阻塞锁只由 `AllocMutex`、`FairAllocMutex` 承担转发。组合层全部装配完成后才锚定；不得把内层同域凭证当作外层路由、额度或缓存的释放资格。

### 11.2 临界区与重入

持锁期间不得运行用户 closure、比较器、析构函数或 formatter。inner allocator 不得回调同一个 `SpinLock`；重入会死锁，属于配置错误。锁顺序为外层到内层的单向调用：wrapper 调 inner，不允许 inner 反向获取 wrapper。嵌套多把锁时，应用须保证全局固定顺序；M3 不提供运行时 deadlock detector。

Atomic implementation 仅在 `target_has_atomic = "8"` 时编译/导出。无该能力的目标仍可使用 `Buddy`、`Slab`、quota、route 的单线程形态，但不能得到 spin fallback 或隐式 critical-section lock。

### 11.3 `Send`/`Sync` 不传染

| 类型 | 初版线程语义 |
| --- | --- |
| `Buddy<S>` | `!Sync`；仅在 `S: Send` 且审计通过时 `Send` |
| `Slab<A>` | `!Sync`；仅在 `A: Send` 且 page pointer 移动审计通过时 `Send` |
| `SizeClasses<'a, N, A>` | 泛型 `A` 保留 trait object auto-traits；`A: Send` 时可移入外层 lock，`Sync` 仅由 backend 自身保证 |
| `Quota<A>` | `!Sync`；只在所持 inner 可移动时 `Send` |
| `Fallback` | route-local `Cell<FallbackStats>` 使其 `!Sync`；backend handles `Send` 时可 `Send`，跨线程共享须使用外层 `SpinLock`；header 不授予线程安全 |
| `ByLayout` | auto-trait 由持有的 backend handle 决定；无本地诊断状态 |
| `SpinLock<A>` | `A: Send` 时可安全共享访问 inner；实现边界由 unsafe review 固定 |

集合的 `Send`/`Sync` bounds 继续由 RFC 0003 决定。一个 allocator 实现 `Sync` 不会让 `Vec`、B-tree 或其元素自动允许并发 mutation。

## 12. 组合配方与顺序语义

### 12.1 单线程 caller-buffer pool

```rust
let page_buddy = Buddy::try_new_in(page_source, page_buddy_options)?;
let mut small = Slab::try_new_in(&page_buddy, small_options)?;
let mut large_buddy = Buddy::try_new_in(large_source, large_buddy_options)?;
let class_entries: [SizeClass<'_, dyn Release>; 1] = [SizeClass {
    slot_size: 64,
    slot_align: 16,
    allocator: &mut small,
}];
// SAFETY: The small and large backends receive disjoint source extents.
let classes = unsafe { SizeClasses::try_new(class_entries, &mut large_buddy)? };
let mut values = Vec::new_in(&classes);
```

两个 buddy 使用独立 source/extent；RFC 0002 的 `BufferSource` 一次只允许一个活 extent，不能直接为这两个 buddy 提供同一个同时活跃的 lease。应用也可省去 large buddy，或使用支持多 lease 的自定义 source。固定 slabs 按 class 向 page buddy 取 page；classes 把容器 request 路由到 slab 或 large backend。实际错误映射、borrow lifetime 与初始化错误 owner recovery 由最终 API 决定。所有 collection 必须先于其借用的 allocator 销毁。

### 12.2 客户 live quota

```text
Quota<SizeClasses<Slab<Buddy>, ...>>
```

逻辑 quota 在 route 外层，按容器 request 计费，与使用哪个 class 无关。配额拒绝发生在任何 slab/buddy 状态变化之前。该 quota 不限制 slabs 已预留的空页。

### 12.3 后端保留预算

```text
SizeClasses<Slab<Quota<Buddy>>, ...>
```

Quota 在 Slab 的 upstream 边界看到 page request；计入 buddy 当前仍活的 page block。Slab trim page 后 quota 才回退。该形状限制 page retention，不直接限制应用活着的对象数量或 requested bytes。

### 12.4 线程安全组合

```text
SpinLock<Quota<SizeClasses<'a, N, dyn Release + Send>>>
```

`SizeClasses` 以唯一可变 borrow 持有各个 backend；`dyn Release + Send` 保证该路由器可以移入 outer lock，无需 backend 自身实现 `Sync`。整条申请/释放和 quota 更新由一个锁串行化。collection 持有 `&SpinLock<...>` 时，调用者仍须独占访问 collection；多个线程可分别使用分配器但不能并发修改同一个普通集合。

### 12.5 顺序不等价

| 组合 | 计费/行为 |
| --- | --- |
| `Quota<Slab<A>>` | 统计用户请求；slab 空槽和 page retention 不计入 quota |
| `Slab<Quota<A>>` | 统计 slab 向上游申请的 page block；空闲槽对应的 page 仍占 quota |
| `Quota<Fallback<A,B>>` | quota 拒绝时不尝试任一 backend；额度跨所有 fallback 目标共享 |
| `Fallback<Quota<A>,Quota<B>>` | 每个目标独立额度；切换 backend 可能使用另一额度，不能冒充全局 quota |
| `SpinLock<Quota<A>>` | 同一锁同时保护 quota 与 inner 的所有路径 |
| `Quota<SpinLock<A>>` | quota 自身仍是非同步状态；不能安全地通过多个线程共享其 `&self` |

推荐在系统预算必须不可绕过时，把全局 quota 放在路由和 fallback 的外层，再放入用于共享访问的 lock。想限制物理/保留资源时，另在 engine 上游放相应预算，并清楚命名其统计。若需要运行时归还 routed slab 的空页，v1 必须在独占维护阶段拆除路由借用、直接 trim 各 slab，再重建路由；`SizeClasses` 或 `SpinLock` 中没有 trim 转发入口。

## 13. 错误、释放与安全边界

### 13.1 失败矩阵

| 组件 | 错误 | 必须保持不变的状态 |
| --- | --- | --- |
| Buddy | root/order 不支持：`UnsupportedLayout`；无 free block：`Exhausted`；live count 溢出：`MetadataExhausted` | 所有先前 block、free lists、live count |
| Slab | class 不匹配：`UnsupportedLayout`；计数溢出：`MetadataExhausted`；page 申请失败：上游错误 | 现有 page、bitmap、slot owner |
| SizeClasses | class/backend 不支持布局：对应错误；large backend 错误：原样返回 | 所有 backend 的既有块与固定映射 |
| Fallback | header arithmetic overflow：`UnsupportedLayout`；按 policy 尝试 backend | 所有既有 header、owner 与活块 |
| Quota | 预算不足：`QuotaExceeded`；已有计数违反限额：`CorruptState` | 两个 quota 计数与 inner allocator |
| SpinLock | blocking allocator 实现没有 lock-contention 错误 | inner 在解锁前保持互斥；unlock 必须经 RAII |

### 13.2 释放、析构与泄漏

`Release` 只结束一个 byte block 的逻辑 owner，不析构 `T`。集合必须先析构其有效元素，再精确释放 block；arena/slab/buddy 不能从字节内容推断 `T`。被 `mem::forget` 的 owner 可造成资源保留，但不能因此自动回收仍可能被合法持有的 block。allocator 析构时只归还可证明无活派生 block 的 extent/page。

Fallback owner header 和 slab page metadata 都处于 allocator 保留的前缀区域，不能落入调用方 request 的可写范围。slot payload 与 bitmap/header 的地址范围不得重叠。任何 unsafe pointer arithmetic 必须由同一 live allocation 的 provenance 派生，不可把整数 XOR、mask 或地址相减结果转换成新指针。

### 13.3 No-alloc/no_std 边界

所有 M3 生产 crate 默认 `#![no_std]`，不依赖 `alloc`、`std`、`GlobalAlloc`、`System` 或 `#[global_allocator]`。错误摘要、统计快照和路由 header 均固定大小；Fallback 与 Stats 的计数更新使用饱和加法，不影响分配结果。Inspect 的节点与计数器缓冲区独立截断，Fallback 即使 counter buffer 满仍继续写可用 backend node 子树。测试可以用 `std` 和 host allocator 建模，但 dev dependency 不得污染正常依赖图。

## 14. Feature、no_std 与分发

facade features 默认为关闭：

```toml
[features]
default = []
buddy = ["dep:allocx-buddy"]
slab = ["dep:allocx-slab"]
classes = ["dep:allocx-classes"]
quota = ["dep:allocx-quota"]
route = ["dep:allocx-route"]
sharded-allocator = ["dep:allocx-shard"]
sharded-pools = ["sharded-allocator", "allocx-shard/pools", "slab"]
shard-owner-table = ["sharded-allocator", "allocx-shard/owner-table"]
sync = ["dep:allocx-sync"]
composition = ["buddy", "slab", "classes", "quota", "route"]
```

`sync` 不属于默认 `composition` convenience feature，因为它依赖目标原子能力且不是所有环境都需要。没有启用的 crate 不得出现在 facade public namespace 或正常生产依赖闭包中。具体 package 的 API 可独立依赖，不要求通过 facade 使用。

## 15. 验证与性能要求

进入实现时，每个 crate 必须加入 `allocx-testkit` conformance 覆盖，并增加针对其不变量的模型/故障注入验证：

- Buddy：所有 order 的 split/coalesce、错位请求、大对齐、根耗尽、重复释放前置条件文档、source init failure、移动 handle、根销毁和活块泄漏处理。
- Slab：bitmap 全满/空、跨页分配、slot 对齐、stride padding、page acquisition failure、空页 trim、活页 trim 保留、超对齐 class 与 upstream 精确 page request。
- Classes：表排序/重复/非法对齐拒绝、size 与 alignment 交叉选择、确定性 release、无 class 到 large backend、class exhausted 不隐式改路由。
- Fallback：A 成功、A 可重试失败后 B 成功、不可重试错误、两者失败的最终错误、header 对齐/offset/reconstruction、不同 backend tag 的释放。
- Quota：bytes/block 独立边界、正好达到上限、`usize::MAX` 边界不回绕且返回 `QuotaExceeded`、inner 失败双重回滚、释放后额度复用、requested bytes 与 page bytes 区别。
- Sync：多线程 allocate/release 数据竞争检查、RAII 解锁、`A: Send`/非 `Sync` backend 包装、目标无原子 cfg、锁内不回调及重入文档。
- 所有组合：至少覆盖 `Vec`、B-tree node、`Box` 对超对齐类型/ZST 路径（ZST 不应产生 byte request）、错误时既有内容不变、集合 Drop 后 live accounting 回零。

性能报告需分别披露吞吐、p50/p99 latency、锁等待、最大 free-list/page 扫描长度、内部碎片、page retention、requested live bytes 和 backend reserved bytes。allocator 结构复杂度不等于 WCET 证明；无界 free-list/page 扫描和自旋均不得宣称硬实时。

## 16. 实施顺序与验收

### 16.1 实施顺序

1. `allocx-buddy`：先实现单 extent 和单线程 free list，以 caller buffer 与 source failure fixture 验证 provenance/对齐。
2. `allocx-slab`：单固定 class、多 page、内嵌 bitmap，再实现空 page trim。
3. `allocx-classes`：不可变 class table 与 large-object route，保持原始 request。
4. `allocx-quota`：单线程事务记账，验证分配失败回滚和释放记账。
5. `allocx-route`：layout route、fallback header 和 retry policy；逐 owner 检查 release。
6. M3 `allocx-sync`：只包装已稳定的单线程 allocator；最后完成 `SpinLock` 的 Send/Sync unsafe audit 与并发 conformance。M4 的平台阻塞锁与高层 `Mutex` 属于 RFC 0000 后续路线图，不阻塞本 RFC 的 M3 验收。
7. 更新 facade feature、crate dependency/feature matrix、no-alloc link example 与文档；所有 crate 独立编译。

### 16.2 RFC 0004 验收

- [x] M3 各 crate 遵守 Core/Source unsafe 契约，生产依赖不链接 `std` 或 `alloc`。
- [x] Buddy 仅在成功后提交 split/live 状态，release 合并不申请内存，extent 只在安全时归还。
- [x] Slab header/bitmap 不与 payload 重叠；只由精确 page owner 释放；`Trim` 仅归还空 page。
- [x] Size class table 同时按 size/alignment 决策，映射不可变，release 复算得到原 backend。
- [x] Fallback 保存显式 backend owner；默认 retry 不绕过 quota/metadata/状态错误；最终错误语义与本文一致。
- [x] 双失败 fallback 摘要保留首末 cause、类别 flags 和有界失败数；聚合 primary 按所有类别判定重试，并记录 retry、恢复和 secondary 失败的固定饱和计数。
- [x] QuotaExceeded 与 WouldBlock 使用独立 opt-in 重试；MetadataExhausted、CorruptState 和 Backend 不重试；WouldBlock 保持状态未变契约。
- [x] Core error/SourceError 映射保留 backend domain/code；Stats 按最终失败摘要 flags 累计类别计数。
- [x] Fallback 的 route-local Cell 诊断使其 `!Sync`，对 `Send` backend 仍为 `Send`，且可在 `SpinLock` 下共享。
- [x] `cargo cop --all-targets --all-features --workspace`、all-targets/all-features workspace tests 与格式/Clippy 检查通过。
- [x] Quota 对 bytes 与 block count 原子地（逻辑事务）预留/回滚/扣除；两种包装位置的计费含义有用户文档。
- [x] Sync wrapper 只对 `A: Send` 暴露跨线程共享；release 必达且 lock 不在临界区运行用户代码。
- [x] `no-alloc-link` 覆盖至少一条 caller-buffer → buddy → slab/classes → collection 路径。
- [x] backend conformance、fault injection、Miri/适用的并发检查通过；fmt、Clippy `-D warnings`、workspace tests 和 no-alloc 脚本通过。
- [x] 性能基线披露吞吐、p50/p99 latency、锁竞争调用延迟、最大 free-list/page 扫描长度、内部碎片、page retention、requested live bytes 和 backend reserved bytes。
- [x] 独立 unsafe review 覆盖 header provenance、page intrusive metadata、free-list 与 Send/Sync impl。

2026-12-02 验收记录：Rust 1.100.1 下 `cargo cop --all-targets --all-features --workspace`、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings`、默认及 all-features workspace tests、no-default-features workspace check、`RUSTDOCFLAGS='-D missing_docs' cargo doc --workspace --no-deps`、`tests/no-alloc-link`、生产依赖检查、compile-fail 检查，以及无 8-bit atomics 的 `thumbv6m-none-eabi` 编译通过。Buddy、Slab、SizeClasses、Quota、Route 和 Sync 的 Miri tests 全部通过。组合测试覆盖经 Buddy → Slab/SizeClasses → Quota 的 Vec、B-tree 和 Box，并确认 over-aligned 与 ZST 路径的 live accounting 回到零。独立 unsafe review 检查了 fallback header 的 allocation provenance、边界和 owner reconstruction；slab page header/bitmap 与 payload 的区间隔离、page-list 指针来源及 unlink/trim/drop；buddy free-list node 的写入范围、order/alignment、XOR offset 到 root-derived pointer 的转换；以及 Buddy/Slab 的 `Send`、SpinLock 的 `Send`/`Sync` 与 acquire/release 互斥边界。未发现遗留 unsafe 缺陷。review 发现 `Quota::inner()` 会暴露绕过 quota 记账的分配入口，已移除。性能基线及可复现 harness 见 [composition benchmark baseline](../benchmarks/composition-baseline.md)。M4 平台阻塞 Mutex 的状态机和 target-specific 后端属于后续独立评审。

### 16.3 分片扩展的独立验收

完整证明义务、原始指针与地址复用的时序及测试入口见[分片安全审查](../safety/sharded-allocator.md)。

- 检查固定窗口首尾、空洞、交叠与溢出；在每个引擎构造位置注入失败，逆序销毁已建前缀。独立端点核对原片、请求、探测顺序和回滚；覆盖跨片 resize、零化、动态提示变化、panic、跨线程归还和立即重用。
- 对单桶固定容量模型穷举短历史，验证取错请求、重复活地址、满桶、释放后重新登记；用受控交错单独检验旧释放尚未返回即在另一片复用。锁的系统级等待另作原生测试。
- 独立测量整池一把锁、同样切分但外层一把锁、逐片锁和旁表的时间、容量与回收。不能用放宽总预算或更多失败换取吞吐；不默认开启分片，不以并发收益推定单线程也受益。见[实验说明](../benchmarks/sharded-allocator.md)。

## 17. 取舍与延期

### 17.1 取舍

- 单 extent buddy 简化 source 与元数据生命周期，牺牲动态增长与释放 extent；多 extent 可在以后由显式 owner registry 设计补充。
- Intrusive buddy free lists 节省 side metadata，要求最小块能容纳 link，且合并查找为线性。
- Slab page bitmap 便于检查 slot 状态且不占用空闲 payload，但要付出 page 内 metadata 和扫描成本。
- Deterministic classes 不加 owner tag且路由稳定，但 class exhausted 不自动借用相邻 class 的空余槽。
- Fallback header 解决真实 owner 问题，增加每块内部开销并改变上游 request；错误类型固定导致无法在一个 `AllocError` 中保存完整尝试树。
- 外层 `SpinLock` 简化并发正确性但竞争时会持续自旋；它是通用互斥工具，不是并发 allocator 性能承诺。

### 17.2 明确延期

- 多 extent buddy、buddy 的 `Trim`、page source 和按需扩展。
- 多线程 slab、thread-local cache、remote free、ABA 处理与线程退出 drain。
- 对齐感知但可运行时更新的 classes、NUMA/placement、owner domain id 与路由插件。
- Quota resize、reserved/committed quota、时间窗口、租户层级和 per-thread quota。
- M3 v1 不提供 `SpinLock` 之外的 OS mutex、critical-section lock、公平锁、parking 或可配置 nonblocking lock。M4 计划提供非自旋阻塞 `Mutex`：`allocx-lock` 负责平台原始阻塞锁/park-wake，`allocx-sync` 负责高层 mutex、RAII guard 与 allocator trait 转发；两层均不得在锁路径依赖 Rust 全局堆或被包装 allocator。M4 不因此承诺公平、无饥饿、ISR 安全或硬实时，平台支持矩阵及唤醒失败语义另行评审。
- 完整深度的 route 尝试树、动态文本、backtrace 和 payload 诊断仍延期；Core 当前提供固定大小首末 cause、类别集合、饱和计数及截断标记，不保存完整顺序。

## 附录：组合观察（`inspect-ext`）

AtomicStats、ShardedQuota 只使用本次原有的 `try_snapshot` 结果：成功写 `snapshot = Exact(1)`；Busy / Disabled / Corrupt 对应 Unavailable(Busy / Disabled / InvalidState)，基础字段依旧缺值，旧 `snapshot_available` 不变。失败不重试、不隐藏后代。类别失败、resize、trim、cache miss 的分母不变。

SpinLock、AllocMutex、FairAllocMutex 及其 `Profiled*` 变体向受保护的子树转发 `inspect_protected`。扩展不额外加锁、不复制 inner 到锁外补读。ProfiledSpinLock 单独记录正常完成的获取、实际观察到锁被占用的调用及 spin hint；虚假的弱 CAS 失败不是竞争。完整子树的观察不增加该锁的业务计数。持锁时间仍受节点数和定长读数影响。不同组件的逻辑量、保留量、提交量、操作暂存不是可加的全树总量。

## 18. 参考

- [RFC 0000: allocx — Composable Memory Allocation Framework](RFC-0000-allocx.md)
- [RFC 0001: Core — Workspace, Allocation Contracts, Safety, and Testkit](RFC-0001-core.md)
- [RFC 0002: Bootstrap — Raw、Source、Buffer、Arena、Vec 与 Facade](RFC-0002-bootstrap.md)
- [RFC 0003: Collections — Owned Containers, Strings, and Shared Pointers](RFC-0003-collections.md)
- [Core allocation safety contracts](../safety/core-allocation-contracts.md)
- [Unsafe review checklist](../safety/unsafe-review-checklist.md)
