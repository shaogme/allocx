# RFC 0000: allocx — Composable Memory Allocation Framework

- **Feature Name:** `allocx_composable_allocation`
- **Status:** Draft
- **RFC:** 0000
- **Created:** 2026-11-28
- **MSRV:** Rust 1.100.1 (stable)
- **Edition:** 2024
- **Tracking Issue:** TBD
- **Scope:** Architecture, allocation contracts, independent collections, reference algorithms, safety and implementation roadmap

> 本 RFC 是独立第三方 Rust 项目的提案，而非 Rust 官方 RFC 或稳定 crate API 文档。文中的 MUST / MUST NOT / SHOULD / SHOULD NOT / MAY 分别表示强制、禁止、建议、反建议和可选。RFC 0001–0004 记录 M0–M3 的契约、实现与验收；M4 Advanced 的设计规范见 [RFC 0005](RFC-0005-advanced.md)，其状态仍为 Draft。发生冲突时，各阶段专属 RFC 优先于本文概述。

Core 工作区、request/error 类型、能力 trait、安全契约和 testkit 已按 [RFC 0001: Core](RFC-0001-core.md) 实现并通过 M0 验收。RFC 0001 明确了非零 `AllocRequest`、固定错误类型、unsafe `Allocate`/`Release` 实现契约，以及 `Release` 上 range-based 默认 `try_resize` 与独立可选的 `InPlaceResize`、`Trim`、`Inspect` 能力；Core 默认 `no_std` 且无第三方生产依赖，不实现标准 allocator API 互操作；testkit 独立且不可发布。本 RFC 继续定义更广泛的架构、分配器组合、集合和算法。M4 高级组件的职责、平台边界、线程生命周期和验收要求由 [RFC 0005: M4 Advanced](RFC-0005-advanced.md) 规范。

M1 中 `raw`、`source`、`buffer`、`arena`、`Vec` 与 facade 的边界由 [RFC 0002: Bootstrap](RFC-0002-bootstrap.md) 细化。M2 自有集合、字符串、copy-on-write 和引用计数类型由 [RFC 0003: Collections](RFC-0003-collections.md) 细化。M3 的 buddy、slab、size classes、quota、route 与 sync 由 [RFC 0004: Composition](RFC-0004-composition.md) 细化。RFC 0002 将 extent 来源、调用方缓冲区、block allocator、typed collection 和 re-export 层区分开来；发生冲突时，Core unsafe 契约以 RFC 0001 为准，M1 crate 职责与组合语义以 RFC 0002 为准，M2 类型的表示和错误保证以 RFC 0003 为准，M3 组合实现细节以 RFC 0004 为准。

## 目录

- [1. Summary](#1-summary)
- [2. Motivation](#2-motivation)
- [3. Goals and non-goals](#3-goals-and-non-goals)
- [4. Guide-level explanation](#4-guide-level-explanation)
- [5. Workspace architecture](#5-workspace-architecture)
- [6. Core allocation contracts](#6-core-allocation-contracts)
- [7. Composable allocation model](#7-composable-allocation-model)
- [8. Memory sources and allocation engines](#8-memory-sources-and-allocation-engines)
- [9. Error and panic policy](#9-error-and-panic-policy)
- [10. Independent Vec](#10-independent-vec)
- [11. Independent B-tree](#11-independent-b-tree)
- [12. Other independent collections](#12-other-independent-collections)
- [13. Concurrency, lifetime and typestate](#13-concurrency-lifetime-and-typestate)
- [14. Features and distribution](#14-features-and-distribution)
- [15. Safety, security and resource limits](#15-safety-security-and-resource-limits)
- [16. Verification and performance](#16-verification-and-performance)
- [17. Drawbacks and alternatives](#17-drawbacks-and-alternatives)
- [18. Implementation roadmap](#18-implementation-roadmap)
- [19. Unresolved questions](#19-unresolved-questions)
- [20. Acceptance criteria](#20-acceptance-criteria)
- [21. References](#21-references)

## 1. Summary

`allocx` 是一套独立于 Rust 内置 `alloc` 的可组合内存分配与集合基础设施。它将内存来源、分配算法、回收机制、生命周期、并发控制、路由、配额及遥测分解为不同 crate 和能力接口，使应用可以根据工作负载构造分配器，而不被迫接受一种通用堆模型。

核心结论：

1. `allocx` 仅为 facade；所有核心契约、算法与平台适配在独立 crate 实现。
2. 集合只依赖 `allocx-core` 中的能力 trait 或其他 allocx 集合，不依赖任何具体分配器。各集合 package 可单独选择使用。
3. 所有生产库默认 `#![no_std]`，且不链接 `std` 或内置 `alloc`，不调用 `#[global_allocator]` 或 Rust 全局堆 shim。
4. 复用 `core::alloc::Layout` 作为内存布局描述，但不复用 `core::alloc::Allocator`、`GlobalAlloc`、`std::alloc::System` 或其错误、默认分配器模型；使用自有能力契约。M0 不提供标准 allocator API 的 trait impl 或双向适配器：标准 `Allocator` 不能直接作为 allocx allocator，allocx allocator 也不能直接传给要求标准 `Allocator` 的 API。Rust 1.100 稳定该 API 不改变此范围决定；未来互操作须由单独 RFC 定义分配域身份、错误映射和释放保证。
5. 默认所有可预见的资源、容量、输入错误通过 `Result` / `Option` 表达；可能因这些错误触发 panic 的便利 API 必须由 `panic-api` 独立启用。
6. B-tree 独立实现经典 B-tree（非 B+ tree），包括节点存储、查找、事务式插入、删除重平衡、范围迭代及析构。
7. 优先静态组合、显式分配域与局部生命周期；不要求全局状态、动态分发、动态元数据堆或隐式回退。
8. M4 以 [RFC 0005: Advanced](RFC-0005-advanced.md) 为规范，提供独立 `TLS`、固定登记容量的 `ThreadCache`、可选实例保留预算与托管退休、统计、`VM` 与 `NUMA` placement，不改变 Core trait 或默认 feature。
9. M4 依 [RFC 0005](RFC-0005-advanced.md) 在 M3 `SpinLock` 之外保留 LIFO `RawMutex`，并提供 FIFO `FifoRawMutex` 与高层 `Mutex`/RAII guard/allocator wrapper；FIFO 锁以状态字和独立 head/tail waiter 队列管理固定在本线程栈上的节点，unlock 直接授予队首。两种锁路径都不得调用 Rust allocator 或被包装的 allocator。
10. `Vec`/`String` 与 slice/string 互操作，拥有型集合的复制和迭代构造仍显式 fallible；Vec/String 的 serde 支持是默认关闭、无 `std`/`alloc` 的可选适配层。

## 2. Motivation

通用堆通常同时处理大小分级、对象布局、页管理、线程竞争、外部碎片、缓存、生命周期及内存返还。这些问题的最优策略依赖场景，不能由一个接口或实现自动解决。

例如：短命请求对象适合 region；固定大小节点适合 slab；大块连续空间适合 buddy 或 extent；NUMA 服务需要明确放置与远端访问策略；嵌入式设备需要严格预算和无系统调用的静态内存；实时场景则需要可验证的最坏时间、同步约束与预留。

本提案使用类型系统表达约束，而不是把这些能力压进一个带大量可选方法的万能 `Allocator`。组合并非只为接口扩展，更是为了让集合无需认识底层策略，让策略不必理解集合的业务类型。

Rust 自带 `alloc` 即使处于 `no_std` 环境仍是独立库，通常需要全局堆支持。`allocx` 不使用它，亦不试图替代编译器 sysroot 中的同名库。应用可以同时使用其他库的标准堆；依赖隔离的保证限于 allocx 生产依赖闭包。

## 3. Goals and non-goals

### 3.1 Goals

- Stable Rust 1.100.1，禁止生产实现依赖 nightly feature、specialization、allocator shim 或不稳定 ABI。
- 最小依赖：核心生产代码只使用 `core`；其他生产 crate 只使用 `core` 及批准的无 `std`、无 `alloc` 依赖。初版优先零第三方运行时依赖。
- 允许应用传入静态缓冲区、平台页源、外部自定义分配器等，而不要求系统堆；外部实现须实现 allocx 自有能力契约，Rust 标准 allocator API 暂不自动适配。
- 同一集合可使用任意满足最小能力约束的 allocator；不要求 `Clone`、`Default`、`Send`、`Sync` 或 `'static`（除非对应操作确实需要）。
- 支持不回收单块物理空间但可逻辑释放的 arena；支持可单块回收的 heap、pool 与 slab。
- 为有阻塞平台能力的目标提供可选非自旋互斥锁，同时保留 M3 自旋锁和单线程使用路径。
- 允许 allocator 选择性使用有界线程本地缓存；TLS 状态、缓存元数据和线程退出清理均不依赖 Rust 全局堆。
- 可选地为连续序列与 UTF-8 字符串提供 serde 序列化及显式 allocator 的反序列化 seed；不启用 serde 的 `std`/`alloc` feature。
- 所有资源获取可失败，所有释放路径不依赖额外分配；明确失败原子性与输入所有权恢复。
- 算法、unsafe 不变量和测试门禁形成可审核规范，而非只提供接口名。

### 3.2 Non-goals

- 不保证整个程序永不 panic；用户 `Ord`、`Drop`、`Clone`、回调、栈溢出、硬件故障及 `panic=abort` 不受库控制。
- 不保证任何 backend 在内核 OOM killer、虚拟内存 overcommit 等情形下都能同步返回错误。
- 不要求与标准 `Vec` / `BTreeMap` 源代码、布局、ABI 或语义完全兼容。
- 不提供隐式 allocator 的普通 serde `Deserialize`，也不要求非连续集合提供 serde 或 slice 互操作。
- 不在第一阶段提供完整标准库集合镜像、GC、持久化 B-tree、并发无锁 B-tree、自动 NUMA 调度或硬实时证明。
- 不承诺跨 crate/版本的 Rust ABI，也不把所有算法强制转换成统一动态接口。

## 4. Guide-level explanation

### 4.1 独立集合与外部 allocator

```toml
[dependencies]
allocx-core = "0.2"
allocx-vec = { version = "0.2", default-features = false }
allocx-btree = { version = "0.2", default-features = false }
allocx-arena = { version = "0.2", default-features = false }
allocx-buffer = { version = "0.2", default-features = false }
```

下面的示例只用于说明拟议 API，不表示已发布的版本。

```rust
use core::{alloc::Layout, mem::MaybeUninit};
use allocx_buffer::BufferSource;
use allocx_arena::{Arena, Bump};
use allocx_core::AllocRequest;
use allocx_vec::Vec;
use allocx_btree::BTreeMap;

let mut memory = [MaybeUninit::<u8>::uninit(); 8192];
let source = BufferSource::new(&mut memory);
let request = AllocRequest::try_new(Layout::from_size_align(8192, 1)?)?;
let mut arena = Arena::try_new_in(source, request, Bump).map_err(|error| error.error())?;
{
    let mut values = Vec::new_in(&arena);
    let mut index = BTreeMap::new_in(&arena);
    values.try_push(42_u32)?;
    index.try_insert(7_u32, 42_u32)?;
    // Err 的转换由应用自行实现；两个集合可以使用不同的 A。
}
arena.try_reset()?; // 必须已逻辑释放所有块；mem::forget 遗留的块会使重置失败。
```

默认 API 不隐式选取 allocator。空集合构造不会分配。借用 allocator 时，集合的存活范围不能越过 allocator 或其底层缓冲区。

`Vec<T, A>` 可直接传给切片参数并调用切片算法：

```rust
use allocx_core::Release;
use allocx_vec::Vec;

fn checksum(values: &[u32]) -> u32 {
    values.iter().copied().sum()
}

fn use_vec<A: Release>(values: &mut Vec<u32, A>) -> u32 {
    values.sort_unstable();
    checksum(values)
}
```

`Vec` 的可变解引用只提供当前元素的 `&mut [T]`，不改变长度或容量。索引越界仍会 panic；要求静态限制索引的应用可在自己的 manifest 中设置：

```toml
[lints.clippy]
indexing_slicing = "deny"
```

克隆与迭代构造仍需显式调用 `try_clone`, `try_clone_in` 或 `try_from_iter_in`，从而保留 allocator 和资源失败语义。

### 4.2 通过 facade 选择组件

```toml
[dependencies]
allocx = { version = "0.2", default-features = false, features = ["buffer", "vec", "btree", "arena", "quota"] }
```

```rust
use allocx::{vec::Vec, btree::BTreeMap, arena::Arena};
```

Facade 不会为 `Vec` 或 `BTreeMap` 注入默认 allocator，也不自动构造全局单例。

### 4.3 组合示例

```text
Vec<T, &SpinLock<Quota<Buddy<StaticBuffer, Inline4K>>>>
BTreeMap<K, V, &SizeClasses<'arena, N, dyn Release>>
Vec<T, &Arena<BufferSource<'buffer>>>
```

以上为类型关系示意。多 class 路由应使用满足相应 trait bounds 的 `SizeClasses`，而不是把分配策略塞入集合。M3 以外层 `SpinLock` 同步包含 `Quota` 与 backend 的状态；M4 还可选择非自旋 `AllocMutex` 或 `FairAllocMutex`。`Quota` 计客户 request，buddy 管理块，静态缓冲区提供真实内存。B-tree 通常需要多种节点布局，宜路由到多个 slab 或通用块分配器。M3 组合细节见 [RFC 0004](RFC-0004-composition.md)。

组合不要求每个组件实现全部能力。例如只有逐块分配的组件不自动获得独占 reset，只有页来源的组件不自动成为集合 allocator。

## 5. Workspace architecture

### 5.1 Crate decomposition

| Crate | 职责 | 生产依赖（直接） | 阶段 |
| --- | --- | --- | --- |
| `allocx` | re-export、feature 转发和完全安全的组合适配器 | core + 显式选择的 crate | 1 |
| `allocx-core` | `AllocRequest`、错误、能力 trait、安全契约，以及 `RawBuffer`、`BlockGuard`、`InitGuard` 所有权原语；复用 `core::alloc::Layout` | Rust `core` | 0–1 |
| `allocx-source` | `Extent`、`ExtentSource`、source 错误和契约；extent 是粗粒度连续范围，不是可逐块释放的 allocator block | allocx-core | 1 |
| `allocx-buffer` | 从调用方独占借用的字节区提供 extent；本身不实现 `Allocate` | allocx-source | 1 |
| `allocx-arena` | 在稳定租约上分配；显式选择尾策略，reset 要求独占借用且活块数为零 | allocx-core, allocx-index, allocx-source | 1 |
| `allocx-vec` | Vec、拥有型迭代器；经 Core raw-storage helpers 管理 backing block | allocx-core | 1 |
| `allocx-btree` | 自有 BTreeMap、BTreeSet、节点算法 | allocx-core | 2 |
| `allocx-box` | 独占拥有对象 | allocx-core | 2 |
| `allocx-string` | UTF-8 字符串 | allocx-core, allocx-vec | 2 |
| `allocx-deque` | 自有 VecDeque 与 LinkedList | allocx-core | 2 |
| `allocx-binary-heap` | 自有最大 BinaryHeap | allocx-core, allocx-vec | 2 |
| `allocx-cow` | 借用态与 fallible 拥有态转换 | allocx-core, allocx-vec, allocx-string | 2 |
| `allocx-rc` | 自有 Rc 与 Weak | allocx-core | 2 |
| `allocx-arc` | 目标支持时的自有 Arc 与 Weak | allocx-core | 2 |
| `allocx-buddy` | 2 的幂块管理、合并 | allocx-core, allocx-source | 3 |
| `allocx-slab` | 固定规格对象槽、内嵌位图和空页 trim | allocx-core | 3 |
| `allocx-classes` | 大小/对齐分级、路由 | allocx-core | 3 |
| `allocx-observe` | 并发记账的单次精确采样与分片隔离 | Rust `core` | 4 |
| `allocx-quota` | 字节/块预算及回滚；可选分片硬限额 | allocx-core；sharded 可选依赖 allocx-observe | 3–4 |
| `allocx-sync` | 高层锁与 allocator 访问适配；M3 提供 `SpinLock`，M4 增加基于平台原始锁的非自旋通用锁与 RAII guard、专用 `AllocMutex` / `FairAllocMutex` 和 Core trait 转发 | allocx-core；M4 可选依赖 allocx-lock | 3–4 |
| `allocx-shard` | 同构分片；固定窗口或实验性借用目录证明归属 | 默认 allocx-core；按需引入锁和引擎 | 3/4 |
| `allocx-route` | deterministic layout route、tagged fallback owner | allocx-core | 3 |
| `allocx-lock` | 平台原始互斥锁与 park/wake 后端；按目标适配 OS/RTOS，不访问 payload 或 allocator | Rust `core`；目标对应的无 `std` 平台 API | 4 |
| `allocx-tls` | OS 原生线程本地 key、fallible 初始化、闭包式访问和线程退出清理；每线程状态由显式 allocx allocator 提供存储 | allocx-core；目标对应的无 `std` 平台 API | 4 |
| `allocx-cache` | 固定 class 与固定容量的块缓存；`thread-local` 变体使用静态登记、同代本地缓存与可选保留预算 | allocx-core；`thread-local` 可选依赖 allocx-tls，`managed-retire` 依赖 `thread-local` | 4 |
| `allocx-stats` | 无额外分配的计数与快照 | allocx-core；atomic 可选依赖 allocx-observe，quota-lanes 可选依赖 allocx-quota | 4 |
| `allocx-vm` | OS 虚拟内存后端，平台分模块 | allocx-core, allocx-source | 4 |
| `allocx-numa` | NUMA 放置策略与 VM/source capability 适配 | `allocx-core`, `allocx-source`, `allocx-vm` | 4 |
| `allocx-testkit` | 故障注入、模型 allocator、trace；M0 边界见 [RFC 0001](RFC-0001-core.md) | 测试专用，可使用 std | 0–4 |

阶段是实现依赖顺序，不表示已实现。Core 提供 raw ownership helpers 作为有完整安全契约的公共根导出；它们不选择 source、不定义 allocator 策略，也不会由 facade 重新导出。集合的 allocator 参数不暴露这些底层类型。M4 的 crate 职责仅为路线图；平台锁、`TLS` key 生命周期、`ThreadCache` 登记、双重预留与退休、`VM` 和 `NUMA` 的完整语义以 [RFC 0005](RFC-0005-advanced.md) 为准。所有 M4 能力和 feature 均 opt-in，不进入默认 feature。

### 5.2 Dependency graph

箭头 `A --> B` 表示 A 编译期依赖 B；集合与 allocator 实现之间没有依赖箭头。

```mermaid
flowchart TD
    F[allocx facade] --> V[allocx-vec]
    F --> T[allocx-btree]
    F --> B[allocx-box]
    F --> Sg[allocx-string]
    F --> D[allocx-deque]
    F --> H[allocx-binary-heap]
    F --> W[allocx-cow]
    F --> Rc[allocx-rc]
    F --> Ar[allocx-arc]
    F --> A[allocx-arena]
    F --> Q[allocx-quota / route]
    F --> SY[allocx-sync]
    F --> E[allocx-buddy / slab]
    F --> K[allocx-cache]
    F --> TL[allocx-tls]
    F --> M[allocx-buffer / vm]
    F --> C[allocx-core]
    V --> C
    T --> C
    B --> C
    D --> C
    Sg --> V
    H --> V
    H --> C
    W --> V
    W --> Sg
    W --> C
    Rc --> C
    Ar --> C
    A --> C
    A --> S
    Q --> C
    E --> C
    K --> C
    K -. optional thread-local feature .-> TL
    SY --> L[allocx-lock]
    TL --> C
    E --> S[allocx-source]
    M --> S
    S --> C
```

生产集合不得依赖 facade、具体 allocator 或 `allocx-source`。组件之间通过公开 trait、组合结构或用户提供的泛型参数连接，不通过相互依赖绑定实现。禁止循环依赖及由 dev-dependency 污染正常依赖闭包。

### 5.3 Workspace layout

```text
allocx/
├── Cargo.toml
├── rust-toolchain.toml
├── docs/rfcs/RFC-0000-allocx.md
├── docs/rfcs/RFC-0001-core.md
├── docs/rfcs/RFC-0002-bootstrap.md
├── docs/rfcs/RFC-0003-collections.md
├── docs/rfcs/RFC-0004-composition.md
├── docs/safety/{README,core-allocation-contracts,unsafe-review-checklist}.md
├── crates/
│   ├── allocx/
│   ├── allocx-core/src/{lib,contracts,ownership}.rs
│   ├── allocx-vec/src/{lib,vec,iter,raw}.rs
│   ├── allocx-btree/src/{lib,map,set,node,search,insert,remove,iter,drop}.rs
│   ├── allocx-box/
│   ├── allocx-string/
│   ├── allocx-deque/src/{lib,vec_deque,linked_list}.rs
│   ├── allocx-binary-heap/
│   ├── allocx-cow/
│   ├── allocx-rc/
│   ├── allocx-arc/
│   ├── allocx-tls/src/{lib,key,platform}.rs
│   ├── allocx-cache/src/{lib,cache,thread_cache}.rs
│   ├── allocx-source/
│   ├── allocx-buffer/
│   ├── allocx-arena/
│   └── ...
├── tests/{no-alloc-link,conformance,compile-fail}/
├── fuzz/
└── benches/
```

工作区统一 MSRV 和 license 元数据，发布可独立，但 `allocx-core` 同一 ABI 无关的契约 major 版本须一致。crate 名称为规划名称，尚未检查 crates.io 名称占用；正式发布前须确认。

## 6. Core allocation contracts

本节概述框架共用的分配契约。request/error 类型、unsafe 前置与后置条件、可选能力边界及 testkit 细节以 [RFC 0001](RFC-0001-core.md) 为准。

### 6.1 Layout 与非零请求

使用 `core::alloc::Layout` 描述大小、对齐及组合布局。它属于 `core`，不会引入 Rust `alloc`、全局堆或 `Allocator` trait 依赖；重新定义同一抽象只会增加重复实现和与 Rust 类型布局不一致的风险。实现使用 `Layout::new::<T>()`、`Layout::array::<T>(count)`、`Layout::from_size_align(size, align)`、`extend` 和 `pad_to_align`，并把构造失败转换为 allocx 对应的错误。

`Layout` 允许大小为零，数组布局也允许 ZST；`AllocRequest` 则只表示非零分配。`Layout` 自身负责拒绝非法对齐及超过 `isize::MAX` 的布局。所有额外容量、头部和对齐运算仍须使用 checked arithmetic。零大小对象由集合的 ZST 路径处理，不交给 raw allocator。

集合计算容量或数组布局溢出时映射为 `ReserveError::CapacityOverflow`；组合器内部无法表示的有效客户布局映射为 `AllocError::UnsupportedLayout`。`AllocRequest::try_new` 只需拒绝零大小，因为其输入 `Layout` 已验证。

```rust
use core::{alloc::Layout, ptr::NonNull};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AllocRequestError { ZeroSize }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AllocErrorKind {
    Exhausted,
    UnsupportedLayout,
    QuotaExceeded,
    MetadataExhausted,
    WouldBlock,
    CorruptState,
    Backend,
}

pub struct ErrorFlags(u16); // private category bitset
pub struct BackendDomain(u8); // predefined namespaces plus checked custom values
pub struct BackendError { domain: BackendDomain, code: i32 }
pub struct ErrorCause { kind: AllocErrorKind, backend: Option<BackendError> }
pub struct AllocError {
    first: ErrorCause,
    final_cause: ErrorCause,
    flags: ErrorFlags,
    failure_count: u16,
    context_truncated: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ReserveError { CapacityOverflow, Alloc(AllocError) }
```

### 6.2 最小能力：Allocate + Release

集合只需要 byte allocation 与逻辑 release；不要求 allocator 知道元素类型、原地 resize、返回真实物理页或线程安全。每个 `Release` 都提供 range-based `try_resize`：默认实现按映射 allocate–copy–release，allocator 可以覆盖完整操作。两个 `unsafe trait` 的实现方承担内存安全契约。

```rust
use core::{alloc::Layout, ptr::NonNull};

#[derive(Clone, Copy, Debug)]
pub struct AllocRequest {
    layout: Layout, // valid and nonzero
}
impl AllocRequest {
    pub fn try_new(layout: Layout) -> Result<Self, AllocRequestError>;
    pub const fn layout(&self) -> &Layout;
}

pub unsafe trait Allocate {
    fn try_allocate(&self, request: AllocRequest)
        -> Result<NonNull<u8>, AllocError>;
}

pub trait Zeroed: Allocate {
    fn try_allocate_zeroed(&self, request: AllocRequest)
        -> Result<NonNull<u8>, AllocError>;
}

pub unsafe trait Release: Allocate {
    /// Safety: ptr must be a live block from this allocation domain,
    /// with exactly the original request, owned by the caller.
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest);
}
```

选择原始指针与精确请求布局作为基础 ABI-free 契约，而不在所有分配上强制存储 heap header、动态 token 或 usable size。底层可过度分配，但调用方只能访问所请求的大小，且必须传回原始布局。资源追踪及归属 metadata 由实际需要它的组件承担。

| 项 | 强制契约 |
| --- | --- |
| 成功 | 非空、对齐、可读写（读取前须初始化）、至少 `size` 字节、有效 provenance、与其他活块不重叠 |
| 失败 | 返回 `Err`；不转移任何块所有权；既有块保持有效；内部状态可变化但不遗留无主的新活块 |
| 生命周期 | 内存在 release、合法 resize 或 allocator/其来源可合法销毁之前有效；安全操作不得提前失效 |
| 释放 | 精确匹配分配域、指针与原始请求；只能一次；调用后逻辑所有权终止 |
| Release | 不 panic、不 unwind、不依赖可能失败的新资源获取；可延迟复用与物理回收 |
| 移动 | 移动 allocator handle 不得使已有块失效；内联自引用实现必须先借用外部稳定存储或使用 pinned owner |
| 元数据 | 不允许未初始化读取、溢出、通过无 provenance 地址伪造可解引用指针 |
| 错误 | 常规资源耗尽、限制和不支持的布局返回错误；不能把常规失败转成 panic 或主动 abort |

`try_allocate` 安全调用可获得 raw pointer，泄漏允许；raw pointer 解引用、构造引用、释放由调用者维护其安全前提。unsafe `Allocate` 实现必须保证成功块大小、对齐、provenance、唯一性和存活期；安全的 `&self` 操作不得使任何仍活块失效。`Release::release` 的调用者必须保证该指针来自同一分配域、使用原始请求、独占拥有且没有仍可访问的引用。任何 allocator 的 unsafe trait 实现错误可能导致 UB。`Release` 的内存回收是逻辑意义，而非保证归还 OS。

`&A` 可在 `A: Allocate + ?Sized` 时通过受审计的 forwarding impl 实现 `Allocate`；在 `A: Release + ?Sized` 时实现 `Release`，并只转发到同一实例。`&mut A` forwarding 同理但不是基本要求。`Clone` 不表示分配域等价；两实例即使 `PartialEq` 相等也不得交叉释放，除非其实现明确保证同域。

[RFC 0008](RFC-0008-allocation-domain.md) 在 0.3 引入可选的共享锚点：先组合完整管线，再从同一个 `Domain` 借出两个句柄。C5 要求任意共享别名上的安全操作都维持活块的完整释放与 resize 路径。转接须在独占借用中校验真实句柄和当前精确请求；成功 resize 后新请求取代原请求。首个使用者是 `LinkedList`，不增加每块标签，也不改变普通分配路径。

### 6.3 Resize and optional capability traits

```rust
pub struct ResizeRange {
    pub source_offset: usize,
    pub destination_offset: usize,
    pub len: usize,
}

pub unsafe trait Release: Allocate {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest);

    unsafe fn try_resize(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError>;

    unsafe fn try_resize_via_allocate_copy_release(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError>;
}

pub unsafe trait InPlaceResize: Release {
    /// Safety: ptr is uniquely owned by this allocation domain and old is exact.
    unsafe fn try_resize_in_place(
        &self, ptr: NonNull<u8>, old: AllocRequest, new: AllocRequest,
    ) -> Result<(), AllocError>;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrimReport {
    bytes_released: usize,
    blocks_released: usize,
}
impl TrimReport {
    pub const fn bytes_released(self) -> usize;
    pub const fn blocks_released(self) -> usize;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrimError {
    completed: TrimReport,
    cause: AllocError,
}
impl TrimError {
    pub const fn completed(self) -> TrimReport;
    pub const fn cause(self) -> AllocError;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MemoryStats {
    live_requested_bytes: Option<usize>,
    live_blocks: Option<usize>,
    retained_bytes: Option<usize>,
    source_reserved_bytes: Option<usize>,
    source_committed_bytes: Option<usize>,
    peak_live_bytes: Option<usize>,
    failed_requests: Option<usize>,
    counters_saturated: bool,
}
impl MemoryStats {
    pub const fn live_requested_bytes(self) -> Option<usize>;
    pub const fn live_blocks(self) -> Option<usize>;
    pub const fn retained_bytes(self) -> Option<usize>;
    pub const fn source_reserved_bytes(self) -> Option<usize>;
    pub const fn source_committed_bytes(self) -> Option<usize>;
    pub const fn peak_live_bytes(self) -> Option<usize>;
    pub const fn failed_requests(self) -> Option<usize>;
    pub const fn counters_saturated(self) -> bool;
}

pub unsafe trait Trim: Release {
    fn try_trim(&mut self, target_bytes: usize)
        -> Result<TrimReport, TrimError>;
}

pub trait Inspect {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>);
}
```

- `Release::try_resize`: `ResizeRange` 用旧/新 block 起点相对的字节 offset 描述完整映射。默认 helper 检查范围边界、checked arithmetic 和区间互叠，再经同一 allocator allocate–copy–release；任何错误都是最终错误，旧 owner、request 与内容保持不变。override 必须实现同一完整映射与失败保证。未映射的新存储不构成已初始化值。
- `InPlaceResize`: 成功地址不变且原 provenance 仍适合新的访问范围；失败旧请求不变。禁止通过移动实现伪装原地 resize。
- `Trim`: 这是 unsafe capability；实现者必须保证仅回收无活对象的缓存或空闲 extent，不能使任何仍活块失效。`target_bytes` 是本次期望回收量，零表示 no-op；因不可拆分的块粒度，实际回收量可以少于目标，或仅因最后一个完整块而略高于目标。`bytes_released` 表示已成功交还给下一层 source 的字节数，不表示一定已归还操作系统。部分进展后失败时，`TrimError.completed` 报告已完成的回收量；实现不得把已完成工作误报为未发生。
- `Inspect`: 将本节点及其可观察子树追加到调用方提供的有界缓冲；基础字段精确或以 `None` 表示不可用。仅在实现承诺的同步边界内联合解释，独立原子读数、显式采样批次和全树不共享原子时刻。可选 `inspect-ext` 在同一次遍历写第三块缓冲，分离数值质量、覆盖范围与观察窗口，不以估算值冒充精确值；缓冲截断状态和计数饱和分别报告。节点 tag、parent、字段口径和安全读取见 [RFC 0001](RFC-0001-core.md)。
- `Reset`: 不作为所有 allocator 的必选 trait。安全 reset 由具体 region owner 的独占借用提供；多 handle 的强制 reset 若存在必须是 unsafe，且调用者保证没有活引用和活块被继续访问。
- `Zeroed`: 初版为所有 `Allocate` 实现自动提供安全 helper `try_allocate_zeroed`（先申请，再对请求的字节范围置零）；不增加 allocator 的实现义务，也不隐含任意 `T` 的零位模式有效。

`Release::try_resize` 是完整操作而非能力探测，因此 `Vec`、`String`、`VecDeque` 和 `BinaryHeap` 都可在现有 `A: Release` bound 下调用它。连续序列传一个 initialized-prefix range；`VecDeque` 以至多两个 range 把环形逻辑顺序映射到新 block 前缀。wrapper 必须在自身边界保留分配域、路由、统计、配额和同步语义；不能把 inner 返回的资源错误解释成“能力不支持”后重试。`InPlaceResize` 仍只保留前缀且不替代任意 range 映射。

### 6.4 资源所有权与可选 guard

Core 根导出 `BlockGuard<'a, A: Release + ?Sized>`、`RawBuffer<T, A>` 和 `InitGuard<T>`，并为三者提供正式 rustdoc 契约。`BlockGuard` 以精确 request 申请并持有 block；armed 时 `Drop` 对原 allocator 执行一次 release，`into_raw_parts` 消耗 guard 并一次性转移指针与 request。`RawBuffer` 持有 typed storage 和 allocator handle，但不记录初始化长度或析构 `T`；移动已初始化值的容量变更是 unsafe。`InitGuard` 只负责已初始化前缀，unsafe 构造要求调用方提供有效且独占的未初始化槽，`disarm` 消耗 guard 并转移前缀。若用户析构 panic，当前元素不会重试，剩余值可能泄漏；这三个 helper 不把裸指针转成安全引用，也不替集合维护长度或类型不变量。它们使用 `core`，不需要 heap。

底层分配返回 `NonNull<u8>` 并不构成拥有型安全对象；`Box`、`Vec`、节点和 RAII guard 才承载所有权。释放 allocator 之前先析构/释放它所属的所有块；忘记集合允许泄漏，但不得产生可访问的悬垂引用。安全 allocator 不得仅凭引用计数之外的假设回收其他仍活 handle 的内存。

### 6.5 动态分发与扩展

基础 trait 无泛型方法、关联常量或 `Self: Sized` 约束，设计为 dyn-compatible。`Vec<T, &dyn Release>` 可选；默认泛型静态分发。不能依赖运行时 RTTI 猜测能力。第三方实现可只实现其具备的 trait，不能以 panic/abort 代替未实现能力。

### 6.6 安全操作能力（0.2）

`allocx-core` 也定义安全、独立的操作契约。它们不扩充 `Allocate` 或 `Release` 的方法集，不能作为 unsafe 代码的可信前提。`InspectableRelease: Release + Inspect` 是现有能力的组合，由 Core 统一实现并供 `dyn InspectableRelease` 使用。转发 `&A` 不获得新的 `Trim` 或其他可选能力。

- `TryClone` 按类型原有语义取得第二个同类型值，错误由关联类型给出。`Rc`、`Arc` 及两种 `Weak` 只增加对应引用计数，失败返回 `RefCountError`；它们不要求 payload 或 allocator 可克隆。
- `AllocatorAware` 暴露实际持有的句柄。`TryCloneIn` 仅依赖这一能力，关联类型 `Cloned<B>: AllocatorAware<Allocator = B>` 绑定显式目标及其生命周期。它不要求源句柄可克隆，也不假定 `Cloned<A> = Self`。两种复制契约都用于静态分发；`&dyn Release` 仍可作为句柄。
- 各集合分别实现构造、预留、插入和收集能力，见 [RFC 0003 §4.4](RFC-0003-collections.md#44-02-操作与恢复协议)。来源回收、引擎生命周期、树的 Entry/Range 及计数控制块均保留各自的专用语义，不合并成一个集合超级 trait。

## 7. Composable allocation model

### 7.1 Responsibilities

| 层级 | 职责 | 示例 | 不应承担 |
| --- | --- | --- | --- |
| Source | 取得/归还稳定 extent 或页 | buffer、VM、物理页映射 | 集合元素生命周期 |
| Engine | 切分、分配及合并块 | buddy、slab、arena | 应用路由和预算策略 |
| Routing | 根据布局/域选择后端 | size classes、fallback、NUMA | 伪造内存归属 |
| Policy | 配额、缓存、统计 | quota、cache、stats | 擅自撤销活块 |
| Access | 并发、独占或局部访问 | `SpinLock`、平台 `RawMutex`、高层 `AllocMutex`、local handle | 隐式扩大后端线程能力 |
| Lifetime | 资源范围与批量 reset | scoped region | 擅自运行未知类型的析构 |
| Consumer | typed ownership 与集合语义 | Vec、BTreeMap、Box | 决定系统页分配算法 |

这些层次不是固定 pipeline；组件组合顺序影响语义。例如 `Quota<Cache<A>>` 限制客户端活请求，`Cache<Quota<A>>` 还会计入被 cache 持有的后端块。不得宣称两者等价。

### 7.2 Composition invariants

`Wrapper<A>` 必须为 `Release::try_resize` 保持自身的分配域与策略语义。wrapper 可完整转发内层操作，也可在自己的边界调用默认 helper；若要避免绕过预算、路由、header、统计或锁，必须覆盖该方法。`Quota` 对客户逻辑净增长记账，`Stats` 与 tracing 记录一次逻辑 resize；缓存 wrapper 的默认 helper 经 wrapper 自己分配和释放。缓存本身不自动支持 `InPlaceResize`；NUMA wrapper 不自动提供真实局部性承诺。

组合组件 MUST：

- 保持分配域、布局、对齐、初始化和 provenance；跨层 release 顺序与分配路径一致。
- 不依赖全局 allocator 为自身元数据分配内存；优先内联、调用者提供、intrusive metadata 或显式独立来源。
- 不在释放过程中动态扩展记录表；并发组件需明确锁顺序和重入策略。
- 初始化、扩容 metadata 与创建新 extent 都可能失败；提供事务式回滚或明确的部分进展报告。
- 暴露逻辑活字节、保留字节、实际返还字节等不同指标，不能用单一 `allocated` 混淆。

### 7.3 Routing: ownership is not a heuristic

`ByLayout<A, B>` 在映射固定且精确布局可复现时，可凭请求确定原始 backend；映射配置在活块期间不可变。`Fallback<A, B>` 不能仅凭 layout 反推出 owner，因为相同布局可能由任一后端分配。所有把多个 `Release` backend 合成一个 `Allocate + Release` 域的 router 构造器都必须是 `unsafe`：调用者须保证不同 backend 返回的同时存活 block 地址范围互不重叠。这也覆盖移动式 resize 期间新旧 block 同时存活的窗口。Core 的单 backend 分配域契约不能单独推出跨 backend 不重叠。

Fallback v1 采用显式内部 header，记录 backend tag、原始 backend request 和偏移（可由请求重建则省略重复字段）。计算 `header + padding + payload` 使用 checked arithmetic；底层对齐为两者最大值，返回从原始指针派生的 payload 指针。release 由 payload 回退到正确 header，再恢复原始指针和请求。整个底层块必须满足原始 allocator 契约。禁止通过扫描地址范围猜测 owner，除非具有单独已证明的排他区间 ownership 接口及精确分配元数据。

Fallback 默认只对 `Exhausted`、`UnsupportedLayout` 重试；`QuotaExceeded`、`WouldBlock` 可分别显式开启，`MetadataExhausted`、`CorruptState` 和 `Backend` 不提供重试开关。聚合错误只有在 flags 中每个类别都获当前 policy 允许时才可继续路由，避免最终类别掩盖较早的不可重试原因。两次尝试均失败时，Core 固定大小摘要保留最早与最终 cause、出现过的类别位及饱和失败原因数；中间原因未逐项保存时置 `context_truncated`。Fallback 另用固定饱和计数记录实际触发的 retry、secondary 恢复和 secondary 失败。错误值和诊断路径不分配；header 与 owner 规则见 [RFC 0004](RFC-0004-composition.md)。

`ShardedAllocator` 的分片提示只决定**新申请**的第一个候选，不是 release 凭证。通用多端点构造仍为 `unsafe`：同时存活的完整存储（包括隐藏前后缀、元数据和 resize 两侧）必须隔离；端点及全部合法别名必须维持域连续性。可证明每个端点独占固定地址范围时，`try_windows` 校验有序互斥区间，逐次核对成功块的完整范围；否则可显式选用 `try_table`，在调用方独占借出的有界目录中记录实际成功片、原指针和请求。两者均不扩大底层请求。安全的 `FixedPools` 不接受任意端点，它在内部独占切分 backing，封闭构造来源与引擎并承担上述证明。

根与 `lane(i)` 共享归还协议，不暴露可置换的后端。默认不跨片；只有显式配置且整条错误链均为 `Exhausted` 才按环形限次探测。分片与 [ShardedQuota](RFC-0004-composition.md#105-shardedquota) 的额度局部性是不同问题。分片策略、目录满和跨片 resize 见 [RFC 0004 §9.5](RFC-0004-composition.md#95-allocx-shard选片与归属分离)。

### 7.4 Quota

v1 以请求字节和活块数作为计费单位；在底层分配前预留预算，失败回滚，成功转为活账；release 在完成底层逻辑释放后扣减。并发时通过锁或原子事务完成两维预算预留（不使用两次不协调的原子更新）。`Quota` 覆盖统一 `Release::try_resize`：扩大前预留请求字节差额，inner 错误时回滚，成功后提交；缩小则在 inner 成功后返还差额，块数不变。此客户逻辑净增长口径不计 allocate–copy–release 的临时双块峰值。`InPlaceResize` 仍仅在 inner 有该独立能力时转发，且仅在成功后更新账目；具体 quota 与峰值语义见 [RFC 0004](RFC-0004-composition.md)。

可选的 `sharded-quota` 提供 `ShardedQuota<A, N>`：额度而非内存域分片，完整双维预留使用单字 CAS。动态竞争可能保守拒绝；上限不可编码则构造失败。它不使底层引擎自动可共享，也不替换完整字宽限额的 `Quota`。详见 [RFC 0004 §10.5](RFC-0004-composition.md#105-shardedquota)。

### 7.5 Cache and statistics

`allocx-cache` 是 policy wrapper，不取得 extent、不选底层 allocator。缓存只接收已逻辑释放的块；再次分配时视为新活块，初始化状态未知。基础 `Cache` 使用固定 class table 和有界 slots，不在分配或释放路径动态扩容。

缓存以不可变的 `(size, align)` class 表规范化请求。命中 class 的 allocation 向上游申请 class layout，保证其覆盖原始 request；release 从原始 request 重算同一 class，并用 class layout 归还或缓存 block。未匹配 class 的 request 按精确 layout 透传。class 表在相关 block 存活期间不可变。不能仅因缓存 block 较大，就用不同的 upstream request 释放它。

普通固定容量 `Cache` 可通过独占 `Trim` 归还自身持有的空闲 block，并报告直接返还给 upstream 的实际回收量；它不把更深层 `Trim` 合并到同一报告。`Cache` 的 `Release::try_resize` 默认路径在 wrapper 边界建立新 class owner、复制 ranges，再按旧 request 缓存或释放旧 block；只有能保持 class request 和 owner 规则时才可专门覆盖。`InPlaceResize` 遵循原有独立能力规则。

`Stats` 记录本节点的精确账目并输出 `Inspect` 子树；每次最终失败 allocation request 只增加一次 `failed_requests`，并按错误摘要 `flags` 对每个不同类别各计一次。类别计数之和不等于 `failed_requests`，也不包含已被 `Fallback` 恢复的 primary 错误。扩展事件计数不改变 Core 口径。当前 `allocx-cache` 与 `allocx-stats` 的源码行为可由各 crate 检查；M3 组合边界见 RFC 0004。

M4 `ThreadCache` 的静态登记、class header、预算、主动交接、退出清理、`Inspect` counter 和 `Stats` wrapper 顺序由 RFC 0005 规范。只缓存当前登记同代归还的块。跨 context 或退休后归还仍使用同一上游和精确 class request。不得据此推断全局 `Trim` 或跨线程枚举 TLS 的能力。

可选的 `atomic-stats` 提供 `AtomicStats<A, N>`：默认关闭全局峰值，快照要么精确到一个节点，要么明确不可用。`quota-stats-lanes` 启用组合入口 `quota_lane(i)`，将同一 worker 绑定到两层。三者默认均关闭，平台、观察协议与性能边界见 [RFC 0005 §10.4](RFC-0005-advanced.md#104-atomicstats)。

## 8. Memory sources and allocation engines

### 8.1 Source contracts

`allocx-source` 不被集合依赖。Extent 来源提供一段稳定、连续、可写的虚拟地址空间，不等于物理连续；物理页源以独立 handle 表示未映射 frame，只有通过合法映射获得 CPU 可访问地址后才可用于普通 Rust 对象。

```rust
use allocx_core::BackendDomain;

pub struct Extent { /* private: base and valid extent layout */ }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SourceError { Exhausted, Unsupported, Backend { domain: BackendDomain, code: i32 } }

pub unsafe trait ExtentSource {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError>;
    /// Safety: extent came from this source and has no live derived blocks.
    unsafe fn release_extent(&mut self, extent: Extent);
}
```

`ExtentSource` 的 unsafe 实现必须保证：`try_acquire` 成功时返回的 extent 至少满足请求的大小与对齐，并指向有效 provenance 的稳定、可写虚拟地址范围；额外长度可以用于 engine metadata，extent 长度不超过 `isize::MAX`。失败时不转移 extent 所有权，不使已有 extent 失效。`Extent` 非 `Copy`/`Clone`，由 `ExtentSource` 实现通过 unsafe 构造器创建，并提供只读的 base、length、alignment 访问器；extent 本身不自动归还，owner 须跟踪来源归属，并在初始化失败时归还。

来源必须在所有派生块结束前维持有效映射，不能移动/回收活 extent；`release_extent` 只能接收本来源创建且没有活派生块的 extent，不可 unwind、不可获取新内存。OS 释放失败可能保留资源，必须区分“证实仍持有，可重试”和“所有权不明，封锁且不得再用旧址”，并提供诊断，不能让错误导致 Rust 可访问的活块失效。缓冲区后端必须借用 `&mut [MaybeUninit<u8>]` 或等价独占存储，不从 shared slice 直接派生可写块。

`Allocate` 通过 `&self` 分配，而 `ExtentSource` 用 `&mut self` 管理来源。需要按需获取 extent 的 engine 必须通过经过审计的内部可变性或锁来串行化来源调用，不能把锁冲突变成 panic；如果不能立即取得访问权，应在尚未修改分配状态时返回 `WouldBlock`。只在独占初始化阶段一次性取 extent 的 backend 不需要为后续分配保留 source handle。

`Extent` 提供 `base() -> NonNull<u8>`、`len() -> usize` 和 `align() -> usize` 只读访问器，并提供 `unsafe fn from_raw_parts(base: NonNull<u8>, len: usize, align: usize) -> Self` 构造器，以允许第三方 source 实现创建它。构造时须保证 `0 < len <= isize::MAX`、`align` 为 2 的幂、base 满足该对齐，且范围属于有效、稳定、可写的来源内存；在 extent 归还前不得失效。`release_extent` 的调用者须保证 extent 由同一来源实例产生、尚未归还且没有仍可访问的派生块。该构造器形状及 buffer/arena 的 M1 关系见 [RFC 0002](RFC-0002-bootstrap.md)。

来源维护只处理当前由来源独占且符合对应条件的页。虚拟地址预留、已确认可写、已隔离及普通租约分别计量；页索引是定位工具，不是改变活租约的授权。VM 来源的 `ReclaimFree`（显式字节目标）、`PurgeStep`（有限步进）及修复的证据与失败语义见 [RFC 0005 §11](RFC-0005-advanced.md#11-allocx-vm虚拟地址commit-与回收)。

虚拟内存 reserve/commit/decommit 与普通 `ExtentSource` 分离；reserve 尚未 commit 的内存不可作为 `Allocate` 成功结果。平台适配直接使用经过审核的 FFI/syscall 绑定，不使用 `std` 或标准 allocator；未支持平台不能隐式 fallback 到标准堆。NUMA 策略通过实际后端能力实现；不支持时可返回错误或经显式 best-effort 策略报告退化。

### 8.2 Arena / Region

- 初始化：从 `ExtentSource` 取得并持有一个 extent 及 bump offset，metadata 不需堆；M1 的 caller-buffer 路径为 `BufferSource<'buf>`（见 [RFC 0002](RFC-0002-bootstrap.md)）。空缓冲区合法但不能满足非零 extent request。
- 分配：计算当前真实地址的对齐 padding 和末端，检查溢出及边界，成功才更新 offset；从原 buffer pointer 派生结果。
- resize / release：构造时显式传 `Bump` 保留原逻辑释放语义；`TailResize` 在最后一个候选块上尝试同偏移伸缩；`TailReclaim` 另在该块释放时撤销它及前置 padding。不承诺多级栈式回滚。完整规则与迁移见 [RFC 0006](RFC-0006-indexed-engines.md#arena尾策略和完整-resize)。
- reset：使用 `try_reset(&mut self)`，仅当活 byte block 计数为零时把 offset 归零；不调用未记录类型的析构函数。活集合借用由 Rust 拒绝，活块计数会拦截 `mem::forget` 遗留的 owner。非零计数时返回错误且状态不变，避免重叠发放仍活的块。
- 析构：无活块时先将 extent 归还 source，再销毁 source owner；仍有活块时不得调用要求无活派生块的 `release_extent`，而由 source owner 销毁结束分配域，其 backing resource 可按 source 契约回收或泄漏。
- Arena 以 `RefCell` 和 `Cell` 维护游标、活动帧和活块计数，默认 `!Sync`；不得将它直接视为跨线程共享 allocator。
- 可选 checkpoint 必须绑定独占 scope/代数与真实 owner；不提供可凭裸 offset 安全回滚的接口。
- 单段为 M1 语义；`Arena::<_, _, N>::try_chunked_in(source, order, policy)` 可以取得新 chunk。每个 chunk 的 metadata 使用内联/内存内记录，获取失败保持已分配对象有效。

### 8.3 Buddy

最小 block `2^m`，管理对齐的 `2^M` extent；请求 class 由 `max(size, align, minimum_block)` 的 checked next power of two 得到。空闲链表/位图 metadata 不依赖内部堆。取最小可用 order；较大块逐次二分，将另一半放回对应 order；释放使用相对于同一 extent 起点的 offset XOR block size 查找 buddy，且验证它属于相同 order 且空闲，才能合并。合并至根或无法继续。绝不能用地址 XOR 的整数结果直接制造可解引用指针；从保留的 extent base 派生。

复杂度与 order 数有关；初版不宣称硬实时。高对齐要求超过该 extent 时返回 `UnsupportedLayout`。初始化前预留完整 metadata，释放不分配。只归还完整空闲根。即使平台能对子区间 decommit，也不得对普通活租约打洞：空闲块本身仍承载链接。更细粒度的撤销必须有独立租约类型、所有权及重新激活证明和专用引擎。

### 8.4 Slab / Pool

固定 `slot_size` 与 `slot_align`，stride 为向上对齐后的大小。每个 slab 页包含固定 metadata + 对齐后的 slot 区；使用位图或 intrusive free list。空闲槽可用其自身字节记录链接，但必须满足最小布局；否则使用独立位图。分配先验证布局，再找可用槽；必要时从显式来源取得新 slab。释放恢复正确 slot 并更新状态，不能释放非所属指针。完全空闲 slab 可经 `trim` 返还来源。初版使用确定性的布局路由或 per-slab header；不得依赖未经证明的地址 mask 归属。

### 8.5 Size classes / Large objects / NUMA

大小分类同时考虑大小和对齐。典型尺寸可采用 16、32、64、128、256、512、1024、2048 字节，非规范性默认值；实际由工作负载与页大小决定。大对象直接进入 extent/buddy 分支；不以标准堆作为逃生路径。路由元数据固定、可复现；fallback 另循 owner tag 契约。

以更小的独立根限制稀疏存活造成的滞留时，超根尺寸或对齐的请求经另一已知域取得独立完整租约；不将相邻但独立的租约拼成单一对象。普通大对齐并不保证使用显式大页。

NUMA v1 仅定义显式 placement policy（local-at-fault、preferred node、bind、interleave）及 strict/best-effort 反馈；当前 Linux x86_64/aarch64 通过 `mbind` 支持五种 policy，Android 与 Windows 仅报告 Default 支持。Linux x86_64 的真实硬件 placement 与 first-touch 测量见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）；该单节点结果不包含远端访问。物理回收属于 source/engine，不由 Vec/B-tree 指令式管理。可选 DMA、物理连续、锁页能力采用不同类型而非普通字节分配成功的隐式含义。

## 9. Error and panic policy

### 9.1 Errors

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RangeError { InvalidBounds }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InsertErrorKind { OutOfBounds, Reserve(ReserveError) }

#[derive(Debug)]
pub struct PushError<T> { error: ReserveError, value: T }
impl<T> PushError<T> {
    pub const fn error(&self) -> ReserveError;
    pub fn into_value(self) -> T;
}

#[derive(Debug)]
pub struct InsertError<T> { error: InsertErrorKind, value: T }
impl<T> InsertError<T> {
    pub const fn error(&self) -> InsertErrorKind;
    pub fn into_value(self) -> T;
}
```

分配错误固定大小，不拥有字符串、不动态分配；可实现 `core::fmt::Display`、`core::error::Error`（泛型拥有型错误按合适的 bounds）。错误类型扩展策略明确标记 non-exhaustive，应用不得依赖 enum discriminant ABI。拥有型错误保留用户输入；调用者可以重试、丢弃或转移资源。

Core `AllocError` 是私有字段的固定大小、`Copy` 摘要结构体：`kind()` 表示最终类别，`flags()` 汇总出现过的类别，`first_cause()` 和 `final_cause()` 保留两端原因，`failure_count()` 饱和计数，`context_truncated()` 表示中间原因、省略历史或计数饱和。普通错误通过具名构造器产生单 cause；Backend cause 必须包含显式 `BackendDomain` 和 code。`later.with_prior(earlier)` 按时间顺序合并，不能削弱失败原子性或作为完整错误树使用。Backend domain 标识 code 命名空间，不保证 OS ABI 或跨版本稳定性。

### 9.2 Fallible-first semantics

| 操作类别 | 默认 API | 资源错误保证 |
| --- | --- | --- |
| 构造 | `new_in`, `try_with_capacity_in` | 空构造无分配，失败释放临时块 |
| 增长 | `try_push`, `try_insert`, `try_reserve` | 失败时原集合内容、长度、容量不变（单操作） |
| 查询 | `get`, `get_mut`, `first`, `last` | `Option`，无分配 |
| 删除 | `pop`, `try_remove(index)`, map `remove_entry` | 无分配；无效索引/缺失通过类型返回 |
| 批量扩展 | `try_extend` | 明确 partial progress，已提交前缀保留，失败项返还 |
| 格式化追加 | `String::try_write_fmt` | 保留完整 UTF-8 前缀与首个错误，报告本次字节数 |
| 区间与批次 | `Vec::try_splice`、`BinaryHeap::try_append_batch` | 错误保留两边内容；堆的调用方 scratch 可被改写 |
| 严格有序构造 | 两树 `try_from_sorted_slots_in` | 全部槽位未动，错误可取回分配器；成功才全部置空 |
| 有序拆分与合并 | 两树 `try_split_off_in`、`try_append` | 原树不变，分裂错误还可取回右侧分配器；与流式追加不同 |
| 共享值 | `try_new_cyclic_in`、`try_make_mut_in` | 区分申请失败与初始化或复制失败，见 RFC 0003 §12 |
| Clone | `try_clone`, `try_clone_in` | 拥有型容器在克隆所得或显式给定的句柄域构造；失败清理目标，源不变 |
| 释放 | `Drop`, `clear` | 无额外分配；用户析构 unwind 见安全章节 |

`Vec::try_from_iter_in` 与 `String::try_from_iter_in` 也以 fallible 方式构造。失败时 Vec 错误保留 allocator、已提交前缀、可选失败项和未消费 iterator；String 错误保留合法 UTF-8 前缀、可选失败字符和未消费 iterator。初始预留失败时未调用 `next`，只有消费了一项后失败才返回 `Some`。`VecDeque`、`LinkedList`、`BinaryHeap`、两树及哈希 Map/Set 按单项原语逐项提交，失败项必有值。向已有容器 `try_extend(&mut it)` 时不整批预留；首个 `None` 结束，首个失败以 `PushError` 返还未提交项，`it` 停在它之后。重复键引发的成功替换也是提交，不要求长度增加。Serde seed 是边界例外：其 visitor 按 serde 错误模型报告分配失败，核心构造错误仍可恢复所有部分。

强失败保证指正常 `Err`，不要求回滚 allocator 的峰值计数、已获取后又释放的缓存、arena bump 消耗或用户比较函数的副作用。对采用不可即时回收 arena 的 allocator，失败虽不泄漏逻辑活块，却可能永久消耗本 region 的部分物理空间，直至 reset；此行为必须文档化。

### 9.3 Panic feature

默认不实现 `Index`/`IndexMut`、有分配的标准 `Clone`、`FromIterator`、`Extend`、`push`、`insert`（会失败的版本）等会隐藏资源失败的接口。`Vec` 的 `Deref<Target = [T]>` 仍让 Rust slice 索引语法可用，越界按 slice 语义 panic；`Deref` 本身不 panic。需要严格限制此语法的应用可在自己的 crate 配置 `clippy::indexing_slicing = "deny"`。仅 `#[cfg(feature = "panic-api")]` 的扩展模块/impl 可添加资源错误会 panic 的便利 API；不得改变 fallible API 原语或底层契约。不引入全局 allocator；经典树和 B+ 树可在显式选定的 `A: Default` 下使用 `Default`，并按 RFC 0003 §6.3.1、§6.5 在 `panic-api` 下提供标准收集入口。

`panic-api` 下，Vec、String（字符）、双端序列、堆、两树及哈希 Map/Set 以相同可失败原语实现标准收集。只有 `FromIterator` 要求调用者所选的 `A: Default`（哈希另需 `S: Default`），`Extend` 不要求默认值。追加在资源错误时可保留成功前缀。完整矩阵与哈希构造限制分别见 RFC 0003 §4.4、RFC 0007。

标准 `Clone` 只在类型所属 crate 中显式实现。共享句柄的 `panic-api` 适配器调用同一 `TryClone` 原语，溢出时 panic。深拷贝容器即使开启该 feature 仍不实现标准 `Clone`；要主动接受 panic 策略可用门面的 `PanicClone::new(value)`。反向适配 `ViaClone::new(value)` 的错误是 `Infallible`，并不拦截用户 `Clone` 的 panic。

```rust
#[cfg(feature = "panic-api")]
impl<T, A: Release> Vec<T, A> {
    pub fn push(&mut self, value: T) {
        if let Err(_err) = self.try_push(value) {
            panic!("allocx: Vec::push failed");
        }
    }
}
```

错误处理不得需要 `T: Debug` 才能 panic。feature 仅为显式 opt-in；Cargo feature 是加性的，其他依赖启用后同一 package 实例可能公开这些 API，`default-features = false` 不足以保证整个图中关闭。高保证应用须审计 resolved feature graph 并运行编译失败用例。

生产默认路径不显式调用 `panic!`、`unwrap`、`expect`、`assert!`（含 debug assert），不使用可能因调用者正常输入而 panic 的标准索引或溢出运算；内部验证使用 checked API、证明安全的索引或仅测试开启的验证器。Rust 无法从类型系统排除任意 panic；用户 `Ord`/`Clone`/`Drop` 及非符合契约的 unsafe backend 不属于此承诺。`panic-api` 不选择应用的 panic handler、unwind 策略或 OOM handler。

## 10. Independent Vec

### 10.1 Public representation and API

```rust
pub struct Vec<T, A: Release> {
    buffer: RawBuffer<T, A>,
    len: usize,
}
```

字段私有，布局不保证 `repr(C)`。`allocx-core::RawBuffer<T, A>` 承载 backing block 与 allocator owner；它不跟踪 Vec 的 `len`，也不析构 `T`。`A` 按值持有，若为 `&A0` 则借用具体 allocator；没有默认类型参数 `Global`。RawBuffer 不由 facade 导出，具体安全边界见 [RFC 0002](RFC-0002-bootstrap.md)。

```rust
// 拟议接口签名，省略方法体。
impl<T, A: Release> Vec<T, A> {
    pub fn new_in(alloc: A) -> Self;
    pub fn try_with_capacity_in(cap: usize, alloc: A) -> Result<Self, ReserveError>;
    pub fn try_from_iter_in<I>(iter: I, alloc: A)
        -> Result<Self, TryFromIterError<T, A, I::IntoIter>>
        where I: IntoIterator<Item = T>;
    pub fn len(&self) -> usize;
    pub fn capacity(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn allocator(&self) -> &A;
    pub fn as_slice(&self) -> &[T];
    pub fn as_mut_slice(&mut self) -> &mut [T];
    pub fn get(&self, index: usize) -> Option<&T>;
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T>;
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError>;
    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), ReserveError>;
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>>;
    pub fn pop(&mut self) -> Option<T>;
    pub fn try_insert(&mut self, index: usize, value: T) -> Result<(), InsertError<T>>;
    pub fn try_remove(&mut self, index: usize) -> Option<T>;
    pub fn try_swap_remove(&mut self, index: usize) -> Option<T>;
    pub fn truncate(&mut self, len: usize);
    pub fn clear(&mut self);
    pub fn try_shrink_to_fit(&mut self) -> Result<(), ReserveError>;
    pub fn try_extend<I: Iterator<Item = T>>(
        &mut self, input: &mut I,
    ) -> Result<(), PushError<T>>;
    pub fn try_clone(&self) -> Result<Self, ReserveError>
        where T: Clone, A: Clone;
    pub fn try_clone_in<B: Release>(&self, alloc: B)
        -> Result<Vec<T, B>, ReserveError> where T: Clone;
}
```

`try_with_capacity_in` 失败时 allocator 参数被消费并正常析构；需要保留 owner 的调用方可传 `&A`。拥有输入元素的错误则始终返还未提交元素。`try_extend` 在失败时返回已从 iterator 取出而未插入的元素，iterator 仍由调用者持有，后续未消费元素可继续使用。`try_from_iter_in` 先按 `size_hint().0` reserve；初始失败时返回空 Vec 与完整 iterator，迭代中失败时返回已提交前缀、失败项和剩余 iterator。具名 `TryFromIterParts` DTO 与 accessor 暴露恢复内容，不以三元以上 tuple 表达。

### 10.2 Representation invariants

- 非 ZST：`len <= cap`；`cap > 0` 时指针指向 allocator 的活块，精确布局为 `Layout::array::<T>(cap)`。
- `cap == 0` 或 ZST：不请求/释放零大小内存，使用 `NonNull::<T>::dangling()`；非 ZST 空指针仅用于零长度 slice 等允许情形。
- ZST：逻辑 `cap = usize::MAX`；`len + additional` 仍需 checked；每个逻辑元素单独拥有、转移和析构，不能因为没有字节就忽略 `Drop`。
- `[0, len)` 已初始化并由 Vec 拥有；`[len, cap)` 不假定初始化；对外 slice 仅覆盖已初始化前缀。
- `Layout` 的边界确保非 ZST 活块最多 `isize::MAX` 字节；保留准确容量，不把 backend 的实际额外空间当成可访问空间。

### 10.3 Growth algorithm

```text
try_reserve(additional):
    required = checked_add(len, additional) or CapacityOverflow
    if required <= cap: return Ok
    max_cap = isize::MAX / size_of(T)  # non-ZST only
    if required > max_cap: return CapacityOverflow
    candidate = max(required, min(max_cap, max(min_capacity, cap.saturating_mul(2))))
    validate array layout(candidate)
    if cap == 0: allocate the first block
    else: call Release::try_resize with range (0, 0, len * size_of(T))
    on Err: keep the old block, request, capacity and all values unchanged
    on Ok: publish the returned pointer, new capacity and exact new request
    return Ok
```

The default `Release::try_resize` path allocates a disjoint block, copies the mapped bytes, then
releases the old request. An override may resize more efficiently while preserving the same range
mapping and failure guarantees. `Vec` does not require an additional allocator bound.

`min_capacity` 默认 4，可根据 `size_of<T>()` 降至 1；实际候选还必须限制在 `max_cap`。`try_reserve_exact` 使用 `required`，不保证 backend 只保留请求字节。若几何增长导致 OOM，可由调用者用 exact 重试；v1 不隐式进行第二次尝试。

`try_push`: reserve 1；失败返还 T；成功后 `ptr::write`，最后增加 len。`try_insert`: 先验证 `index <= len`，再 reserve；用 `ptr::copy` 处理重叠右移，写入输入后提交 len。`try_remove`: 验证索引；`ptr::read` 取出值，左移剩余元素，减少 len；不析构移出的旧副本。`try_swap_remove`: 用末元素补位；索引等于末尾时不重复读取。ZST 单独走逻辑计数和所有权转移分支。

`try_shrink_to_fit`: ZST 是 no-op，逻辑容量保持 `usize::MAX`。非 ZST 的目标为 len，若为 0 释放旧块并置为空；否则经同一 `RawBuffer` 入口以 initialized-prefix range 调用 `Release::try_resize`；失败保持容量与内容不变。普通 `pop`/remove 不自动缩容，避免隐式分配与抖动。

### 10.4 Drop, iteration and extensions

`truncate` 从尾部逐个减少 len 后再 `drop_in_place`，避免 unwind 时重复 drop；已执行的析构不可回滚。Vec 析构在调用每个用户析构前先更新已初始化长度，并持有独立 raw-buffer guard。若元素析构 panic，未处理元素可泄漏，guard 只释放 backing block，不在 unwind 期间再次调用用户析构；不承诺所有元素析构都完成。任何路径都不得 double-drop 或产生 UB。

借用迭代使用已初始化 slice 的迭代器；拥有迭代器 `IntoIter<T,A>` 转移原始 allocator、ptr/cap、前后游标，`next` 和 `next_back` 在返回元素前更新游标，Drop 清理未消费元素并 release。若某元素析构 panic，未消费元素可泄漏，raw-buffer guard 只释放 backing block，不在 unwind 期间调用其他元素析构。ZST 使用整数计数而非地址差。`IntoIterator`（不分配）默认可用；`Deref<Target=[T]>` / `DerefMut` 只暴露已初始化 slice，不改变 Vec 长度或初始化前缀，因而可直接调用 slice 方法。通过 Vec 解引用使用索引仍可能越界 panic；应用可选择本地 `indexing_slicing` lint。Vec 不单独实现 `Index`/`IndexMut`。`try_clone_in` 预留目标空间并逐个 clone/提交；`try_clone` 仅在 `A: Clone` 时先克隆 allocator handle 再委托给 `try_clone_in`。`Clone` 用户代码可能 unwind，目标 guard 负责清理。

初版不提供 drain/splice、raw-parts ownership transfer 或隐式 `FromIterator`；需后续专门安全设计。所有容量增长和 shrink 都通过 `Release::try_resize`，不提供额外的 resize-only reserve API，也不使用 specialization。

**后续扩展（RFC 0002 §9）**：`try_drain(s..e)` 校验后先把幸存元素压到前缀，迭代器只管理已移出段；即使忘记迭代器也不丢失幸存后缀。只在 `panic-api` 开放 `drain`。`try_splice(s..e, &mut exchange)` 立即交换已拥有的值，只为变长一侧预留，不转交底层 block；错误不消费任何一侧。`try_reserve_with` 的 `Default`、`Exact`、`ThreeHalves` 仅影响本次容量选择，不改变默认增长路径或失败不重试的约束。

## 11. Independent B-tree

### 11.1 Choice of data structure

`allocx-btree` 的实现采用经典内存 B-tree：键和值同时存在于内部节点与叶节点；不以 Vec、标准 BTreeMap、第三方 tree 或 FFI 数据结构实现其算法。`BTreeSet<K,A>` 可复用同一 crate 的 `BTreeMap<K,(),A>`，无独立 heap。独立 crate `allocx-bplus` 提供另一组 opt-in 的生产类型，具体布局、API 和安全契约见 §11.11 与 RFC 0003 §6.5。它不替换 `allocx-btree`，也不改变 `allocx::btree` facade。任何默认入口迁移仍须单独完成性能、安全和兼容评审。

生产 v1 固定最小度 `t = 8`，非根节点含 7–15 个键，内部节点含 8–16 个子节点，最大扇出 16。固定度避免 MSRV 对泛型常量算术的限制；公共 API 不暴露 fanout 选项。benchmark-only 原型 MAY 并列测量经典 B-tree 的 `t = 4/6/8/12`，但其结果不代表支持可配置 fanout，也不自动改变生产默认值。不存在持久化页格式或公开节点 ABI。

### 11.2 Node layout

```rust
const MIN_KEYS: usize = 7;
const MAX_KEYS: usize = 15;
const MAX_CHILDREN: usize = 16;

#[repr(C, align(2))]
struct NodeHeader {
    len: u8,
}
#[repr(C)]
struct Leaf<K, V> {
    header: NodeHeader,
    keys: [MaybeUninit<K>; MAX_KEYS],
    vals: [MaybeUninit<V>; MAX_KEYS],
}
#[repr(C)]
struct Internal<K, V> {
    header: NodeHeader,
    keys: [MaybeUninit<K>; MAX_KEYS],
    vals: [MaybeUninit<V>; MAX_KEYS],
    children: [MaybeUninit<NodePtr<K, V>>; MAX_CHILDREN],
}
struct NodePtr<K, V> {
    tagged_pointer: NonNull<()>,
    marker: PhantomData<(K, V)>,
}
pub struct BTreeMap<K, V, A: Release> {
    root: Option<NodePtr<K, V>>,
    len: usize,
    height: usize, // edge count: leaf root has height 0; empty has 0
    alloc: A,
    _owns: PhantomData<(K, V)>,
}
```

`NodePtr` 为内部非拥有型句柄，唯一拥有关系由 root/child slot 和 guard 维护。它可显式实现 Copy/Clone（不要求 K/V: Copy）；不得以指针可复制为由重复释放。两类节点以同一 `NodeHeader` 为首字段，并至少 2 字节对齐；`NodePtr` 用地址最低位标记节点类型，标记与清除必须保留 pointer provenance。释放时清除标记，并按 `K`、`V` 与节点类型重建完全匹配的 `AllocRequest`。叶与内部节点分别使用 `Layout::new::<Leaf<K,V>>()` 和 `Layout::new::<Internal<K,V>>()`，布局包含真实 padding。节点无父指针、无 per-node allocator clone、无多态 Box。节点创建必须先写入 `header.len = 0` 及合法的未初始化数组表示；不能把未初始化完整结构读取为值。节点可能较大，禁止在栈上构造整个 K/V 数组或临时满节点；按字段原地初始化。`Layout` 在泛型类型实际可构建的前提下有效，平台无法满足时返回分配失败。

### 11.3 Structural invariants

令 `m = node.len`。

1. 所有公开操作边界，`0 <= m <= 15`；非空根 `1 <= m <= 15`，非根 `7 <= m <= 15`。
2. 键和值恰好 `[0,m)` 初始化；内部节点恰好 `[0,m+1)` child slots 初始化；叶无 children。
3. 节点键在一致 `Ord` 下严格递增。对内部节点第 i 个键，`child[i]` 的键全部小于它，`child[i+1]` 的键全部大于它；完整区间由相邻分隔键共同约束。
4. 所有叶具有相同深度；root 为 None 当且仅当 len=0；非空内部根至少有两个子节点。
5. 根及子节点可达图无环、无共享拥有节点；每个分配节点恰好归一条拥有边。所有节点通过 map 的同一分配域释放。
6. 全树键数之和为 `map.len`；height 与结构一致。仅在短暂的 commit 中允许非根 6 键或内部根 0 键，必须在返回前修复。
7. 内存安全不依赖 `Ord` 正确性：比较器错误可导致错误查询、顺序错误，但不能导致越界、重复释放、死循环或 UB。所有实际节点索引以 `m` 为硬边界。

高度上界：非空树高度 h 时，最少键数为 `2*t^h - 1`。因此最大边高为 `(usize::BITS - 1) / 3`（64 位平台为 21），搜索/删除路径容量为最大边高，游标与析构栈容量为最大边高加一。栈槽用 `MaybeUninit` 和有效长度，避免初始化整组空槽；所有读写都受长度约束。无 `Ord` 的遍历、析构只依赖结构不变量。

### 11.4 Public API and ownership semantics

```rust
pub enum InsertOutcome<K, V> {
    Inserted,
    Replaced { unused_key: K, old_value: V },
}
#[derive(Debug)]
pub struct TreeInsertError<K, V> {
    error: ReserveError,
    key: K,
    value: V,
}
impl<K, V> TreeInsertError<K, V> {
    pub const fn error(&self) -> ReserveError;
    pub fn into_inputs(self) -> (K, V);
}

// 拟议签名，省略实现。
impl<K, V, A: Release> BTreeMap<K, V, A> {
    pub fn new_in(alloc: A) -> Self;
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn allocator(&self) -> &A;
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
        where K: core::borrow::Borrow<Q>;
    pub fn get_key_value<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
        where K: core::borrow::Borrow<Q>;
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
        where K: core::borrow::Borrow<Q>;
    pub fn try_insert(&mut self, key: K, value: V)
        -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>> where K: Ord;
    pub fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
        where K: core::borrow::Borrow<Q>;
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
        where K: core::borrow::Borrow<Q>;
    pub fn pop_first(&mut self) -> Option<(K, V)>;
    pub fn pop_last(&mut self) -> Option<(K, V)>;
    pub fn first_key_value(&self) -> Option<(&K, &V)>;
    pub fn last_key_value(&self) -> Option<(&K, &V)>;
    pub fn iter(&self) -> Iter<'_, K, V>;
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V>;
    pub fn try_range<Q: Ord + ?Sized, R: core::ops::RangeBounds<Q>>(
        &self, bounds: R,
    ) -> Result<Range<'_, K, V>, RangeError> where K: core::borrow::Borrow<Q>;
    pub fn clear(&mut self);
}
```

重复键保留树内原 key，只替换 value；返还未使用的新 key 与旧 value，避免在 commit 中执行用户析构。`remove_entry` 返还完整键值；`remove` 在结构完全修复后析构 key 并返回 value，用户 key 析构可 panic，但树仍有效。`get_mut` 不提供 key 的可变引用。`Borrow<Q>` 的排序应与 K 一致；违反为逻辑错误。`BTreeSet::try_insert` 返回 inserted 或原未使用 key（或使用同等拥有型 outcome）。

### 11.5 Search

节点内查找使用二分精确搜索：每次比较中点键，命中时立即返回；未命中时收敛到 lower-bound 插入位置。含 `m` 个键的节点最多调用 `ceil(log2(m + 1))` 次比较；固定 15 键上限时每节点最多 4 次。实现每次搜索只读取一次键区首地址，避免每次比较都重新分派叶/内部节点标签。benchmark-only 原型可在短线性扫描、二分和混合搜索之间比较；只有覆盖不同插入顺序、命中/未命中及廉价/昂贵 `Ord` 的目标测量才能改变生产策略。

```text
search(root, q):
    path = empty fixed stack
    node = root
    while node exists:
        result = binary_search(node.keys[0..len], q)
        if result is Found(i): return Found(node, i, path)
        i = result.lower_bound
        if node is Leaf: return Vacant(node, i, path)
        path.push(node, i)   # child edge chosen
        node = child[i]
    return Empty
```

查询入口 `get`、`get_key_value`、`get_mut` 使用同一精确搜索，但不记录祖先路径；仅插入与删除构造固定路径栈。未命中时返回 lower-bound，因此 `i == len` 是合法的最右边 child。范围游标仍使用 lower-bound/upper-bound 搜索。搜索不写树、不分配；用户比较 panic 时结构不变。`first`/`last` 直接沿左右边下降，不需要比较。

### 11.6 Insertion: plan → reserve → commit

选择 bottom-up split，不使用先修改再请求新节点的常规 top-down 插入方式。单次 `try_insert` 的正常 `Err` 必须保留原树的所有节点结构、根、len、height 和输入 K/V；重复键不分配、不受新键计数溢出影响。

#### Phase A — plan

- 搜索目标。若 Found：`mem::replace` value，返回 `Replaced`；无需新节点。
- 检查 `len.checked_add(1)`，失败返还 K/V。
- 若空树：计划一片 leaf。
- 若非空且目标叶未满，直接在该叶插入并提交新长度；不复制路径、不规划分裂、不初始化预留池。
- 若目标叶已满，记录 leaf 插入索引及路径。从 leaf 向根数连续满节点（15 键）。每个满节点需要一个同类型右 sibling；首个非满祖先可以吸收提升键并停止 split；若满链一直到 root，需要额外一个新 internal root。
- 固定数组记录每个要申请的节点类型和层次；不分配规划 metadata。用 `SearchPath` 的只读反向索引由叶向根规划，不复制路径；提交时再消费原路径。任何用户比较发生在本阶段。

#### Phase B — reserve

按规划精确申请所需节点（leaf / internal）。每个未链接节点由 byte guard 持有。任一申请失败，逆序释放全部已预留空节点，返还原始 K/V；不修改树。arena 可能无法立即复用这些逻辑释放的字节，见 §9。节点初始化仅包含 header 和未初始化 slots，不执行 K/V 用户代码。

#### Phase C — commit

```text
if empty:
    initialize reserved leaf with input pair
    publish root and len=1, height=0
else:
    pending = (input_key, input_value, right_child=None)
    node = target_leaf; i = insertion_index
    loop:
        if node.len < 15:
            insert_at(node, i, pending)
            break
        (median_pair, new_right) = split_insert(node, i, pending, reserved_sibling)
        if path has parent frame:
            (node, i) = pop(path)
            pending = (median_pair, right_child=new_right)
        else:
            initialize reserved internal root with median_pair
            root.children[0] = old_root; root.children[1] = new_right
            publish root; height += 1
            break
    len = checked value computed in Phase A
```

`insert_at` 移动 `[i,m)` key/value slots 至 `[i+1,m+1)`，再写入 pending。在 internal 时移动原 child `[i+1,m+1)` 至 `[i+2,m+2)`，写 pending.right_child 到 `i+1`；左 child `i` 已是分裂后的原节点。所有写入均完成后发布新 len；使用重叠安全 `ptr::copy`，被移出的旧位置只视为未初始化，不 drop。

**split_insert 的精确算法**：把满节点现有 15 对及 pending 虚拟合并为有序 16 对 `S[0..16)`；internal 同时形成 17 个子节点 `C[0..17)`。定义映射 `S[j] = old[j]` (j<i), `pending` (j=i), `old[j-1]` (j>i)。`C[j] = old_child[j]` (j<=i), `pending.right` (j=i+1), `old_child[j-1]` (j>i+1)。选择 `S[7]` 为提升键值；原节点保留 `S[0..7)` 共 7 对，右 sibling 获取 `S[8..16)` 共 8 对。internal 原节点保留 `C[0..8)`，右 sibling 获取 `C[8..17)`。

实现顺序：先按映射从旧节点/pending move 右半到预留 sibling，再 move median 到局部 `MaybeUninit`/pending slot，最后将左半就地整理（如 pending 位于左半，使用重叠安全右移，避免读已搬走的 slot）。具体按 i 与 7 的关系：

| 插入位置 | median 来源 | 左节点动作 | 右节点来源 |
| --- | --- | --- | --- |
| `i < 7` | old[6] | old[0..6) 插入 pending | old[7..15) |
| `i == 7` | pending | 保留 old[0..7) | old[7..15) |
| `i > 7` | old[7] | 保留 old[0..7) | old[8..15) 中按映射插入 pending |

子节点按 C 映射采用同样先右后左搬移；具体左区间移位仅访问仍初始化的 child slots。无需真实 16-key 数组，避免大 K/V 的整节点栈拷贝。实现必须对每个逻辑 slot 建立唯一 move 责任，复制字节不等于重复所有权。所有 commit 步骤只执行预验证的指针移动、写入、计数和 guard ownership transfer，不再分配、不调用比较器/析构/用户回调。每个已连接 sibling 对应 guard 解除 armed 状态；根最后发布。即使输入排序违反 Ord，结构搬移仍必须内存安全。

```text
示例（t=8，虚拟合并后）
  [ S0 S1 S2 S3 S4 S5 S6 | S7 | S8 S9 S10 S11 S12 S13 S14 S15 ]
            left(7)       ↑median             right(8)
                        parent insert
```

分裂预留数为满链长度，加上可能的 root；最坏 `O(h)` 个节点，非满叶插入 0 次分配，空树 1 次。比较 `O(t*h)`，搬移 `O(t*h)`；t=8 固定时为 `O(log n)`。

### 11.7 Deletion: search → extract → repair

采用 bottom-up underflow repair，删除不申请任何内存。所有比较在修改前完成；内部键删除用前驱替换并沿该路径修复，不再比较。`remove_entry` 缺失时不修改树。

```text
remove_entry(q):
    found = search(q); if absent: return None
    (node, i, path) = found
    if node is Internal:
        append (node, i) to path
        pred = child[i]
        while pred is Internal:
            append (pred, pred.len) to path
            pred = pred.child[pred.len]
        old_pair = move out node[i]
        replacement = move out last pair of pred; pred.len -= 1
        write replacement into original node[i]
        node = pred
    else:
        old_pair = move out node[i]
        shift remaining pairs left; node.len -= 1
    len -= 1
    repair_underflow(node, path)
    return Some(old_pair)
```

`pop_first` / `pop_last` 先定位最左/最右 leaf，再复用 leaf extraction 与 repair，不调用 `Ord`。所有删除路径仅执行内部移动及无失败 release。算法必须保证内部节点前驱的搜索路径包含原 internal 的第 i 条 child edge，并且固定栈不会溢出。

**Underflow repair**：非根节点从 7 降到 6 时处理；兄弟必定至少 7 键。优先左借、再右借，否则合并。parent 与 sibling 同层类型由结构决定。以下 `m` 指当前 underflow 节点的键数，`l/r` 为 sibling 键数。

```text
repair_underflow(node, path):
    loop:
        if node is root:
            if node.len == 0: collapse_root()
            return
        if node.len >= 7: return
        (parent, i) = path.pop()
        if i > 0 and parent.child[i-1].len > 7:
            rotate_from_left(parent, i); return
        if i < parent.len and parent.child[i+1].len > 7:
            rotate_from_right(parent, i); return
        if i > 0:
            merge_at(parent, i-1)  # left absorbs node
        else:
            merge_at(parent, i)    # node absorbs right
        node = parent
```

**从左兄弟借位**（parent 分隔键 `i-1`）：

1. 右移 current 的 m 对键值一个位置；把 parent[i-1] 移入 current[0]。
2. 移动 left[l-1] 到 parent[i-1]。
3. 若为 internal，右移 current 的 m+1 个 child；将 left.child[l] 移入 current.child[0]。
4. left.len = l-1；current.len = m+1。parent.len 不变。

**从右兄弟借位**（parent 分隔键 `i`）：

1. 把 parent[i] 移入 current[m]，移动 right[0] 到 parent[i]。
2. 右兄弟剩余键值左移；若 internal，把 right.child[0] 移到 current.child[m+1]，right 剩余 child 左移。
3. right.len = r-1；current.len = m+1。parent.len 不变。

**merge_at(parent, j)**：left=child[j]，right=child[j+1]，合并只在一方 underflow 且另一方最小占用时发生，`6 + 1 + 7 = 14 <= 15`。

1. 把 parent[j] 移到 left[l]。
2. right 的 r 对键值移动至 left[l+1..l+1+r)；internal 时 right 的 r+1 个 child 依次移动至 left[l+1..l+r+2)。left 原有 l+1 个 child 保留。
3. left.len = l+1+r；right 的所有 slot 均已移走。不得按 normal populated node drop right；仅按 exact layout release。
4. parent 键值 `[j+1,p)` 左移，child `[j+2,p+1)` 左移；parent.len=p-1。parent.child[j] 仍持有 left；先解除 right 的 owning edge，再 release right。
5. parent 若 underflow，继续向上；若根 0 键，按 root collapse 处理。

借位修复当前节点，不改变 parent 占用，立即终止。合并减少 parent 一个键，可能传播至 root；传播在到达根或节点重新达到最小占用时停止。根节点只在实际传播到空根时收缩，普通删除不再额外探测 root-collapse 条件。释放节点数至多 O(h)。删除不自动重新分配缩小其他节点，保证不会因内存耗尽而失败。

### 11.8 Iteration and ranges

经典 B-tree 采用 in-order：`child[0], kv[0], child[1], kv[1], ..., kv[m-1], child[m]`；leaf 只遍历 kv。迭代器使用固定深度游标，不依赖 parent pointer。

- 前向游标：初始化时沿 child[0] 下降，栈 frame 保存当前 internal 下一待访问 key 索引（初始 0）；leaf frame 保存下一 key。leaf 未耗尽则返回当前 kv 并递增；耗尽则弹栈。internal frame 返回当前 kv[i]，更新其索引至 i+1 并在下一次访问前下降 child[i+1] 的左边路径；当 i==m 且最后子树完成则弹栈。
- 后向游标镜像：沿 child[m] 下降，按右子树、kv、左子树访问。
- `Iter` 使用前游标、惰性构造的后游标和 `remaining=len`；每次产出减一，0 时立即终止，混用 `next` / `next_back` 不重复元素。游标在叶节点缓存当前节点与索引，减少叶内连续访问时的栈状态读写。支持 `ExactSizeIterator`、`FusedIterator` 和 `DoubleEndedIterator`；均无分配。后游标仍在线性内联存储中，因此惰性构造节省初始化写入，不缩小迭代器结构。
- `IterMut` 采用相同索引策略，但只返回 `(&K, &mut V)`；构造时独占整个 map。内部只能从 raw node pointers 派生当前未访问 slot 的引用，不能在已发出 `&mut V` 仍活时创建覆盖整个 node 或 value array 的 `&mut` / `&`。交错双向迭代以 remaining 保证 slot 唯一。ZST 依据逻辑 slot 唯一性处理。
- `try_range`: 校验下界不大于上界且非同值双排除（否则 `InvalidBounds`）；允许相等的一边排除并返回空范围。搜索两个边界形成前后游标，Included/Excluded 决定 lower_bound/upper_bound。使用相同节点地址 + slot 索引判断前后游标会合：先保存实际首尾候选，利用借用键比较判定初始顺序（若无候选则空），每次返回前若首尾为同 slot 则标记完成，否则只推进对应端；commit/推进过程不再调用比较器。比较器不一致时仍须防止无限循环（可用全树 len 作为步数上限），不可对 mutable range 复用未经证明的边界逻辑。
- 只读 `Range` 支持双向但不保证 `ExactSizeIterator`（未维护 subtree count）；`try_range_mut` 与 Entry 的可变借用边界见 RFC 0003 §6.3.1。

初始化普通迭代 `O(h)`，单步最坏 `O(h)`、完整遍历 `O(n)`；range 定位 `O(log t*h)`，正常遍历 k 项 `O(k+h)`；栈空间按最大边高固定，不使用 Vec。节点游标的实现需区分“待下降”和“待返回 key”状态，避免重复访问内部键。

### 11.9 Destruction, bulk operations and set

严格有序批建、跨域拆分和有序合并共用本 crate 的稠密构造器。非空 n 项需要 `L = n / 16 + 1` 个叶，内部条目恰为 `L−1`（所有父节点的孩子数减一之和），余下的 `n−(L−1)` 项均分到叶。每层 c 个孩子均分给 `ceil(c/16)` 个父节点，余数优先放在靠左的组中。16 项得到 8、根 1、7；17 个孩子分成 9/8，不留非法的稀疏尾节点。

先以高度受限的 DFS 预留完整输出形状，空壳内部节点的 header 只描述已挂接的孩子。失败用仅沿 owning edge 释放的路径回收，禁止读出尚未初始化的键值。成功后按中序填充每个孩子和真实的内部键值。拆分与合并使用只沿原结构前进的消费游标，不调用逐次平衡的 `pop_first`。移动的是值，旧壳由原分配域精确释放；不根据 `A: Clone`、地址相等或 allocator 类型推断同域。所有权与 panic 边界见 RFC 0003 §6.3.1。

清空：先 detach root，并把 map 设为空（len=0, height=0），将旧根交给专有 `TreeDropGuard`。Guard 使用固定深度 DFS 后序遍历；每个 frame 维护剩余 child 和 key/value slot 的独立消费计数，拆除拥有边或标记对应 slot 已取出后，才执行析构。正常路径 O(n)，不调用 Ord；每个 typed slot 在调用其析构前先标记为已消费。若 K 或 V 的析构 panic，不能在 unwind 期间再调用其他用户析构；未处理 payload 可泄漏，guard 可释放其 raw node blocks，也可选择泄漏这些 blocks，但绝不能再次释放或把已移动节点整块当成已初始化结构 drop。`clear` panic 时 map 已为空；不承诺所有元素析构都完成。

`BTreeSet` 复用 map 的所有 split/rotate/merge；Set 不额外申请 value storage（ZST），仍保留键的所有权。Set API 与失败保证由 RFC 0003 细化；可恢复收集使用 `TryFromIterIn`，向现有树追加是独立的操作。`try_clone_in` 按源树形状递归复制节点与已初始化键值，复杂度 O(n)，不调用 `Ord`；部分节点 guard 分别记录初始化键值对数和已连接子节点数，保证分配失败或 `Clone` unwind 时只清理已构造对象，源不变。Entry、可变范围和持有型 iterator 见 RFC 0003 §6.3.1；有序批建、拆分及合并与逐项收集是独立的契约；不能用标准 B-tree 实现代替。

### 11.10 Complexity and failure bounds

| 操作 | 时间（固定 t） | 临时空间 | 新节点分配 |
| --- | --- | --- | --- |
| get / get_mut | O(log n) | O(1) | 0 |
| try_insert（替换） | O(log n) | O(h) | 0 |
| try_insert（未分裂） | O(log n) | O(h) 搜索路径 | 0 |
| try_insert（分裂） | O(log n) | 固定 O(MAX_HEIGHT) | 0..h+2（空树 1） |
| remove / pop | O(log n) | 固定 O(MAX_HEIGHT) 路径栈 | 0 |
| iter / iter_mut（全部） | O(n) | 双固定 O(MAX_HEIGHT) 游标栈 | 0 |
| try_range + k 项 | O(log n+k) | 双固定 O(MAX_HEIGHT) 游标栈 | 0 |
| clear / drop | O(n) | 固定 DFS 栈 | 0 |
| try_from_sorted_slots_in | O(n) | O(h) 栈，调用方另持 n 个 Option 槽 | 一棵目标树 |
| try_split_off_in / try_split_off | O(n)，右侧为空时仅看最右端 | O(h) 栈；提交前旧树仍在 | 左右目标树，右侧为空时不申请 |
| try_append | O(n+m) | O(h) 栈、n+m 个决策字节、d 对冲突项 | n+m−d 项的新树，空源不申请 |

节点 allocation 可能受用户 K/V 的 size/alignment 影响。比较、元素移动及析构自身成本不包含在固定 t 渐近表示中。固定路径栈限制不表示 B-tree 是硬实时结构。初版不要求单次插入保持 allocator 自身计数、缓存占用或物理分配位置不变，仅保证树和输入的正常错误原子性。

### 11.11 Independent B+ tree crate

`allocx-bplus` 是由调用方显式选择的独立 crate，生产代码 `no_std`，只依赖 Core 的 `Release` allocation domain；默认关闭 facade 的 `bplus` feature 会避免引入该依赖。它不依赖 Rust `alloc`、`std`、全局 allocator 或 `allocx-btree`，也不改变 `allocx::btree` 的现有类型。公共 API 使用 `BPlusTreeMap` 和 `BPlusTreeSet` 名称，以免把布局与性能契约伪装成标准库或经典 B-tree 类型。

当前实现选择内部最大 child 数 `F = 63`：叶最多 64 个键值对，非根叶至少 32 个；内部节点最多 63 个 child、至少 32 个（根至少 2 个）。64 位平台的内部节点布局为 1024 字节；F=64 的同一布局为 1040 字节，会越过 1024 字节幂次规格。叶有 64 个存储槽且全部承载条目；满叶分裂先移动现有条目，再安放新条目，结果为 32/33。此前未插桩的 8192 项候选运行比较 F=16/32/64；F=64 在 77 项中分别有 71 项快于 F=16、68 项快于 F=32。本轮 F=63 85 项筛选中，B+ / std 中位数比率有 49 项下降、36 项上升，平均变化 +0.08%，状态为 43 项通过、40 项失败、2 项未决；该工作集小于 LLC，不构成完整大数据性能 gate。完整验收仍须按 [B+ tree crate plan](../plans/bplus-tree-crate.md) 执行。所有 map 键值只存于叶。内部节点保存右 child 子树最左叶首键的非拥有 `BoundaryRef`；比较使用 upper-bound 路由，等于边界时走右 child。首键地址改变时必须刷新对应引用。BoundaryRef 不拥有键或叶，也不延长它们的生命周期；owning child graph 是唯一树节点释放依据。叶通过不拥有的 prev/next 链接支持连续双端遍历。

生产叶由连续 key 数组、独立 payload 数组、槽号目录、空闲位图和非拥有双向叶链组成。值为 ZST 时按逻辑次数管理；旧 AoS 和不同 fanout 的筛选只是历史记录。节点布局与结构 profile 见 [B+ tree crate plan](../plans/bplus-tree-crate.md)。

B+ 沿用 §11.9–11.10 的事务和时间界，但所有 n 项均在叶：均分到 `ceil(n/64)` 个叶，再将每层 c 个孩子均分给 `ceil(c/63)` 个父节点。65 项为 33/32，64 个孩子为 32/32。稠密装入时按顺序初始化 payload 目录和空闲位图，满叶不作 64 位移 64。自底向上只使用**目标子树**最左叶形成分隔引用，并按顺序重建独立叶链，不能把旧引用带到新树。

叶和内部节点分别以 `Layout::new` 对应的精确 request 向 map 持有的同一 allocator handle 申请和释放；每个节点只有 root/child owning edge 或预留 guard 一个所有者。布局和容量算术使用 checked 操作，超限映射为 `ReserveError::CapacityOverflow`。`K`/`V` 的 ZST 仍按逻辑值次数移动与析构。搜索和范围定位使用固定高度路径；删除、范围和迭代不分配。内部 separator 的 BoundaryRef 直接引用右侧子树最左叶的首键；首键地址改变时刷新引用，比较成本须由 benchmark 报告。

插入采用 plan → reserve → commit：所有 `Ord` 调用先于结构修改；先精确预留叶/内部 siblings 及可能的新 root；任何申请失败都返还原始 key/value，并保持 root、height、len、边界引用和叶链不变。commit 不再分配、比较、析构或调用用户代码。64 项满叶分裂为 32/33；64 个 child 的 internal overflow 分裂为 32/32。删除在比较完成后从叶提取值，并通过借位、合并与根收缩修复；删除不申请节点。

`BPlusTreeSet` 复用 map 的 `()` value 路径。普通迭代器支持双端、精确长度和融合；范围迭代器支持双端及融合，但不承诺精确长度。`IterMut` 只暴露 `(&K, &mut V)`。范围构造保存叶/slot 端点和 rank，迭代期间不再调用 `Ord`；`nth`/`nth_back` 按叶跳跃并尊重范围另一端。节点头部和链接元数据以字段级原始指针读取，不得为访问元数据创建覆盖整个节点的共享引用，以免与独立可变 payload slot 别名。`try_clone_in` 保留源形状、不调用 `Ord`，在一次深度优先遍历中传播各子树首叶并重建目标 BoundaryRef，使克隆和边界重建为 O(N)；部分 clone 由 guard 清理。析构只沿 owning child graph 遍历；用户析构 panic 时不得再调用其它 payload 析构，可泄漏未处理 payload，但须释放尚可达的原始节点块且不得 double-drop 或 double-free。

Map 还提供 `keys`、`values`、`values_mut` 和 `try_range_mut`；可变范围保持 `(&K, &mut V)` 输出并以双端游标阻止重复访问。Map 与 Set 提供消费型双端 `IntoIterator`，逐项删除条目并在迭代器提前 drop 时由析构 guard 释放剩余树。只读迭代器与范围在 `K: Sync, V: Sync` 时为 `Send + Sync`；可变迭代器与范围在 `K: Send, V: Send` 时为 `Send`，在 `K: Sync, V: Sync` 时为 `Sync`。Range 在同叶或相邻端点叶内可精确报告剩余长度；跨越更多叶时报告两个端点区间长度之和作为下界。SetRange 转发 `size_hint`，并覆盖 `count` 与 `last`。

新增的集合 API 包括 Map `contains_key`/`try_entry`、无分配 `retain`/惰性 `extract_if`、集合 Debug/比较/Hash trait，以及 `A: Default` 下的 `Default`。Map 索引、`VacantEntry::insert`、`Entry::or_insert*` 和 Map/Set 的 `Extend`/`FromIterator` 仅在 `panic-api` feature 下提供；默认构建使用 fallible API。`Extend` 与 `try_extend` 均直接使用已有树的句柄。Vacant entry 缓存搜索路径，`VacantEntry::try_insert` 沿该路径预留必要 split 节点；fallible 批量构建错误保留部分集合、失败项和剩余迭代器。Set 还提供 union/intersection/difference/symmetric difference 与 subset/disjoint 检查。其输入恢复、回调 panic 和分配失败语义由 RFC 0003 §6.5 定义。

独立 crate 的功能与性能验收分开。公开 API 的失败、panic、所有权、ZST、超对齐、线程 bounds 与节点结构须按 RFC 0003 §6.5 验证。性能 workload 使用统一 tree runner 的 139 项矩阵（69 项 standard、70 项 layout）；每项分别判定配对 `allocx / std` 95% bootstrap 区间，只有完整 full/all 运行中 139 项上界均不高于 1.05 才通过性能 gate，同时必须公开空间成本。`allocx-btree` 与 `allocx-bplus` benchmark suite 分别只和 std 比较，不进行两种实现之间的配对比较。达到该 gate 前，crate 保持 opt-in，不能迁移 facade 默认入口或宣称性能验收通过。fanout、AoS/SoA、search 与分配策略测量按 [B+ tree crate plan](../plans/bplus-tree-crate.md) 记录；局部候选筛选结果不等同于完整 gate。

## 12. Other independent collections

M2 中自有 `BTreeMap`/`BTreeSet`、`Box`、`String`、`VecDeque`、`LinkedList`、`BinaryHeap`、`Cow`、`Rc`/`Arc` 和各自的 `Weak`，其 package 边界、API、失败保证、析构和线程契约统一由 [RFC 0003: Collections](RFC-0003-collections.md) 规定。RFC 0003 取代本节此前对 Box/String 的简略描述，并扩展原路线图中尚未详细化的 deque 和共享指针范围。

`HashMap`/`HashSet` 见 [RFC 0007](RFC-0007-hash-collections.md)，门面显式启用 `hash`；其 hash builder、seed 来源及安全随机策略不能隐式依赖系统随机源。每个集合独立决定最小 trait bounds；typed ownership 层不得将对象析构委托给不认识 T 的字节 allocator。

## 13. Concurrency, lifetime and typestate

### 13.1 Thread semantics

`Allocate::try_allocate(&self)` 并不意味着 `Sync`。单线程 backend 可用 `Cell`/`UnsafeCell`，跨线程共享必须有正确同步。`Release` 若 allocator handle 可以安全 Send，则必须允许该 handle 连同其活块移动后在新线程释放；若 `&A` 可安全跨线程使用，则对并发申请、释放的契约同样成立。线程绑定 backend 必须编码为 `!Send`/`!Sync`，例如稳定 Rust 的 `PhantomData<*mut ()>`，不能依赖仅在 release 时检查线程身份而 panic。

`Fallback` 通过 `Cell` 保存 route-local 固定诊断计数，因此即使两个 backend 都是 `Sync`，Fallback 仍为 `!Sync`；backend handles 可移动时它保持 `Send`。需要跨线程共享时，使用 `SpinLock<Fallback<...>>` 或其他经过审计的外层同步。直接读取 `diagnostics()` 和遍历 Inspect 也遵守同一线程/外层同步约束。`ByLayout` 不持有该计数状态。

集合包含 NonNull，故手工 unsafe impl 必须单独审计：

```rust
unsafe impl<T: Send, A: Release + Send> Send for Vec<T, A> {}
unsafe impl<T: Sync, A: Release + Sync> Sync for Vec<T, A> {}
unsafe impl<K: Send, V: Send, A: Release + Send> Send for BTreeMap<K,V,A> {}
unsafe impl<K: Sync, V: Sync, A: Release + Sync> Sync for BTreeMap<K,V,A> {}
```

这些 impl 依赖底层 trait 对 Send/Sync 情形的内存域契约；不是自动推论。迭代器和 raw guards 需各自证明 Send/Sync；未证明前不公开 unsafe impl。并发 allocator 不意味着集合本身支持无锁并发 mutation。

`allocx-sync` 只允许包装其内部状态能安全在线程间移动的 `A: Send`；锁保护状态访问，但已分配 payload 在锁外存活。backend 必须保证分配块无需持锁即可由独占 owner 正常使用。M3 提供的 `SpinLock` 只在目标具有所需原子能力时可用。M4 增加非自旋阻塞 `Mutex`，并分为两层：`allocx-lock` 提供目标相关的 LIFO `RawMutex`、显式 FIFO `FifoRawMutex` 与共享 park/wake 后端；`allocx-sync` 提供通用 `Mutex` / `FairMutex` 与 RAII guard，另由 `AllocMutex` / `FairAllocMutex` 转发 `Allocate + Release`。默认 `RawMutex` 保留 tagged-pointer waiter 栈与 barging 行为；FIFO 类型以短时 `QUEUE_GATE` 保护 head/tail 和节点链接，等待节点来自 waiter 自己固定的栈帧，unlock 保持 `LOCKED` 并直接授予队首。两种锁的事件都使用 `0` 未 armed、`1` 已 armed、`2` wake 进行中、`3` 释放方最后访问已完成的四态协议。低层后端不接收 allocator、不接触 payload；锁获取、入队、等待、摘链和唤醒路径不得使用 `std`、Rust `alloc`、全局 allocator 或被包装的 allocator。只有通过 pointer-width 原子操作、32-bit waiter event 原子操作和 OS park/wake 审计的目标才导出这两种锁；不支持的目标仍可使用 `SpinLock` 或单线程 allocator。专用分配器锁的 allocator 转发使用阻塞获取，`Release` 不得返回 `WouldBlock`，且解锁和唤醒不得 unwind。waiter 仍链接在锁状态中，或释放方尚未完成最后一次 waiter event 访问时，不得异步取消或强制终止其线程。FIFO 类型不允许后来的 waiter 越过已入队者；其顺序不提供 OS 调度时限或硬实时保证。不可在 ISR 中重入持锁线程。

`ThreadCache` 要求上游 `A: Release + Sync + 'static`；`Allocate::try_allocate(&self)` 本身不提供该保证。只有当前登记持有者或已安全脱绑后取得唯一工作票的回收者可访问该表；这不改变客户 payload 的跨线程约束。`thread-local` 要求经审查的原生 TLS destructor、指针宽度 CAS 及对应平台后端。

### 13.2 Thread-local state and lifetime

`TLS` key 与每线程状态的初始化、重入、静态 descriptor、析构 callback、失败 fallback 和 `ThreadCache` 线程退出语义以 [RFC 0005](RFC-0005-advanced.md) 为准。通用 `LocalKey` 使用显式 allocator；`ThreadCache` 用调用者提供的固定 `OwnerRegistry`，两者均不使用 Rust 全局堆；`Release` 不创建 TLS 状态；线程本地缓存不伪装成 Core `Trim`。

### 13.3 Typestate and scoped lifetime

建议具体 backend 用 typestate 编码初始化状态，例如 `Buddy<Uninitialized,S>` 经 `try_init` 产生 `Buddy<Ready,S>`，只有 Ready 实现 allocation traits；失败返回 source 与错误或保留初始化 owner，可重试。状态转换不得隐式搬迁现有块。

Region 的 M1 借用模型：`Arena<S>` 持有 source owner 与唯一 extent；当 `S = BufferSource<'buf>` 时，buffer 独占借用由 source 保持。集合保存 `&'arena Arena<S>`，因而不能越过 arena 或其底层缓冲区。`try_reset(&mut self)` 不能与活集合借用共存，并在运行时确认活块计数为零，以阻止 `mem::forget` 后错误复用块。可选 scoped API 使用高阶生命周期 closure（`for<'scope>`）及固定的输出类型，禁止返回借用该 scope 的安全对象；raw pointer 可以逃逸但之后解引用仍是 unsafe。生命周期不自动保证析构运行。启用 `arena` 与 `vec` 的 facade 提供 `scratch::try_with_vec`：只借出受限操作视图，由库拥有并清理临时 Vec，最后照常核验帧计数。

独占重置、物理回收、线程迁移、NUMA strict、实时限时等是不同能力；不能因为某组件实现了 `Release` 或 `Send` 就假定其他能力。可选 marker 只有存在可审核的语义及实际 consumer 时才引入。

## 14. Features and distribution

### 14.1 Cargo workspace example

```toml
[workspace]
resolver = "3"
members = [
    "crates/allocx-core",
    "crates/allocx-testkit",
    "crates/allocx",
    "crates/allocx-source",
    "crates/allocx-buffer",
    "crates/allocx-arena",
    "crates/allocx-vec",
    "crates/allocx-btree",
    "crates/allocx-quota",
    "crates/allocx-lock",
    "crates/allocx-sync",
    "crates/allocx-tls",
    "crates/allocx-cache",
]

[workspace.package]
edition = "2024"
rust-version = "1.100.1"
version = "0.2.0"
license = "MIT OR Apache-2.0"
```

该列表覆盖本例引用的 M0、M1 及部分后续 packages；实际工作区只加入已经存在 manifest 的 crate，其他 crate 也逐项显式添加。M1/M2 的已实现成员及验收状态见 [RFC 0002](RFC-0002-bootstrap.md) 和 [RFC 0003](RFC-0003-collections.md)；M3 composition 的实现与验收见 [RFC 0004](RFC-0004-composition.md)；其余未实现 package 仅作为规划示例。

`rust-toolchain.toml` 在 CI 固定 `1.100.1`；另外测试 1.100 最新 patch 和当前 stable。Nightly Miri、sanitizer 可用于测试而不改变生产 MSRV。

Facade 示例（展示部分组件，实际发布时每项补齐）：

```toml
[package]
name = "allocx"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true

[dependencies]
allocx-core = { path = "../allocx-core", version = "0.2", default-features = false }
allocx-source = { path = "../allocx-source", version = "0.2", optional = true, default-features = false }
allocx-buffer = { path = "../allocx-buffer", version = "0.2", optional = true, default-features = false }
allocx-vec = { path = "../allocx-vec", version = "0.2", optional = true, default-features = false }
allocx-string = { path = "../allocx-string", version = "0.2", optional = true, default-features = false }
allocx-btree = { path = "../allocx-btree", version = "0.2", optional = true, default-features = false }
allocx-bplus = { path = "../allocx-bplus", version = "0.2", optional = true, default-features = false }
allocx-arena = { path = "../allocx-arena", version = "0.2", optional = true, default-features = false }
allocx-quota = { path = "../allocx-quota", version = "0.2", optional = true, default-features = false }
allocx-sync = { path = "../allocx-sync", version = "0.2", optional = true, default-features = false }
allocx-tls = { path = "../allocx-tls", version = "0.2", optional = true, default-features = false }
allocx-cache = { path = "../allocx-cache", version = "0.2", optional = true, default-features = false }
serde = { version = "1", default-features = false, optional = true }

[features]
default = []
source = ["dep:allocx-source"]
buffer = ["source", "dep:allocx-buffer"]
vec = ["dep:allocx-vec"]
string = ["dep:allocx-string"]
btree = ["dep:allocx-btree"]
bplus = ["dep:allocx-bplus"]
arena = ["source", "dep:allocx-arena"]
bootstrap = ["buffer", "arena", "vec"]
sharded-allocator = ["dep:allocx-shard"]
sharded-pools = ["sharded-allocator", "allocx-shard/pools", "slab"]
shard-owner-table = ["sharded-allocator", "allocx-shard/owner-table"]
quota = ["dep:allocx-quota"]
sync = ["dep:allocx-sync"]
blocking-mutex = ["sync", "allocx-sync/parking-mutex"]
tls = ["dep:allocx-tls"]
cache = ["dep:allocx-cache"]
thread-cache = ["cache", "allocx-cache/thread-local"]
managed-retire = ["thread-cache", "allocx-cache/managed-retire"]
collections = ["vec", "btree"]
panic-api = ["allocx-vec?/panic-api", "allocx-string?/panic-api", "allocx-deque?/panic-api", "allocx-binary-heap?/panic-api", "allocx-btree?/panic-api", "allocx-bplus?/panic-api", "allocx-hash?/panic-api", "allocx-rc?/panic-api", "allocx-arc?/panic-api"]
serde = ["allocx-vec?/serde", "allocx-string?/serde"]
```

```rust
#![no_std]
pub use allocx_core as core;
#[cfg(feature = "source")]
pub use allocx_source as source;
#[cfg(feature = "sharded-allocator")]
pub use allocx_shard as shard;
#[cfg(feature = "buffer")]
pub use allocx_buffer as buffer;
#[cfg(feature = "vec")]
pub use allocx_vec as vec;
#[cfg(feature = "btree")]
pub use allocx_btree as btree;
#[cfg(feature = "arena")]
pub use allocx_arena as arena;
#[cfg(feature = "quota")]
pub use allocx_quota as quota;
#[cfg(feature = "tls")]
pub use allocx_tls as tls;
#[cfg(feature = "cache")]
pub use allocx_cache as cache;
```

子 crate feature 示例：`default=[]`, `panic-api=[]`。`serde` 在 Vec/String package 中分别启用可选 serde 依赖，facade 只对已启用集合做弱转发；serde 默认关闭且其默认 feature、`std` 和 `alloc` 均不启用。Serialize 只借用元素/字符串；反序列化只通过带 allocator handle 的 `DeserializeSeed`，不实现隐式 allocator 的普通 `Deserialize`。serde visitor 的资源失败映射到 serde 错误类型，强类型 `try_from_iter_in` 仍保留可恢复的 partial、失败项与 iterator。`panic-api` 使用弱转发 `?/`，仅向已启用依赖传播。M2 各集合的具体 feature 与依赖边界以 [RFC 0003](RFC-0003-collections.md) 为准；全量 feature 组合仍不引入 std/alloc。Facade 不提供 `std` feature，平台 backend 独立 crate。`all-features` 不承诺支持所有目标上互斥平台模块，平台后端用 target cfg 导出支持能力；应测试目标支持矩阵。测试功能在 `allocx-testkit`，不通过生产 `test-utils` feature 注入 std。

`allocx-tls` 和 `allocx-cache` 的默认 feature 均为空。`allocx-cache/thread-local` 才启用对 `allocx-tls` 的可选依赖；facade 的 `thread-cache` 同时启用 cache 和该 feature。`managed-retire` 在 thread-cache 基础上增加显式交接接口，实例仍需主动启用。平台 FFI 按 target cfg 选择：Linux x86_64 / aarch64、Android aarch64 pthread key 和 Windows x86_64 FLS。其他目标可继续使用普通 `Cache`。平台 API 不链接 Rust `alloc` / `std`，须列入 target matrix。

`allocx-cache` 的 feature 边界示例：

```toml
[dependencies]
allocx-core = { version = "0.2", default-features = false }
allocx-tls = { version = "0.2", optional = true, default-features = false }

[features]
default = []
thread-local = ["dep:allocx-tls"]
managed-retire = ["thread-local"]
```

`allocx-sync/parking-mutex` 选择高层阻塞互斥 API；其底层 `allocx-lock` 按目标选择平台后端，不支持的目标不导出该后端。`allocx-lock` 和 `allocx-sync` 默认 feature 均关闭。平台后端可使用目标对应的无 `std` 系统接口，但不得通过 Rust 全局 allocator 或 allocx allocator 创建等待队列；阻塞路径没有 allocator 参数，也不因 wait queue 耗尽而让 `Release` 失败。

### 14.2 API stability

0.2 的工作区依赖、外部夹具和锁文件使用同一代 Core。新旧错误名称、字段和 feature 的转换见 [RFC 0003 §4.4](RFC-0003-collections.md#44-02-操作与恢复协议)。升级时先准备 Core，再按依赖顺序更新实现包和门面；下游一起更新并用 `cargo tree -d` 排查重复 Core。需要回退时对整组包恢复原锁文件；两个版本中同名 trait 不是同一个契约。

0.x 迭代 core 契约允许必要破坏性变更，集合 release 与 core 兼容矩阵公开。1.0 前冻结 unsafe trait 契约及主要错误语义。不能在 minor release 悄悄加强 unsafe caller 前置条件、扩大默认 panic、改变 release 分配域或把原无分配操作改为隐式分配。具体增长因子、fanout、节点布局属内部实现，不构成 ABI 保证，但性能变化应有 release notes。

### Explicit resource boundaries

A logical request limit is **not** a bound on simultaneous storage or RSS.
The design 《allocx 分层内存预算：分别限制客户请求、操作峰值与后端保留》
separates net customer requests from overlapping allocations, staging, retained
storage, metadata, logical VM activations and address reservations. These views
overlap: never sum them to infer footprint. See
[RFC 0004 §10.6](RFC-0004-composition.md#106-分层预算与覆盖边界) for the coverage table
and the [benchmark protocol](../benchmarks/README.md) for future measurements; the historical measurement files were removed.

Core defines the port protocol, not the accounting policy. Consumers need no
dependency on `allocx-quota`; using a concrete book is an explicit composition
choice. `shared-book` adds an in-object gate on supported targets, not an
implicit allocator or a mandatory global service. No limit covers a path that
does not pass through its owner. Hard coverage requires an empty initial owner,
bounded operations, correct downstream contracts and an intact accounting
lifetime. The ordinary `Quota` and opt-out constructors remain the defaults.

## 15. Safety, security and resource limits

### 15.1 Unsafe boundaries

所有 crate 使用 `#![deny(unsafe_op_in_unsafe_fn)]`；unsafe 块就地附 `SAFETY:` 说明和相关不变量编号。允许 unsafe 的模块限于指针、layout、节点操作、底层 allocator、同步与 FFI；高层 facade 禁止 unsafe（`#![forbid(unsafe_code)]`）。不采用整数地址伪造 provenance，不对未初始化 slot 生成引用，不从 shared reference 非法写入，使用 `UnsafeCell` 保护内部可变性。`ptr::copy` 可用于重叠、`copy_nonoverlapping` 仅用于已证明不重叠的区域。引用有效性、aliasing 与析构顺序独立审核。

| 风险 | 强制措施 |
| --- | --- |
| Overflow / alignment | checked layout、边界验证、非零请求 |
| Use-after-free | owner/lifetime、精确 request、release 后不再访问 |
| Double free | 唯一 owning edge、guard disarm、明确 move 状态 |
| Uninitialized read | MaybeUninit slots、初始化区间、分开管理 child/key/value |
| Mutable alias | 独占集合、raw slot projection、不重新借用整个节点 |
| Wrong backend | 精确同域 release，固定路由或 tag |
| OOM during mutation | reserve-before-commit、临时 guard、输入所有权返还 |
| Callback panic | 比较在修改前；析构在结构修复后；部分初始化 guard |
| TLS state / key lifetime | 通用 key 用显式上游，静态登记使用调用方固定槽；确认旧绑定、回调、操作者全部撤销后方可换代；不删除活跃 key |
| TLS reentrancy | 同线程递归访问返回错误并绕过本地缓存；禁止上游 allocator 回调同一 wrapper |
| Resource exhaustion | 可选 quota、固定 metadata、有限路径栈、结构化失败 |
| Sensitive bytes | 默认不保证擦除；可选显式 zeroize 策略需防优化消除与时序泄露审计 |

普通数据竞争、非法 allocator trait 实现或违反 unsafe precondition 不由 feature 控制。禁止把安全 API 的非法输入转换为 UB；`get_unchecked` 若未来提供必须是 unsafe 且标注前置条件。不得使用 `unreachable_unchecked` 处理未验证输入或由用户比较器决定的分支。

### 15.2 Guarantees and limits

VM 页状态未知时仅报告激活上下界，隔离页既不租出也不普通回收；映射整体所有权未知时不得对旧址重试。元数据布局、批长和调度预算都是显式成本。

逻辑释放不保证归还 OS；物理碎片、NUMA placement、RSS、overcommit 与 kernel failure 是平台性质。`Release` 不能报告资源错误；可能失败的 OS 返还由独立 trim/诊断处理，必要时保留资源而不是破坏内存安全。Allocator handle 的 `Drop` 也须由实现保证不因常规释放失败 panic；用户 T 的析构无法强制这一点。不得承诺在全部用户代码 panic、双重 panic 或系统终止场景无泄漏。

所有 `no_std` 最终 binary 仍需自己的入口、panic handler 和链接环境；库不提供应用的 panic handler。即使关闭 panic API，编译器、core 或用户代码仍可能包含 panic 路径；“默认无 panic API”不是机器码零 panic 符号或形式化 panic-freedom 保证。

## 16. Verification and performance

### 16.1 Test matrix

| 范围 | 要求 |
| --- | --- |
| MSRV | `cargo +1.100.1 check/test`；stable patch CI |
| Features | 每个独立 crate no-default、panic-api on/off、facade 单项/组合；`thread-cache`、`managed-retire` 与 `blocking-mutex` on/off 分别检查 |
| Targets | x86_64 Linux、aarch64、32 位及各已实现的平台锁/TLS backend；raw-lock 目标须支持经审计的 pointer-width 状态 CAS、指针链接原子操作、32-bit waiter event 原子操作和对应 OS park/wake；缺少任一能力的目标不得导出非自旋 mutex，仍检查 spinlock 或基础单线程/ThreadCache 路径 |
| no_std/no_alloc | 最小 bare-metal link test 无 global allocator、无 alloc crate；支持 TLS/平台锁的 OS target 另验证链接；锁的竞争路径不进入 alloc/全局分配；审计依赖及生成符号 |
| Unsafe | Miri（兼容 nightly）、ASan/UBSan 可用时、fuzz、代码审查 |
| Concurrency | 线程迁移、竞争、跨线程释放、TLS 退出 drain，以及阻塞锁的 queue gate、head/tail 更新与 handoff 交错、waiter 节点生命周期、丢失唤醒、虚假唤醒、唤醒失败边界和 unwind 解锁；M4 缓存必须验证双重预留、压力水位、同代互斥和交接竞争；OS wait/wake 与 destructor 在真实平台另验 |
| Compile-fail | 活 region 借用时 reset；local allocator 跨线程；默认无 Index/Push/Clone；未初始化 typestate 不可 Allocate |

示例命令（需要对应实现、target 和测试配置后运行）：

```sh
cargo +1.100.1 check -p allocx-vec --no-default-features
cargo +1.100.1 check -p allocx-btree --no-default-features
cargo +1.100.1 check -p allocx --no-default-features --features vec,btree,arena
cargo +1.100.1 test --workspace
cargo +1.100.1 test -p allocx-vec --features panic-api
cargo +1.100.1 check -p allocx-btree --target thumbv7em-none-eabi --no-default-features
cargo +1.100.1 tree -e normal,features -p allocx --features vec,btree,arena
cargo +nightly miri test -p allocx-btree
```

`cargo tree` 无法单独检测 sysroot `alloc`；必须额外审查生产源码/依赖、实际链接无全局 allocator 的最小 binary、检查 link map 或 nm，验证无标准堆 shim 依赖。禁止生产代码借测试 `extern crate std` 的配置进入发布 build。

### 16.2 Allocator conformance

通用 testkit 对所有 `Allocate + Release` 实现执行：多 size/alignment（含大对齐）、0 请求构造拒绝、唯一活块及不重叠、写读 pattern、分配失败不破坏现有块、精确 layout release、移动 allocator 后继续访问/释放、metadata 耗尽、配额回滚、嵌套 wrapper owner 验证。测试工具可以使用标准 alloc 存储参考模型，生产实现不得依赖。默认 resize 额外测试扩大、缩小、改变对齐、多个/零长度 ranges、范围与重叠检查、分配失败后的旧块保持；快速 override 另测同址/异址、跨 range 的同时映射、错误原样传播和失败原子性。`InPlaceResize` 检查地址与 provenance 契约。

`allocx-tls` 与 `ThreadCache` 还必须验证：key 初始化竞争和故障恢复、重入拒绝、平台 context 隔离、旧代迟到归还、容量耗尽、同域直还、双账与水位、空票与部分补货、显式退休与原生退出只清一次、工作票竞争及意外丢弃。`Release` 不创建 key、不初始化 TLS 状态、不申请 metadata。正常退出只归还缓存，不接管用户活块；不能证明静止就不接管。Linux/Android pthread destructor 与 Windows FLS callback 各自做原生验证；模型与模拟器不能替代。

### 16.3 B-tree verification

- Differential testing：测试代码用标准 BTreeMap 作为 oracle，比较随机操作后的逻辑内容、顺序、get、范围、长度；不复制其实现。
- Structural checker：验证每层 occupancy、child count、同叶深度、键区间、节点唯一性、总数和高度；逻辑错误测试中仅检查结构与内存安全，不假定排序正确。
- Exhaustive local cases：满节点 16 个可能插入位，leaf/internal 的 child mapping；左右旋转，left/right merge，根分裂与根收缩，前驱替换，连续多层 underflow；可以用小 t 的内部测试模型穷举并与固定 t 真实布局互相校验。
- Fault injection：在每个可能的节点申请序号注入失败，记录树形、根地址、内容、len/height 及 live allocation 集合，验证失败原子性、K/V 未 drop 且返还、预留逻辑释放；arena 单独验证 reset 前的空间消耗语义。
- Drop counters：非 Copy、ZST with Drop、超对齐 K/V、不同大小、析构 panic；检查替换、删除、clear、clone 失败、迭代中断、双向交错不 double-drop；正常完成路径上的已提交对象析构恰好一次。析构 panic 时允许未处理 payload 泄漏，但不得重复析构或产生 UB。
- Ord panic / bad Ord：每一次比较注入 panic，测试修改前 unwind；不一致 Ord、内部可变 key 的测试确保没有 UB、越界或无界遍历。Miri 检验 `IterMut` 持有多个已产出引用时继续迭代。
- Stress：顺序、逆序、随机、重复、聚簇键、大值、大对齐、全部删除再插入、预算极低、空树与单根。

### 16.4 Benchmarks and metrics

不宣称性能已超过 Rust 标准库。建立可重复 benchmark，固定 Rust 版本、目标、allocator、CPU、数据量、优化参数、线程数与随机种子。

| Benchmark | 主要指标 |
| --- | --- |
| VM 映射 / 维护 | 元数据、查段工作、调用批长、隔离量、激活与首次触写、逻辑交还、后端接受量、再次激活与二次触写分列；不相加为 RSS |
| Vec push/reserve/insert/remove | throughput、分配次数、复制字节、峰值活内存 |
| HashMap / HashSet | [同轨 Core-26](../plans/hash-crate.md)：分后端报告配对吞吐、逐操作分位数、请求字节与重建峰值、探测/溢出、预算或上游拒绝前缀；不跨组混计 |
| B-tree random/sequential insert/get/remove | p50/p95/p99 latency、比较次数、分裂/合并次数、节点占用率 |
| Range iteration | 元素吞吐、游标栈成本、cache misses |
| Buddy/slab | 内部/外部碎片、extent 使用率、峰值保留内存 |
| Quota/fallback/sync | 组合开销、峰值预算、竞争延迟、失败恢复 |
| RawMutex parking | LIFO `RawMutex` 与 FIFO `FifoRawMutex` 的空闲 lock/unlock、`try_lock`、不同线程数和临界区长度下的吞吐、线程 CPU 时间、p50/p99/p99.9/max 获取延迟、wait/wake 调用数和实际 waiter 队列深度；FIFO handoff 按队首、队尾和 late arrival 分开记录。数据见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)） |
| ThreadCache | TLS lookup、hit/miss、本地与跨 context 直还、上游调用、p50/p99、闲置与批量维护、实存与收费差值 |
| Embedded | code size、stack high-water mark、静态 metadata、无全局堆链接 |
| NUMA | 实际 placement、remote memory access、跨节点吞吐（平台支持时） |

先收集基线，再决定可量化的优化门槛；硬性正确性指标包括正常错误路径的 OOM 原子性、默认 API 不隐式 panic、正常完成路径无未释放逻辑块以及无安全违规。用户析构 panic 时，允许未处理 payload 或 backing blocks 泄漏，但不得重复析构、错误释放或产生 UB。比较 std 集合时应区分数据结构开销与 allocator 差异，记录相同/不同后端条件。

## 17. Drawbacks and alternatives

### 17.1 Drawbacks

- 分离 trait 与 crate 增加 API 和版本协调成本；深层泛型可能增加 monomorphization 体积。
- 显式 allocator 传递与拥有型错误比默认全局堆更繁琐；不兼容要求标准 Vec 的现有接口。
- 精确布局返回契约牺牲利用 backend 可用多余空间的机会；fallback header 有额外开销。
- B-tree 预留 split nodes 增加短时峰值，arena 不能回滚物理消耗；固定路径栈在小设备上需测量。
- TLS key 有 OS 成本；静态登记按 N 预留，长期闲置或异常中断仍可搁置槽与预算，但不再随线程数无界增长。跨线程直还与全局收费可能增加上游竞争，需按 workload 测量。
- 非自旋互斥锁依赖平台阻塞/唤醒能力，会引入系统调用或调度延迟、优先级反转和平台适配成本；它不能替代短临界区自旋锁、ISR 同步或硬实时锁。
- 全面不依赖标准 alloc、独立 B-tree、平台 FFI 与 unsafe composition 带来显著审计和维护成本。

### 17.2 Alternatives

1. **复用 Rust 1.100 标准 Allocator：**生态互操作更好，但标准 trait 没有承诺底层实现一定以可恢复错误报告资源耗尽，也不能表达本 RFC 要求的分配域、错误和释放不 unwind 等契约，因此核心选择自有能力 trait。布局类型仍复用 `core::alloc::Layout`。M0 不包含标准 allocator API 适配器；未来若需互操作，必须先由单独 RFC 定义边界，再考虑核心依赖闭包之外的显式桥接。
2. **统一 `Allocator` 大 trait：**接口直观，但会迫使实现伪装 resize/reset/trim 能力；拒绝作为基本模型。
3. **只用 `&mut self` 分配：**可简化独占后端，却阻碍多个集合共享域；基础 trait 采用 `&self`，来源与 reset 可使用 `&mut`。
4. **每块强制 owner token：**释放归属更直接，但普通 arena/slab 不需要额外开销；基础契约使用精确布局和同域，routing 按需承担 tag。
5. **Top-down B-tree split：**常规插入简单，但遇到后续节点 OOM 时可能已修改树形；选 bottom-up 精确预留。替代可先预留最坏路径但空间浪费较大。
6. **B+ tree：**叶链便于范围扫描，但分隔键所有权与内部/叶布局需要另一套算法；v1 采用经典 B-tree，后续独立实现 B+ tree。
7. **Vec 切片互操作：**`Deref` 让 Vec 能参与切片 API，也使索引语法按 slice 语义可用。应用自行决定是否启用 `indexing_slicing` Clippy lint；Vec 不单独实现 `Index`/`IndexMut`，其可变 slice 仍不能改变长度或容量。
8. **锁与线程本地 cache：**M3 的 `SpinLock` 不依赖 OS park/wake，但竞争时持续占用 CPU；M4 增加 opt-in 非自旋 `Mutex`，把 LIFO `RawMutex`、FIFO `FifoRawMutex` 与共享平台 park/wake 后端放在 `allocx-lock`，把 guard 与 allocator trait 转发放在 `allocx-sync`。默认 `RawMutex` 保留单字 tagged-pointer waiter 链表和 barging；`FifoRawMutex` 以 `LOCKED` / `QUEUE_GATE` 状态字和 FIFO head/tail 实现直接 handoff。这避免让高层 allocator wrapper 重做平台阻塞机制，也让低层平台 crate 不接触 allocator/payload；代价是 pointer-width 原子门槛、FIFO 类型的额外队列指针、队列 gate 自旋和 waiter 栈生命周期约束。只有 FIFO 类型承诺成功入队者按序获锁且不允许 barging；其性能与 LIFO 的竞争吞吐、CPU 时间和尾延迟见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)），不假设公平一定提升吞吐。该设计借鉴 `usync` 的用户态 waiter 队列，但不复刻其布局或 `std::thread::park/unpark`；具体差异见 [RFC 0005 §5.2](RFC-0005-advanced.md)。`ThreadCache` 选择同代本地复用与异代直还，不再要求跨线程入队。预算限制保留量，不承诺回收时限；托管模式只允许接手已明确交出的登记。

## 18. Implementation roadmap

| Milestone | 交付物 | 退出条件 |
| --- | --- | --- |
| M0: Core RFC | [RFC 0001](RFC-0001-core.md) 定义的 workspace、request/error/trait、安全文档、testkit | 契约评审、MSRV/no_std 最小样例 |
| M1: Bootstrap | [RFC 0002](RFC-0002-bootstrap.md) 定义的 raw、source、buffer、arena、Vec、facade | source/buffer lease 与 owner、Vec OOM/Drop/ZST、arena reset、独立 no-alloc link |
| M2: Collections | [RFC 0003](RFC-0003-collections.md) 定义的自有 BTreeMap/Set、Box、String、VecDeque、LinkedList、BinaryHeap、Cow、Rc/Arc/Weak 及显式 fallible ergonomics | 各集合的失败原子性、析构与类型不变量验证；Arc 原子竞争模型检查；Miri、fault injection、serde opt-in、无 alloc 链接 |
| M3: Composition | [RFC 0004](RFC-0004-composition.md) 定义的 buddy、slab、size classes、quota、route、sync | backend conformance、owner/并发审查、无全局堆 |
| M4: Advanced | [RFC 0005](RFC-0005-advanced.md) 定义的 `allocx-lock`/`allocx-sync` 阻塞同步、`allocx-tls`、`ThreadCache` 与 `managed-retire`、`stats`、`VM`、`NUMA` | OS 原语与高层 API 分层审查；无分配 lock 路径；TLS 生命周期；保留上限、主动交接与唯一归还证明；VM/NUMA 平台矩阵和实测基线 |
| M5: Stabilization | 文档、semver、独立安全 review、1.0 决策 | acceptance criteria 全部通过 |

优先形成 core → arena → Vec → B-tree 的完整垂直切片，验证抽象并非只为通用堆设计。后续 allocator 组件不得迫使集合引入具体实现依赖。阶段不绑定未经估算的工期。

## 19. Unresolved questions

M2 的 B-tree v1 fanout 已由 [RFC 0003](RFC-0003-collections.md) 定为 `t = 8`；该类型不接受运行时或编译期 fanout 变体。

1. [RFC 0008](RFC-0008-allocation-domain.md) 用可选借用锚点解决同域证明，不提供开放 ID。其他 typed owner token 和 usable-size 需求仍待评估。
2. 两树均支持 Entry、可变范围和持有型迭代。对现有树的扩展与有序批建、拆分、合并不属于 `TryFromIterIn` 契约，见 RFC 0003 §6.3.1、§6.5。
3. `ThreadCache` 用当前 context 和不可复用的本代标签决定能否本地缓存，不把标签当作跨域归还凭证。见 RFC 0005。
4. NUMA / VM 对严格 placement、commit 与 OS 释放失败的支持范围，须按实际平台验证。
5. 是否引入单独的 allocation-free API marker、no-panic 静态验证工具或实时 backend 规范？不能在验证前承诺全程序无 panic 或硬实时。
6. 公共 API 命名与最终版本策略仍需维护者确认。

## 20. Acceptance criteria

RFC 可以进入实施阶段，当且仅当核心契约与独立 B-tree 设计完成评审；进入 1.0 前必须满足以下可执行验收：

- [ ] `allocx` facade 只含导出、feature、文档，无 allocator 或集合算法。
- [ ] 所有生产 crate 在 Rust 1.100.1 编译，默认 no_std，无标准 alloc / std 生产依赖；最小 no-alloc binary 链接成功。
- [ ] Vec 与 RFC 0003 定义的集合分别独立编译，并用至少两种不同策略及外部自定义 allocator 运行；无具体 allocator 生产依赖。
- [ ] 所有 allocator 能力有 unsafe 契约和 conformance tests；release 不依赖可失败新分配。
- [x] `allocx-tls` 的 OS key 生命周期、每线程状态存储、重入与析构回调契约明确；生产依赖不链接 `alloc`/`std`，TLS 初始化失败可恢复。
- [x] `allocx-cache` 使用固定 class mapping 和有界 slots；thread-local feature 默认关闭，登记表由调用方静态预置，规范化块来自显式上游 allocator，失败退化路径不改变 Core 错误语义。
- [x] `ThreadCache::release` 不创建 TLS 状态、不申请内存；不同登记、旧代和旁路块直接交还同域上游。
- [x] 固定 `OwnerRegistry`、可选 `CacheBudget`、高低水位、协作 epoch、带限额的批量维护与显式退休；不等待远程 producer。
- [x] `managed-retire` 只认主动交接；限量扫描不调用上游；退还可能阻塞，忘记工作票时不复用该槽。
- [ ] 线程本地缓存不实现 Core `Trim`；`flush_current_thread` 的作用范围、固定登记和可选硬账的保留上限和 key 资源限制均有文档与性能数据。
- [ ] M4 `allocx-lock` 保留 LIFO `RawMutex` 作为默认原始锁，并提供 pointer-width 状态字与独立 FIFO head/tail 的 `FifoRawMutex`；FIFO unlock 直接 handoff 队首且后来的 lock/try_lock 不得越过已入队 waiter。平台 park/wake 与 `allocx-sync` 高层 `Mutex`/guard/allocator wrapper 分离，unsupported target 不导出这两种锁。
- [ ] M4 非自旋 mutex 的获取、入队、等待、摘链、唤醒和释放路径不调用 `std`、Rust `alloc`、全局 allocator 或被包装 allocator；waiter 节点固定在本线程栈上，直到 wake 返回且 waiter 观察到 `park = 3` 才可离开栈帧；阻塞式 `Release` 不返回 `WouldBlock`，且后端满足 no-unwind 唤醒契约。
- [ ] 非自旋 mutex 的 LIFO 和 FIFO 状态机分别覆盖 tagged-pointer 更新、FIFO gate/head/tail 更新、FIFO 直接 handoff、丢失唤醒、事件先于 park、节点生命周期和取消边界；只在通过 pointer-width state/pointer atomics、32-bit event atomic 与 OS wait/wake 审计的 target 导出。`A: Send`/`!Sync` backend 可安全包装，锁不扩大 payload 或集合的线程安全保证；OS 调度、ISR 和实时限制有明确文档。
- [ ] Linux/Android pthread 和 Windows FLS 后端通过退出回调集成验证；未支持目标不能启用 `thread-local` 或 `managed-retire` feature，非 TLS 目标仍可使用其他 allocx 组件。
- [ ] 所有默认分配/容量错误返回 Result；panic API 默认不可见，开启只增加 API。
- [ ] Vec 的 ZST、对齐、增长、OOM、拥有型错误、析构与迭代通过验证。
- [ ] Vec/String 的 slice/string 解引用、fallible 同 allocator 深拷贝与迭代构造错误恢复通过验证；serde 默认关闭，seed 显式接收 allocator，且 no-std/no-alloc-link 约束保持成立。
- [ ] 自有 B-tree 的 search、split、insert、delete、rotate、merge、root collapse、iter、range 和 Drop 均完整实现，并通过结构检查、差分测试、Miri、故障注入。
- [ ] Box、String、VecDeque、LinkedList、BinaryHeap、Cow、Rc、Arc 与 Weak 按 RFC 0003 验收；所有 fallible 操作保留输入和容器不变量，Arc 在支持目标通过竞争验证。
- [ ] 每次 B-tree 插入 OOM 不改变既有树结构及内容，输入 K/V 返还，预留块逻辑释放；删除与遍历不分配。
- [ ] Rust auto traits、借用 reset、typestate 与跨线程释放约束经过 compile-fail 或运行时安全验证。
- [ ] `AllocError` 以固定大小 Copy 摘要保留首末 cause、类别 flags、饱和失败数及截断状态；Backend domain/code 可无损传播。
- [ ] Fallback 对聚合 primary error 检查所有类别后才重试；secondary 双失败合并摘要，并输出独立饱和的 retry/recovery 计数；Quota 和 WouldBlock 分别显式配置。
- [ ] Stats 对最终失败请求按类别 flags 计数，Inspect buffer 截断与各类别计数饱和正确；Fallback 使用 Cell 计数后 `!Sync`，可由 SpinLock 包装共享。
- [ ] `cargo cop --all-targets --all-features --workspace`、格式、Clippy 与 workspace tests 通过；错误摘要及计数状态成本有基准记录。
- [ ] feature graph、目标支持、unsafe 文档、性能 baseline、兼容矩阵与已知限制公开。

当前状态：以上为待实现与待验证的验收项，不表示已通过。此文档提供设计规范而非可运行 crate，不包含完整 Rust 实现、实测性能或形式化安全证明。

## 附录：诊断扩展的边界（`inspect-ext`）

门面只开启 `inspect-ext` 时只有 Core，不引入平台、散列表、TLS 或锁。已选择的组件通过弱转发提供自己的 `diag` 描述符；`allocx-shard` 继续弱转发固定池下的引擎。`diagnostic-events` 另行启用 Buddy / Slab / Arena / Hash 的局部事件，`vm-diagnostics` 开启已有 VM 活动统计。计量型锁与每类缓存事件需要显式选择类型。Cargo 统一特性可能改变局部事件型在同一个依赖图内的所有实例；这些高频计量选项仍是实验功能，不属于默认路径。

本扩展不改变 C1–C11、`MemoryStats` 字段、三类失败口径或预算准入，不能据此判断内存所有权。只开启 Core 特性而未开启叶组件时，叶可继续只输出基础统计。规范见 [RFC 0001 的 Inspect 章节](RFC-0001-core.md)，成本与适用范围见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）。

## 21. References

- [RFC 0005: M4 Advanced — Blocking Sync, TLS, ThreadCache, VM, and NUMA](RFC-0005-advanced.md)

以下为技术背景和 Rust 基线依据，不代表本提案继承标准分配器接口或复制标准 B-tree 源码。

1. Rust Team, [Announcing Rust 1.100.1](https://blog.rust-lang.org/2026/11/12/Rust-1.100.1/) — 2026-11-12。
2. Rust Forge, [Release versions](https://forge.rust-lang.org/index.html) — stable 1.100 基线。
3. Rust 1.100 documentation, [core::alloc::Allocator](https://doc.rust-lang.org/1.100.1/core/alloc/trait.Allocator.html) — 仅作对照；1.100 稳定该 API，但 allocx M0 不实现此 trait，也不提供适配器。
4. Rust 1.100 documentation, [core::alloc::Layout](https://doc.rust-lang.org/1.100.1/core/alloc/struct.Layout.html) — 本 RFC 复用的无分配布局类型。
5. Rust documentation, [core::ptr](https://doc.rust-lang.org/core/ptr/index.html) — pointer validity, provenance, allocation invariants。
6. Rust documentation, [no_std](https://doc.rust-lang.org/core/attribute.no_std.html) — no_std 与编译环境。
7. The Cargo Book, [Features](https://doc.rust-lang.org/cargo/reference/features.html) — additive features、weak feature forwarding、feature unification。
8. The Cargo Book, [Dependency Resolution](https://doc.rust-lang.org/cargo/reference/resolver.html) — resolver 3。
9. Rustonomicon, [Allocating](https://doc.rust-lang.org/nomicon/vec-alloc.html) — allocation size limits and pointer arithmetic background。
10. Bayer, R. and McCreight, E. M., *Organization and Maintenance of Large Ordered Indexes*, Acta Informatica 1, 173–189 (1972) — B-tree 历史算法背景。
11. Cormen, T. H. et al., *Introduction to Algorithms*, 4th ed., MIT Press (2022), Chapter 18 — B-trees；本 RFC 的 fallible 预留与 Rust 内存契约为独立设计。
12. [`usync 0.2.1` crate documentation](https://docs.rs/usync/0.2.1/usync/) and [mutex source](https://docs.rs/usync/0.2.1/src/usync/mutex.rs.html), [rwlock queue source](https://docs.rs/usync/0.2.1/src/usync/rwlock.rs.html), [waiter source](https://docs.rs/usync/0.2.1/src/usync/shared/waiter.rs.html) — comparison reference only; not an allocx dependency.
