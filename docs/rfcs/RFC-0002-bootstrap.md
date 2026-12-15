# RFC 0002: Bootstrap — Raw、Source、Buffer、Arena、Vec 与 Facade

- **Feature Name:** `allocx_bootstrap`
- **Status:** Implemented
- **RFC:** 0002
- **Created:** 2026-12-01
- **MSRV:** Rust 1.100.1 (stable)
- **Edition:** 2024
- **Depends on:** [RFC 0000: allocx](RFC-0000-allocx.md), [RFC 0001: Core](RFC-0001-core.md)
- **Scope:** M1 crate boundaries, bootstrap ownership model, arena and Vec contracts, facade features

> 本 RFC 是独立第三方 Rust 项目的规范，不是 Rust 官方 RFC。文中的 MUST、MUST NOT、SHOULD、SHOULD NOT 和 MAY 分别表示强制、禁止、建议、反建议和可选。M1 已按本文实现，并通过第 14.2 节列出的验收检查。代码片段记录设计形状；实际实现位于 `crates/`，尚不表示已发布稳定 API。

## 目录

- [1. 摘要与决策](#1-摘要与决策)
- [2. 背景与范围](#2-背景与范围)
- [3. 名词与层次](#3-名词与层次)
- [4. M1 crate 边界与依赖](#4-m1-crate-边界与依赖)
- [5. Core raw ownership helpers](#5-core-raw-ownership-helpers)
- [6. `allocx-source`：extent 来源契约](#6-allocx-sourceextent-来源契约)
- [7. `allocx-buffer`：调用方缓冲区来源](#7-allocx-buffer调用方缓冲区来源)
- [8. `allocx-arena`：region 分配器](#8-allocx-arenaregion-分配器)
- [9. `allocx-vec`：拥有型连续集合](#9-allocx-vec拥有型连续集合)
- [10. `allocx`：选择性 facade](#10-allocx选择性-facade)
- [11. 所有权和失败路径](#11-所有权和失败路径)
- [12. no_std、分配与 panic 边界](#12-no_std分配与-panic-边界)
- [13. 安全与资源限制](#13-安全与资源限制)
- [14. 实施顺序与验收条件](#14-实施顺序与验收条件)
- [15. 替代方案](#15-替代方案)
- [16. 已决事项与明确延期](#16-已决事项与明确延期)
- [17. 参考](#17-参考)

## 1. 摘要与决策

本 RFC 规定 M1 启动切片中的六个名字所指的不同层次：

| 名称 | 表示什么 | 取得底层内存 | 面向 Vec 的 `Allocate + Release` | 是否是用户入口 |
| --- | --- | --- | --- | --- |
| `Core raw helpers` | 裸指针、块 owner 和初始化 guard 的契约 | 否；只调用传入的 Core allocator | 否 | 是；低层 Core API |
| `source` | 提供与归还连续 extent 的契约 | 是；由具体来源实现 | 否 | 对自定义来源作者是 |
| `buffer` | 从调用方独占借用的字节存储中提供 extent | 只使用调用方给出的存储 | 否 | 是；具体 source |
| `arena` | 在一个 extent 上运行 bump/region 分配算法 | 通过 `ExtentSource` 初始化时取得 | 是；单块逻辑释放不回收 offset | 是；具体 allocator |
| `Vec` | 拥有并管理已初始化 `T` 的连续集合 | 不直接提供底层内存 | 自身不是 allocator；依赖泛型 allocator | 是；typed collection |
| `facade` | 按 Cargo feature 重新导出已选择的 crate | 否 | 否 | 是；可选统一入口 |

由此确定下列要求：

1. `ExtentSource` 提供一整段可写地址范围；`Allocate` 提供可独立申请和逻辑释放的单个 byte block。前者不是后者的别名或子 trait。
2. `BufferSource` 只把调用方借来的存储作为 extent 出借，不分割成任意数量的 allocator block，也不实现 `Allocate`。
3. M1 的 `Arena<S>` 取得并持有一个 extent，在其中执行 bump 分配。它实现 Core 的 `Allocate + Release`，但单块 `release` 不回退 bump 指针；只有独占借用且活块计数为零时，`try_reset` 才重用整个 region。
4. `allocx-core` 为 `Vec` 等消费者提供带正式安全契约的块所有权和初始化清理工具。它们不选择内存来源、不定义分配策略，也不由 facade 导出。
5. `Vec<T, A>` 按值持有一个满足 `Release` 的 allocator handle；`A = &Arena<_>` 是借用 arena 的通常形式。为支持该形式，Core 提供并测试对 `&A` 的 `Allocate` 和 `Release` forwarding impl。Core 还按独立 capability bound 为引用句柄提供 optional trait 转发；`Trim` 仅由 `&mut A` 转发，这些扩展不改变 Vec 的 `Release` bound。
6. `allocx` facade 的默认 feature 集为空；它 re-export 显式选定的模块，组合适配器不引入额外后端，永不创建默认 allocator、全局状态或 fallback 堆。
7. M1 所有生产 crate 默认 `no_std`，不依赖 Rust `alloc` 或 `std`。集合使用自身请求到的内存作为 backing storage；测试包的 `std` 不进入生产依赖闭包。
8. Arena 记录尚未逻辑释放的 byte block 数。安全重置使用 `try_reset(&mut self)`；只有计数为零时才清零 bump cursor，忘记集合或 raw block 会使重置返回 `OutstandingAllocations`，不会静默复用仍活的块。
9. M1 不增加公开 extent generation/token。非 `Clone` 的 `Extent` 负责线性转交；来源实现可以保留私有标识，正确归属仍由 `ExtentSource` 的 unsafe 契约保证。

本 RFC 不定义 buddy、slab、B-tree、标准 allocator API 适配、平台页映射或动态增长 arena。RFC 0000 的后续阶段继续负责这些工作。

## 2. 背景与范围

RFC 0000 的早期版本列出过独立 `allocx-raw` package；本次修订将 `RawBuffer<T, A>` 和两种 guard 纳入 `allocx-core`，并退役该 package。RawBuffer 与 `allocx-buffer` source 容易被当成同一种“内存”；source 与 allocator 的返回对象也容易混淆。本文固定这些层次，避免集合直接依赖某个后端，或把 arena 的批量失效误解为逐块释放。

本 RFC 起草时，工作区只交付 RFC 0001 的 `allocx-core` 与 `allocx-testkit`。M1 实施已将本文规定的组件加入工作区并完成验收。Core 的引用转发不改变 RFC 0001 已定义的 request/error 或 unsafe 能力语义。

本 RFC 覆盖：

- 固定 M1 crate 的职责、公开路径、Cargo feature 与单向依赖。
- 定义 extent 所有权如何从 source 传入 arena，以及 arena 如何成为 Vec 可用的 allocator。
- 定义 Vec 的原始块、初始化元素、容量、ZST、失败和析构边界。
- 为 M1 指定 no_std、依赖隔离和安全评审验收条件。

本 RFC 不实现代码，不规定 M2 集合的实现；这些类型的设计由 [RFC 0003: Collections](RFC-0003-collections.md) 承接。它不将 source 或 arena 注册为 Rust 全局 allocator，也不保证任意用户 `Drop`、`Clone` 或 iterator 不 panic。

## 3. 名词与层次

### 3.1 Byte block 与 extent

**Byte block** 是 Core `Allocate` 成功返回的一块非零、已对齐、唯一活分配。释放时，调用者传回同一分配域和完全相同的 `AllocRequest`。它不带类型，也不承诺物理页或 OS 归还。

**Extent** 是 source 提供的一段连续、稳定、可写虚拟地址范围。Engine 可以把它切分成多个 byte block；只要还有派生的活块，source 就不能移动、复用或撤销 extent。Extent 本身不表示其中任何 `T` 已初始化，也不等同于物理连续内存。

### 3.2 Typed storage 与初始化

分配的字节只有在 consumer 明确初始化后才能作为 `T` 读取或引用。`Vec` 的 `[0, len)` 由 Vec 拥有且已初始化；`[len, capacity)` 是可用但未初始化的存储。Raw helper 可以跟踪这两者，不会替 consumer 推断类型有效性。

### 3.3 Storage 所有权和 allocator handle

一个安全 owner 必须覆盖其所用内存的整个有效期。Vec 可按值持有实际 allocator，也可按值持有借用句柄，例如 `&Arena<S>`。`Clone`、指针相等、相同配置或相同类型都不能证明 allocator handle 属于同一释放域；forwarding handle 只能转发到其持有的那个实例。

## 4. M1 crate 边界与依赖

### 4.1 Crate 职责

| Crate | API 稳定性 | M1 职责 | 不负责 |
| --- | --- | --- | --- |
| `allocx-core` | Core 公共契约 | request/error/能力 trait、`&A` 转发、`BlockGuard`、`InitGuard`、`RawBuffer` | 具体 source、容器、heap |
| `allocx-source` | 面向 source 实现者的公共契约 | `Extent`、`ExtentSource`、`SourceError` | 一般 block allocator、OS 默认来源 |
| `allocx-buffer` | 公共具体来源 | 从独占借用的 `MaybeUninit<u8>` 切片提供 extent | 分配多块、arena bump、typed drop |
| `allocx-arena` | 公共具体 allocator | 一个 extent 上的 bump 分配、逻辑 release、独占 reset | per-block 回收、动态堆、自动析构对象 |
| `allocx-vec` | 公共 collection API | `Vec<T, A>`、fallible 增长、迭代和 typed drop | 选择具体 allocator、默认全局堆 |
| `allocx` | 公共 facade | re-export 与 feature 转发 | 算法、实例构造、隐藏默认配置 |

raw ownership helpers 是 `allocx-core` 的正式公共 API，字段私有并从 Core 根导出。它们有完整 rustdoc 和 unsafe contract，不使用 `doc(hidden)`，且不由 facade 再导出。集合仅需依赖 `allocx-core`，无需单独依赖一个内部共享 package。

### 4.2 依赖图

箭头 `A --> B` 表示编译期依赖。用户应用可以选择 facade 或直接依赖单个 crate；组件实现不得依赖 facade。

```mermaid
flowchart TD
    Facade[allocx facade] --> Core[allocx-core]
    Facade --> Source[allocx-source]
    Facade --> Buffer[allocx-buffer]
    Facade --> Arena[allocx-arena]
    Facade --> Vec[allocx-vec]
    Buffer --> Source
    Arena --> Source
    Arena --> Core
    Vec --> Core
```

MUST NOT 出现以下依赖：`allocx-source -> allocx-arena`、`allocx-buffer -> allocx-arena`、`allocx-vec -> allocx-arena`、任何组件 `-> allocx facade`。`allocx-raw` 不再是 workspace package 或生产依赖；集合只依赖 Core 能力和 raw ownership helpers，不认识 arena 或 buffer。

### 4.3 Cargo package 与 feature 基线

工作区仍显式枚举成员，MUST NOT 使用 `crates/*` 这样的通配成员。未开始实现的 crate 不必提前加入 workspace。每个生产 package 继承 Rust 1.100.1、edition 2024、license 和 workspace lint；`default-features = false` 用于 allocx 间的依赖。

Facade 的拟议 feature 关系：

```toml
[dependencies]
allocx-core = { workspace = true }
allocx-source = { version = "0.2", optional = true, default-features = false }
allocx-buffer = { version = "0.2", optional = true, default-features = false }
allocx-arena = { version = "0.2", optional = true, default-features = false }
allocx-vec = { version = "0.2", optional = true, default-features = false }

[features]
default = []
source = ["dep:allocx-source"]
buffer = ["source", "dep:allocx-buffer"]
arena = ["source", "dep:allocx-arena"]
vec = ["dep:allocx-vec"]
bootstrap = ["buffer", "arena", "vec"]
panic-api = ["allocx-vec?/panic-api"]
```

Raw ownership helpers 随 Core 提供，不是 facade feature。`source` 允许应用实现自定义 `ExtentSource`；`buffer`、`arena` 导出对应 crate。`bootstrap` 只是 convenience feature，语义等同于其成员集合。Feature 不能改变安全契约或悄悄切换 backend。

## 5. Core raw ownership helpers

### 5.1 职责

Core 根导出 `BlockGuard<'a, A: Release + ?Sized>`、`InitGuard<T>` 和 `RawBuffer<T, A: Release>`。它们将精确 `AllocRequest`、指针和 allocator handle 绑定成 RAII 块 owner，并提供初始化计数 guard，降低集合在 OOM、clone unwind 和析构时重复释放或 double-drop 的风险。它们不保存全局来源、不切分 extent、不实现 `Allocate`，也不把 raw pointer 转成无条件安全引用。

这些公开类型保持最小接口，字段和独立 helper 私有：

```rust
pub struct RawBuffer<T, A: Release> {
    // 私有：指针、容量、精确请求和 allocator owner
}

pub struct BlockGuard<'a, A: Release + ?Sized> {
    // 私有：对 allocator 的借用、指针、request 和 armed 状态
}

pub struct InitGuard<T> {
    // 私有：未初始化区域中的指针、已初始化前缀长度和清理策略
}
```

具体字段私有；方法构成正式 Core API，均有 rustdoc 和相应安全契约。实现模块保持私有，facade 不 re-export 这些类型。

### 5.2 所有权规则

- `RawBuffer<T, A>` 拥有 backing block 和 allocator handle，不记录 Vec 的 `len`，也不析构 `T`。
- 非空 raw buffer 保存或可无损重建原始 `AllocRequest`；释放时必须传回原始 request，不得以当前长度或新的容量猜测。
- `capacity == 0` 不持有 byte block；ZST 的逻辑容量是 `usize::MAX`，两者都不对 Core allocator 发零大小请求。Aligned dangling pointer 只用于具有类型上下文且不解引用的零长度/零大小路径。
- `BlockGuard::try_new` 以精确 `AllocRequest` 从借用 allocator 申请 block，armed 状态在析构时对同一分配域执行一次 release；`into_raw_parts` 消耗 guard 并把指针和原 request 一次性转交给新 owner。读取 pointer 或 request 不转移所有权。
- `InitGuard<T>` 只析构其确知已初始化且仍由它拥有的前缀；更新初始化长度的顺序保证 panic 时不会重复析构。若一个 `T::drop` panic，当前元素不重试，剩余初始化值可能泄漏，guard 不会继续清理。
- `RawBuffer::try_with_capacity_recovering_allocator` 在布局或分配失败时返回未使用的 allocator handle。普通 `try_with_capacity` 可选择丢弃它。RawBuffer 不跟踪初始化值；两个容量变更方法是 unsafe，要求调用者说明完整已初始化前缀或圆环范围、唯一所有权、无活访问及有效 `head`。首次分配使用 `Allocate`；已有 block 的非零容量变化经 `Release::try_resize` 传入前缀或至多两个圆环 ranges；零容量直接 release。操作仅搬移值而不析构；失败保持旧 block 和值不变。Circular resize 在容量不变时不移动或线性化。
- raw API 不提供未经检查的 safe `from_raw_parts` 转换、裸 Vec parts 导入导出或地址扫描归属判断。Raw pointer 不自动授权安全解引用或构造引用。

每个 unsafe block 按 RFC 0001 的 C1–C11 标注相关不变量；实现不得通过宽泛 lint 例外压制问题。

### 5.3 依赖与构建

三个 helper 与 Core 共享同一个 `no_std` crate，不增加普通依赖；Core 生产依赖仅为 Rust `core`。独立下游 `no_std` fixture 只依赖 `allocx-core`，验证第三方集合无需内部 raw package 即可使用这些类型。

## 6. `allocx-source`：extent 来源契约

### 6.1 Source 与 allocator 的区分

Source 管理粗粒度 extent 的获取与归还；allocator 管理可独立申请、释放的 byte block。Source 的调用以 `&mut self` 表示独占来源状态；Core allocator 的 `Allocate` 以 `&self` 表示其实现必须自行满足并发契约。Engine 可以在初始化时从 source 取一段 extent，再在其内部实现 `Allocate`。

Source 不需要理解 `T`、元素初始化或 collection 生命周期。Source 成功返回 extent 也不意味着调用者可以安全解引用其 base；裸地址访问仍由持有者在相应安全契约下进行。

### 6.2 拟议接口

```rust
use core::ptr::NonNull;
use allocx_core::{AllocRequest, BackendDomain};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SourceError {
    Exhausted,
    Unsupported,
    QuotaExceeded,
    MetadataExhausted,
    CorruptState,
    Backend { domain: BackendDomain, code: i32 },
}

pub struct Extent {
    // 私有：base、有效长度、保证的对齐
}

impl Extent {
    pub const fn base(&self) -> NonNull<u8>;
    pub const fn len(&self) -> usize;
    pub const fn align(&self) -> usize;

    /// # Safety
    /// 调用者必须保证 `0 < len <= isize::MAX`、`align` 是 2 的幂、`base` 满足该对齐，
    /// 且整个范围有效、连续、稳定、可写并具有有效 provenance。
    pub unsafe fn from_raw_parts(base: NonNull<u8>, len: usize, align: usize) -> Self;
}

/// # Safety
/// 实现必须对成功 extent 的有效期、唯一性和来源归属负责。
pub unsafe trait ExtentSource {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError>;

    /// # Safety
    /// extent 必须来自本来源，尚未归还，且不含任何仍活的派生 block。
    unsafe fn release_extent(&mut self, extent: Extent);
}
```

实际 API 可调整构造器错误形式，但以下契约固定：

`SourceError` 实现 `core::fmt::Display` 与 `core::error::Error`；格式化不分配内存。

- 成功的 `try_acquire` 返回至少覆盖请求大小、且 base 满足请求对齐的稳定虚拟地址范围；extent 长度可大于请求，但不得超过 `isize::MAX`。
- Source 维持此范围，直到匹配的 `release_extent` 或 source owner 在所有使用者结束后合法销毁。它不得移动或复用仍有派生活块的 extent。
- 获取失败不转移 extent 所有权、不使已有 extent 或其派生活块失效。错误不持有字符串或 payload。
- 每个 `Extent` 都是唯一 owner value，不实现 `Copy` 或 `Clone`。释放时必须交还原来源和完整 extent；MUST NOT 用地址范围启发式推断来源。
- `release_extent` 不得 unwind，不得获取可能失败的新内存；需要可能失败的 OS 回收时，留给 source 自身可报告的显式操作或后续扩展。
- Extent 的物理连续性、驻留、NUMA、DMA 和 OS 返还状态均不从本契约推断。

`ExtentSource` 的实现是 unsafe，因为 safe engine 将依赖其活期保证。所有 engine（含 Arena 初始化）通过 `SourceError::alloc_error()` 转换：`Exhausted -> Exhausted`、`Unsupported -> UnsupportedLayout`、`QuotaExceeded`、`MetadataExhausted`、`CorruptState` 分别保持同类错误，`Backend { domain, code } -> AllocError::backend(domain, code)`。预算拒绝（含停止准入）不等于来源耗尽，不能触发只对 Exhausted 启用的探测或回退。Arena、Buddy 等 adapter 必须原样保留 domain 与 code；无法确定 namespace 的旧适配器明确使用 `BackendDomain::UNKNOWN`。SourceError 的 Display 输出域值和 code，不分配且文本不稳定。不存在隐式堆 fallback。

### 6.3 分配域与来源元数据

Source 可以用固定内联状态、调用方提供的 metadata 或 extent 内的 metadata 跟踪 owner；不得为自己的 bookkeeping 隐式调用标准全局 allocator。若来源无法安全证明传入的 extent 归属，则必须拒绝或隔离资源，不能用整数指针范围扫描后继续释放。

M1 不公开 generation、来源 ID 或额外 opaque token。`Extent` 的线性所有权避免 safe Rust 中重复转交；source 的来源身份及底层记录由 `unsafe impl ExtentSource` 保证。generation 不能替代该 unsafe 契约，M1 也没有动态 extent registry 或多 extent 路由需要它，因此额外 token 只会增加 API 和 bookkeeping。来源可以按需在内部使用 generation 或私有 token。

M1 不要求动态 source 链、多个 extent、物理页 handle 或 OS VM 接口。`ExtentSource` 是后续 source 后端可实现的最小契约；不把 source crate 变成通用内存管理器。

### 6.4 分层预算扩展：先证明上界，再建立租约

保留原 `ExtentSource`。按《allocx 分层内存预算：分别限制客户请求、操作峰值与后端保留》§6.1，要求租约硬上限时才使用 `unsafe trait BoundedExtentSource: ExtentSource`。其 `max_extent_len(&self, request)` 不得创建租约或激活页；在同一独占借用、期间没有别的操作的前提下，保证紧随的同一请求**成功时整份租约长度**不超过返回值。外部并发与回调不能使上界失效。无法证明时不实现该能力，或对不支持的请求返回 Unsupported。不能把请求尺寸直接当作任意来源的上界。

`ExtentOffer::prepare(&mut source, request)` 独占来源并封存请求。未消费即丢弃没有资源变化；`take(self)` 最多消费一次，不能替换请求或拿另一来源兑现。只有这个短期报价持有独占借用，租约本身仍是原来不可复制的 `Extent`。固定端口的实现顺序：

1. 从空的引擎域开始，把 `BudgetedExtents::new(source, lease_port)` 当作整个来源。每次取段按报价锁定 R（`BudgetPort<Lease>`），余额不足则不调用下游取段；未经过该端点的既有外部租约不属于此域，不允许以此替活引擎清零或更换账户。
2. 取段成功，按 `extent.len()` 转实账并退差额；确定失败按 C4 撤销本层预占。底层虽未出租但已激活的页仍由 VM 记账。进入下游后发生无法判定结果的 unwind，预占进入隔离。若来源违背上界，未发布的整份租约立即原路归还并阻断新准入，报告 CorruptState；这是违约防御，不证明该错误来源没有瞬时超限。
3. `release_extent` 的原始安全前提不变。先将完整租约交还原来源，返回后才退其 R；`try_into_parts()` 在仍持有租约时返回 Busy，不能拆走来源或端口。Drop 不能替遗忘的活租约退账。转发 `ReclaimFree` 不修改 R。WindowSlab 的 `try_take_page` 则把页前缀 M 和完整 R 放在同一份预占中，见 [RFC 0006](RFC-0006-indexed-engines.md)。

## 7. `allocx-buffer`：调用方缓冲区来源

### 7.1 契约与限制

`BufferSource<'buf>` 将一个独占借用的 `&'buf mut [MaybeUninit<u8>]` 暴露为一个可重用的 extent 来源。它对这段 caller-owned storage 有独占访问，因此可提供可写裸范围；它不拥有该内存之外的资源，不从系统申请空间，也不初始化其中的任意 `T`。

M1 的 buffer source 一次最多发出一个活 extent：

- 未出借时，`try_acquire` 可把对齐后可用的整个连续范围作为 extent 返回，只要它满足请求。
- 出借期间，第二次 `try_acquire` 返回 `SourceError::Exhausted`，不覆盖已出借范围。
- 精确匹配的 `release_extent` 归还 lease 后，来源可以再次出借该范围。
- slice 为空、长度不足或无法在其中找到满足请求的对齐子范围时，返回 `Exhausted`，状态保持可重试。
- 返回范围由原始 slice pointer 派生；通过整数计算对齐时，最终可访问 pointer 仍必须从原 pointer 派生，符合 C11。

### 7.2 拟议 API

```rust
pub struct BufferSource<'buf> {
    // 私有：独占 slice、当前 lease 状态和原始范围
}

impl<'buf> BufferSource<'buf> {
    pub fn new(bytes: &'buf mut [MaybeUninit<u8>]) -> Self;
}

unsafe impl ExtentSource for BufferSource<'_> {
    // 只在 slice 内发出一个活 extent；不调用其他 allocator。
}
```

`BufferSource` 的字段私有且不 `Clone`。构造不分配。实现 `ExtentSource` 的 unsafe safety comment 必须说明独占借用、切片边界、对齐、lease 状态和重新出借条件。buffer 不作为 `Allocate` 提供：要获得能处理多块分配的策略，应用应将其提供给 arena 或其他 engine。

`BufferSource` 的报价与发放使用同一段对齐计算，扣除不可用的对齐前缀后，**剩余整段**都属于租约。例：传入已按 64 KiB 对齐的 96 KiB 切片，取一个 64 KiB 根，R 上限 65,536 B 或 98,303 B 时都拒绝，98,304 B 刚好可用。若要只收 64 KiB，须预先裁出独占子片。这约束的是租用权限，不是调用方原有切片的创建成本。

M1 不添加拥有型静态 buffer 宏、`'static mut` 全局存储、任意 suballocation API 或 `std::alloc` 回退。调用方可以用栈上或静态存储构造切片，生命周期由 Rust 借用系统约束。

## 8. `allocx-arena`：region 分配器

### 8.1 角色与表示

这里的 M1 基线对应显式的 `Bump` 策略。当前 API 的尾策略、分段和作用域是独立选项，详见 [RFC 0006](RFC-0006-indexed-engines.md)。下列签名只展示单段部分。

`Arena<S>` 是从 `S: ExtentSource` 获取一个 extent 的 bump allocator。它持有 source owner 和 extent，内部用 bump cursor 分配不重叠的 byte block。M1 只有一个固定 extent，不在耗尽时向 source 申请新 chunk。

```rust
pub struct Arena<S: ExtentSource, P: TailPolicy = Bump, const N: usize = 1> {
    // 私有：source owner、段目录、游标、P 的候选槽与活块计数
}

pub struct ArenaInitError<S> {
    // 私有：未消耗的 source 与初始化错误
}

impl<S> ArenaInitError<S> {
    pub const fn error(&self) -> SourceError;
    pub fn into_source(self) -> S;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ArenaResetError {
    OutstandingAllocations,
}

impl<S: ExtentSource, P: TailPolicy> Arena<S, P> {
    pub fn try_new_in(
        source: S,
        request: AllocRequest,
        policy: P,
    ) -> Result<Self, ArenaInitError<S>>;

    pub fn capacity(&self) -> usize;
    pub fn used(&self) -> usize;
    pub fn try_reset(&mut self) -> Result<(), ArenaResetError>;
}

unsafe impl<S: ExtentSource> Allocate for Arena<S> {
    // checked bump allocation; 只在成功后提交 cursor
}

unsafe impl<S: ExtentSource> Release for Arena<S> {
    // 结束逻辑 owner 并递减活块计数；不回退 cursor
}
```

若初始化失败，`ArenaInitError` 必须让调用方取回 source 和固定大小原因，以便重试或选择其他策略。初始化成功时，arena owner 持有 source 和唯一 extent；借用型 source 可作为 `S` 传入，arena 销毁后借用归还。`capacity()` 返回实际 extent 长度；`used()` 返回从 extent 起点到 bump cursor 的字节数，包含对齐 padding。字段私有，公开 `impl` 类型的字段保持私有。

### 8.2 分配、release 与 reset

`try_allocate` 对每次请求按实际 base 地址计算 padding、end offset 和对齐；所有加法和边界检查使用 checked arithmetic。只有当完整请求在 extent 内且符合对齐时才写入 cursor。失败不得改变 cursor。Arena 返回的指针必须从 extent 的 base pointer 派生。

每个成功 block 均满足 Core 的精确 request 和分配域规则。成功分配在提交 cursor 时同步增加活块计数；若任一检查失败，cursor 和计数都保持不变。`Release::release` 在调用者正确满足安全前置条件时结束该 block 的逻辑所有权并减少活块计数，但不重用被释放区间；因此 `used()` 可在 block release 后保持不变。此行为是有意的 region 语义，不是泄漏的 bug。计数更新不分配且不 unwind；有效请求下若计数无法增加，分配须在修改 cursor 前失败。

`try_reset(&mut self)` 仅在活块计数为零时将 cursor 归零；否则返回 `ArenaResetError::OutstandingAllocations` 且状态不变。独占借用会阻止仍存活的安全 `Vec`/owner 借用 arena；计数还会拦截 `mem::forget` 遗留的 owner，以及尚未 release 的 raw block。调用方通过 unsafe 方式保留并访问已 release 的 raw pointer，或违反 Core 的 release 前置条件，不受安全 API 保证。Reset 不遍历对象、不调用 `Drop`，且不会释放/重新获取 extent。

Arena 销毁时，若活块计数为零，必须先将唯一 extent 交还给其 source，再销毁 source owner；extent 归还恰好一次。若活块计数非零，MUST NOT 调用要求无活派生块的 `release_extent`；销毁 source owner 以结束该分配域，允许其按自身析构契约回收或泄漏底层资源。安全集合的借用保证 arena 不会先于集合销毁；非零计数通常表示 `mem::forget` 或未配对的 raw allocation，元素不会自动析构，属于资源泄漏而不是可访问的悬垂安全引用。

Arena 可以使用 `Cell<usize>` 保存 cursor 与活块计数，以支持通过 `&self` 分配和 release；因此默认 `!Sync`，M1 不承诺并发 `Allocate` 或 `Send`。若实现需要为其或任何 raw pointer owner 增加 `Send`/`Sync`，必须单独证明对应跨线程生命周期和访问契约，不添加未经审计的 unsafe impl。

**逻辑配额与移动峰值。** 对第一个引擎域用 `BudgetedExtents` 限制完整保留，再根据需要在 Arena 外层组合请求端口。按请求 64→96 B 举例，`Quota` 的统一 resize 只预收 32 B 净增量；`Overlap` 的受控复制同时保留 64 + 96 B 和两个请求名额，移动暂存 S 为 96 B。不启用受控复制时，`TailResize` 可能原地增长；开启时不能把未证明的命中当成已节约空间。重置、尾回退、作用域回退和 Vec 换块结束都不代表来源已接回整段。验证入口：`crates/allocx-arena/tests/retained.rs`。

### 8.3 与 Vec 组合

```rust
use allocx_arena::{Arena, Bump};
use allocx_buffer::BufferSource;
use allocx_core::AllocRequest;
use allocx_vec::Vec;
use core::{alloc::Layout, mem::MaybeUninit};

let mut storage = [const { MaybeUninit::uninit() }; 4096];
let source = BufferSource::new(&mut storage);
let request = AllocRequest::try_new(Layout::from_size_align(4096, 1)?)?;
let arena = Arena::try_new_in(source, request, Bump).map_err(|error| error.error())?;
let mut values = Vec::new_in(&arena);
values.try_push(42_u32)?;
```

示例中的 `?` 错误映射由应用定义。Vec 销毁时会释放它逻辑持有的 raw block；对这里的 `Bump` 而言，这不移动 cursor，但会减少活块计数。要允许最后一块就地增长可传 `TailResize`；希望最后一块释放即回收则传 `TailReclaim`。Vec 仍使用同一个 `Release::try_resize`，不探测具体 allocator。Arena 必须晚于使用它的集合销毁；借用关系静态保证该顺序。具体数组初始化语法和最终错误 accessor 属于实现 API review，不影响上述所有权契约。

## 9. `allocx-vec`：拥有型连续集合

### 9.1 类型边界

`allocx-vec` 提供独立的 typed `Vec<T, A>`，不重用 `alloc::vec::Vec`。其拟议表示为：

```rust
pub struct Vec<T, A: Release> {
    buffer: RawBuffer<T, A>,
    len: usize,
}

pub struct PushError<T> {
    // 私有：ReserveError 与未插入的 T
}

pub struct InsertError<T> {
    // 私有：索引/Reserve 错误与未插入的 T
}
```

实际字段可以调整，但公开可观察语义如下：

- allocator `A` 由 Vec 按值持有；没有默认类型参数 `Global`，没有无 `_in` 的分配构造器。
- `A: Release` 已蕴含 `Allocate`，并提供默认 range-based `try_resize`；Vec 不要求专用 resize bound、`Clone`、`Default`、`Send`、`Sync` 或 `'static`。
- 外部 allocator 可直接作为 `A`；借用 allocator 可通过 Core 的 `&A` 转发实现使用，例如 `Vec<T, &Arena<S>>`。Core 的 `Release` 引用转发把完整 range 请求转给同一 inner 实例；`InPlaceResize`、`Inspect` 按各自可选 trait 条件转发；独占 `Trim` 只通过 `&mut A` 转发。
- Vec 的布局、ABI 和 raw parts 不承诺与标准 Vec 相同。M1 不提供安全 raw-parts 导入/导出。

### 9.2 最小 fallible API

M1 API 应覆盖空构造、容量、显式 slice view、预留、push/pop、insert/remove、truncate/clear、收缩尝试、借用迭代、拥有迭代和 `try_clone_in`。所有可能申请 backing storage 的操作均以 `try_` 命名并返回结果。

```rust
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
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError>;
    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), ReserveError>;
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>>;
    pub fn try_extend_from_slice(&mut self, values: &[T]) -> Result<(), ReserveError>
        where T: Copy;
    pub fn pop(&mut self) -> Option<T>;
    pub fn try_insert(&mut self, index: usize, value: T) -> Result<(), InsertError<T>>;
    pub fn try_insert_from_slice(&mut self, index: usize, values: &[T])
        -> Result<(), InsertErrorKind> where T: Copy;
    pub fn try_remove(&mut self, index: usize) -> Option<T>;
    pub fn truncate(&mut self, len: usize);
    pub fn clear(&mut self);
    pub fn try_shrink_to_fit(&mut self) -> Result<(), ReserveError>;
    pub fn try_extend<I: Iterator<Item = T>>(&mut self, iter: &mut I)
        -> Result<(), PushError<T>>;
    pub fn try_clone(&self) -> Result<Self, ReserveError>
        where T: Clone, A: Clone;
    pub fn try_clone_in<B: Release>(&self, alloc: B) -> Result<Vec<T, B>, ReserveError>
    where
        T: Clone;
}
```

边界索引行为按 RFC 0000 第 10 节：`try_insert` 的越界错误返还输入值；`try_remove` 对越界返回 `None`。`PushError<T>` 和 `InsertError<T>` 提供读取错误及取回 `T` 的方法，不把值放入错误字符串。`try_from_iter_in` 的错误保留 partial Vec（其中含 allocator handle）、可选的失败项和未消费 iterator；具名 `into_parts` DTO 让调用者恢复每一部分。初次 reserve 失败时 iterator 未消费且没有失败项，扩容失败时已提交前缀保持原顺序。

### 9.3 表示不变量

对非 ZST：

- `len <= cap`。
- `cap == 0` 时不持有 allocator block；`cap > 0` 时持有一个满足 `Layout::array::<T>(cap)` 的精确活 block。
- `[0, len)` 已初始化且归 Vec 独占；`[len, cap)` 不可读取为 `T`。
- 不把 backend 的额外可用字节计入 `capacity`；容量只按原始请求布局计算。

对 ZST：

- 不向 allocator 申请或释放字节；空/非空指针只作合法零大小访问用途。
- 逻辑 capacity 为 `usize::MAX`，但 `len + additional` 仍须 checked，避免整数溢出。
- 每个逻辑元素仍有独立所有权并须恰好析构一次；ZST 不代表可以省略 `Drop`。

任何布局计算、增长目标、总长度、对齐和 byte size 均使用 checked arithmetic。无法表示元素容量时返回 `ReserveError::CapacityOverflow`；底层能力失败以 `ReserveError::Alloc` 保留。

### 9.4 增长与失败原子性

容量增长通过 Core 的 `Release::try_resize` 完成。默认实现使用同一 allocator 实例 allocate–copy–release；覆盖实现可提供快速路径，且不得改变 range mapping 或失败保证：

1. 检查 `len + additional`、最大元素数及新 `Layout`；溢出立即失败。
2. 通过 `BlockGuard` 取得新 block；分配失败时 Vec 的指针、长度、容量、内容和 allocator owner 状态不变。
3. 对非 ZST，将 `[0, len)` 中的值移动到新块；该步骤不得调用用户代码或分配。
4. 在无 panic 的提交段更新 Vec 指针/容量及新旧 block owner，再精确 release 旧 block。
5. 增长产生的尾部保持未初始化；连续元素由一个 checked 前缀 range 映射。

`try_reserve` 可采用几何增长，`try_reserve_exact` 按最低所需容量请求。具体增长因子是实现细节，不影响失败保证。M1 不自动在 OOM 后换用另一 allocator，不对同一次操作隐式重复申请。

后续集合 API 增加 `try_reserve_with(additional, growth: Growth)`。策略只影响本次申请，不改变 Vec 表示或之后的 `try_push`。它先检查逻辑长度（包括 ZST），容量已够则不申请。对非 ZST，所需容量不得超过 `isize::MAX / size_of::<T>()`。优先增长量可饱和，但不能截断实际需求。

| 策略 | 容量选择 | 使用边界 |
| --- | --- | --- |
| `Default` | 与 `try_reserve` 同一路径，当前偏好翻倍 | 默认行为不变 |
| `Exact` | 与 `try_reserve_exact` 同一路径，仅取最低需求 | 逐项扩容可能产生二次搬移 |
| `ThreeHalves` | 当前容量加一半，向上取整 | 仅显式选择，降低单块峰值不等于减少累计搬移 |

两种几何策略的首选值下限为 4、上限为最大合法容量，再取不小于实际需求的值。例：从空表逐次预留并追加 300 个 `u64`，在 3,100 B、1 块的逻辑 Quota 下，默认策略在第 257 项请求 4,096 B 而失败，`ThreeHalves` 用 12 次容量申请达到 365 槽（2,920 B）。若底层每次移动，后者累计复制 5,752 B，超过不受限默认策略的 4,064 B；在不可回退的 Bump 上共消耗 8,672 B，也比默认的 8,160 B 多。若 TailResize 始终能原地扩展，则两者都不搬移，游标分别为 2,920 与 4,096 B。这些数值按无额外对齐填充计算，游标不是底层保留的整个 extent 大小。

普通 `try_reserve`、`try_reserve_exact` 和 `try_shrink_to_fit` 都经相同 RawBuffer 入口。Resize 错误是完整操作的最终错误，RawBuffer 不按 `UnsupportedLayout` 或错误类别重试；所有错误保持原 pointer、request、容量和已初始化值。

### 9.5 元素所有权、析构和迭代

- `try_push` 先预留；失败时 `PushError` 返还原值，成功后写入元素并最后增加 `len`。若容量已有空槽，可在检查长度溢出后直接写入。
- `try_extend_from_slice` 限定 `T: Copy`，先为整个切片预留容量，再复制到未初始化尾部并一次提交新长度；reserve 失败时内容、长度和容量不变。通用 iterator API 仍按元素提交，并保留失败项和未消费 remainder。
- `try_insert` 先检查边界、再预留；失败返还值且既有 Vec 不变。右移重叠区域使用正确的重叠复制语义。
- `try_insert_from_slice` 限定 `T: Copy`，先检查索引和容量，再将后缀重叠右移一次并复制整个切片，最后提交新长度；索引或 reserve 失败时既有 Vec 不变。
- `pop`/`remove` 把元素所有权转交调用者，不重复析构源位置；`clear`/`truncate` 逐个结束 Vec 所有权。
- `Drop` 对已初始化元素进行清理；raw-buffer owner 随后负责释放 backing block。每次调用用户 `Drop` 前先从 Vec 的初始化前缀移除该元素，避免 unwind 后重复析构。若元素析构 unwind，当前元素不再尝试析构，剩余未处理元素允许泄漏；Vec 的 raw-buffer 字段仍须在 unwind 清理期间恰好释放一次。`clear`/`truncate` unwind 时 Vec 继续持有 backing block，已移出逻辑长度的未处理元素允许泄漏。不得 double-drop、访问已释放存储或让活元素引用越过释放。
- 借用迭代器只覆盖已初始化 slice。`IntoIter<T, A>` 接管 allocator、raw block 和前后游标；返回元素前推进游标，Drop 清理未消费元素并最终 release block。若析构元素 unwind，其他未消费元素允许泄漏，raw-buffer owner 仍须恰好释放一次。ZST 使用逻辑计数，不通过地址差计算长度。
- `try_clone` 在 `T: Clone` 且 `A: Clone` 时将 Vec 深拷贝到克隆所得 allocator handle 的域；`try_clone_in` 仍用于显式选择另一个目标 allocator。两种方法都用初始化 guard 清理已成功 clone 的前缀；若 `Clone` unwind，源 Vec 不变。
- Vec 实现 `Deref<Target = [T]>` 和 `DerefMut`，只暴露当前已初始化长度的 slice，不改变容量或初始化前缀。slice 索引越界仍会 panic；高安全应用可在自己的 crate 中启用 `clippy::indexing_slicing = "deny"`。最初的 M1 Vec 不单独实现 `Index`/`IndexMut`、`FromIterator`、`Extend`、`drain`、`splice` 或 raw-parts 转移；显式 `try_from_iter_in` 与 `try_extend` 保持资源错误可见。

该析构规则对 `panic = "unwind"` 的具体保证是：正在执行的元素不会重试析构，尚未处理的元素可泄漏；Vec 自身销毁时，raw-buffer owner 在 unwind 清理中释放 byte block 一次。`clear`/`truncate` 若元素析构 unwind，Vec 保持有效，已从 `len` 移除的元素不再由 Vec 析构。`panic = "abort"` 或双重 panic 会终止进程，不承诺进程继续后的资源清理；这些策略不改变不重复析构、不越界访问和 block 唯一释放的要求。

### 9.6 区间移出与立即交换

半开区间 `s..e` 必须满足 `s <= e <= len`。两个入口均先校验，失败时不消费值、不申请，返回本包的 `RangeError::InvalidBounds` 或由 `SpliceError::Range` 包裹的同一错误。均不转交 raw buffer，也不调用用户比较或克隆。

- `try_drain(range) -> Result<Drain<'_, T, A>, RangeError>` 无分配。将从 s 起的已初始化后缀左旋 `e−s` 项，立即缩短 Vec 的逻辑长度。区间为空、移除尾段或 ZST 时无需搬移；中间删除最坏为 O(len−s)。只有 `panic-api` 增加越界 panic 的 `drain` 便利入口。
- `Drain` 独占借用原 buffer，只有它拥有旋转后的移出段；它提供双端、精确长度及融合迭代。整数游标在读出或析构前先退役对应槽，ZST 也按项计数。Drop 仅清理尚未取出的移出项，不释放 backing block，不承担修补尾部的责任。`mem::forget` 只泄漏尚未取出的移出项；单次析构 unwind 不重试，未处理项允许泄漏。两种情况下父 Vec 的全部幸存项仍连续可用。
- `try_splice<B: Release>(range, exchange: &mut Vec<T, B>) -> Result<(), SpliceError>` 是立即交换，不是惰性迭代。令移出数为 r，替换数为 m。先检查 `len−r+m`。若 m > r 仅主 Vec 预留差额；若 r > m 仅 exchange 预留差额；等长时不申请。`Reserve` 与 `ExchangeReserve` 分别保留对应侧的原始 `ReserveError`；失败时两边的顺序、长度、容量与指针不变。只需移出而不要求交还全部旧值时可用 `try_drain` 避免对 exchange 的潜在申请。
- 成功预留后重新获取两个基址。先交换公共长度，再根据长度差移动剩余值和主 Vec 的尾部；同一块内的移动允许重叠，异域只转交元素而不转交分配归属。ZST 只交接逻辑数量。提交段不再申请或调用用户代码。例：`[A,B,C,D]` 的 `1..3` 与 `[X,Y,Z]` 交换后得到 `[A,X,Y,Z,D]` 与 `[B,C]`。

M1 的 Vec 不提供 allocator 默认值，也不通过 facade 偷渡。集合的存活期不超过其按值持有的 allocator handle；若 handle 是 arena 借用，Rust 借用检查器同时约束 arena reset 和销毁。

标准收集入口默认关闭。仅启用 `panic-api` 后，`Vec<T,A>` 以 `TryFromIterIn` 实现 `FromIterator<T>`（需调用者选定 `A: Default`），以 `TryExtend<T>` 实现 `Extend<T>`（无需 `A: Default`）。这不是为 Vec 选择隐式分配域；恢复行为和 feature 边界见 RFC 0003 §4.4。

## 10. `allocx`：选择性 facade

### 10.1 公开面

Facade 是薄 re-export crate。它无独立算法或状态，功能必须等同于对已选 crate 的直接依赖。拟议根模块：

```rust
#![no_std]

pub use allocx_core as core;

#[cfg(feature = "source")]
pub use allocx_source as source;
#[cfg(feature = "buffer")]
pub use allocx_buffer as buffer;
#[cfg(feature = "arena")]
pub use allocx_arena as arena;
#[cfg(feature = "vec")]
pub use allocx_vec as vec;
```

模块 re-export 是 crate 级公共入口；具体 crate 的类型与方法可见性仍由对应 crate 定义。Facade 不导出 `raw`，也不创建 `Global`、`System`、静态 arena、singleton 或 allocator alias。

### 10.2 Feature 规则

- `default = []`。默认依赖 facade 不会引入 Vec、source、buffer 或 arena。
- 各组件 feature 只启用可选依赖并 re-export 对应 crate；`buffer` 与 `arena` 自动启用 `source` re-export。
- `bootstrap` 只是便捷组合，不是另一个 runtime 模式。
- `panic-api` 若存在，只弱转发给已经启用的集合；默认 API 仍 fallible-first。
- Facade 不提供 `std` 或 `alloc` feature；需要 OS source 时使用独立平台 crate 和明确目标支持。
- 开启任意 feature 不能引入全局堆 shim、Rust `alloc` crate 或 `std` 到生产依赖闭包。

使用者也可不依赖 facade，直接依赖 `allocx-core`、`allocx-vec` 或 `allocx-buffer`。两种依赖方式不改变类型语义，Rust 中不同版本的同名 crate 类型仍不可互换；发布矩阵必须协调 allocx crate 版本。

## 11. 所有权和失败路径

### 11.1 初始化 extent

```text
caller-owned bytes
    -> BufferSource 独占借用
    -> Arena::try_new_in 请求一个 Extent
    -> Arena 独占持有 source + Extent
```

初始化失败时，arena 不存在，source 通过初始化错误返还；没有部分初始化的可用 arena。成功后 extent 不能由调用者另行释放。Arena 析构时若不存在活块，先通过 source 归还 extent，再销毁 source owner；若仍有活块，则不调用 `release_extent`，而销毁 source owner 以结束整个分配域。实现须确保这两条路径都不会重复归还 extent，也不会对仍有活派生块的 extent 调用 `release_extent`。

### 11.2 Vec 分配并增长

```text
Vec<T, A>
    -> RawBuffer 计算非零 Layout 与 AllocRequest
    -> A::try_allocate
    -> RawBuffer/BlockGuard 持有精确 block
    -> Vec 写入 T 并推进 len
```

分配错误返回前，guard 释放仅本次成功取得且尚未提交的 block。已有 Vec 与输入值由各自契约保留。释放操作没有可恢复错误通道，必须符合 Core `Release` 的 no-unwind/no-allocation 约束。

### 11.3 析构与 arena reset

Vec 先结束自己拥有的元素，再逻辑释放 byte block。若底层是 arena，释放只结束 Vec 对该 block 的所有权并减少活块计数，不把空间退还给 bump allocator。只有所有仍安全借用 arena 的 owner 都结束、且所有 raw block 都已 release 后，`try_reset(&mut Arena)` 才成功。

`mem::forget` 可以故意跳过析构并泄漏逻辑资源；allocator handle 的借用结束不代表 block 已 release，因此活块计数保持非零且 reset 失败。raw pointer 的来源或地址不能代替活块计数。若 raw pointer 以 unsafe 方式逃逸，释放后继续使用属于调用方 unsafe 责任。库不得试图在 arena reset 时扫描内存推断对象类型或调用未知析构函数。

## 12. no_std、分配与 panic 边界

| 项目 | M1 要求 |
| --- | --- |
| `allocx-core`、`allocx-source`、`allocx-buffer`、`allocx-arena`、`allocx-vec`、facade | 默认 `#![no_std]` |
| Rust `alloc`/`std` 生产依赖 | 禁止，包括 transitive dependency |
| 隐式分配 | 禁止；Vec 只能通过持有的 `A` 取得 backing bytes |
| 常规容量/资源错误 | `Result`/`Option`；保留 allocator 错误与输入所有权 |
| 用户代码 panic | `Drop`、`Clone`、迭代器可 unwind；保护库自己的所有权和内存安全 |
| 主动 panic/abort 作为 OOM 策略 | 默认禁止；显式 `panic-api` 才能增加便利入口 |
| Release / extent 回收 | 不申请新内存、不 unwind；OS 资源回收不从 Core release 推断 |

no_std 只表示 crate 的运行时依赖边界，不等于整个应用没有标准堆。应用可同时使用其他 crate 的 `std`/`alloc`；本项目只承诺其生产依赖闭包不要求它们。

## 13. 安全与资源限制

实现必须沿用 RFC 0001 的 C1–C11 Core invariants 和安全评审文档，并补充以下 M1 不变量：

1. **Extent 单一归属：** 一个 extent 同一时刻只归一个 engine；派生 block 全部结束前不得归还 source。
2. **Buffer 借用：** `BufferSource` 持有独占 slice 借用；所有返回的 byte range 均在原 slice 内，且只在 source lease 期间有效。
3. **Arena 失效：** `try_reset` 只发生在独占借用下，并要求活块计数为零；若仍有未 release 的 allocation 则失败且不改变状态。成功时不调用 `T::drop`，并允许重用此前已 release 的 region 字节。
4. **Vec 初始化前缀：** `len` 始终精确表示已初始化且由 Vec 拥有的前缀；析构、移动、插入和错误回滚都不得重复读写或析构元素。
5. **Raw owner：** `RawBuffer`/guard 对每个 block 恰好持有一个逻辑 owner；guard disarm 与 Vec 提交之间必须无 panic 点。
6. **跨 crate identity：** `&A` forwarding 必须转发给同一底层实例，不克隆 allocator、不更换域、不重建 pointer。

对每个 unsafe trait/function 写清实现者或调用者前置条件；每个 unsafe impl 有就近 `SAFETY:` 理由。Source、buffer、arena 和 raw 的测试不得把违反调用方 safety 前置条件的 double-release、外部指针或 use-after-reset 当成普通负向测试。

资源受限时，buffer/arena 返回固定大小错误，不尝试系统堆逃逸。Vec 失败保留既有内容；arena 空间耗尽后只有显式 `reset` 才能重用整个区域。OOM 不能保证 OS 或任意后端同步返回，但 M1 的 buffer-backed 路径在其有限容量内应可确定地报告耗尽。

## 14. 实施顺序与验收条件

### 14.1 实施顺序

1. 在 Core 增加 `&A` 的 `Allocate` 与 `Release` 转发及 conformance 覆盖，确认没有分配域身份变化。
2. 实现 `allocx-source::Extent`、`SourceError` 与 unsafe trait 文档。
3. 实现 `allocx-buffer::BufferSource`，验证 lease 与对齐边界。
4. 在 Core 实现块 owner/guard 的公开契约，并让 `allocx-vec` 使用 Core 根导出；这些 raw helpers 不 re-export 到 facade。
5. 实现单 extent bump `Arena<S>` 和独占 reset。
6. 完成 Vec 的 ZST、失败原子性、typed drop、迭代和 shrink 行为。
7. 添加薄 facade 与 feature graph，验证直接依赖和 facade 依赖等价。

垂直切片的推荐顺序是 BufferSource → Arena → Vec；raw 与 Core forwarding 可并行于对应接口准备，但不得让 Vec 依赖具体 Arena。

### 14.2 M1 验收

- [x] Workspace 只显式列出已实现成员；所有新增子模块遵循 Rust 2018 文件布局和仓库 ELOC/可见性规则。
- [x] Core 引用转发覆盖 `&A: Allocate` 与 `&A: Release`；测试覆盖引用转发的分配域身份和移动后的集合 owner。
- [x] 独立下游 `no_std` fixture 只依赖 `allocx-core`，编译并使用 `BlockGuard`、`InitGuard` 和 `RawBuffer`；Core raw ownership 行为有确定性测试覆盖。
- [x] Source conformance 覆盖成功、耗尽、重复 lease 拒绝、精确归还、extent 边界和 source owner 活期。
- [x] BufferSource 覆盖空 slice、过短范围、偏移地址/高对齐、重复获取、lease 归还和失败后状态不变。
- [x] Arena 覆盖 padding/边界、checked arithmetic、失败不推进 cursor、release 不回收 offset、活块计数 checked 更新、活块存在时 reset 失败、遗忘 owner 后 reset 失败、extent 只在无活块时显式归还一次；reset 不运行析构。
- [x] Vec 覆盖不同 Release 实现、非 ZST/ZST、对齐、容量溢出、OOM 后原内容和输入所有权、增长、insert/remove、clone unwind、Drop panic 路径、拥有迭代器及 shrink 失败。
- [x] Vec 默认增长仅要求 `Release`，并通过 range-based 默认 resize；bootstrap no-alloc 链接检查通过，未调用全局 allocator。
- [x] Facade 默认没有集合模块；各 feature 与 `bootstrap` 启用声明组件；没有 raw re-export、隐式 backend 或 `std` feature。
- [x] 各 crate 在 MSRV/no_std 下编译；`no-alloc-link` 检查生产依赖闭包；compile-fail 覆盖 reset 与活集合借用冲突，运行时测试覆盖遗忘 owner 后 reset 返回错误。
- [x] unsafe contracts、source owner、Vec 初始化前缀和回收顺序已审阅；Clippy/rustc warnings 检查通过，未使用 lint bypass。

M1 验收已于 2026-12-01 完成。`cargo test --workspace`、`cargo test --workspace --all-features`、all-features Clippy、`cargo fmt --all -- --check`、文档构建、依赖检查、compile-fail、no-alloc 链接和 `cargo cop --all-targets --all-features --workspace` 均通过。`cargo cop` 按仓库配置抑制了一条既有 Core parser-coverage 警告；命令退出码为 0，且没有错误或未抑制诊断。

## 15. 替代方案

### 15.1 让 buffer 本身实现 `Allocate`

这会把“单一粗粒度存储来源”和“可重复的 block engine”合并，并迫使 buffer 在自身中维护 free list、精确 owner 和并发策略。M1 将 buffer 定义为 source，让 arena 或后续 engine 明确承担切分职责。

### 15.2 让 Vec 直接依赖 Arena

这会令集合无法用于外部 allocator、slab、buddy 或用户实现；也会倒置集合与分配策略的依赖。Vec 只依赖 Core 的 `Release`，arena 仅是其中一个实现。

### 15.3 每次 Vec 增长都要求快速 resize override

不要求 allocator 提供专用快速能力。`Release` 的默认 helper 为固定缓冲、arena 和简单 allocator 保留可用路径；能完整履行 ranges、provenance 与失败原子性契约的实现可覆盖同一方法以优化增长。

### 15.4 用标准 `alloc::vec::Vec` 实现内部元数据

这会把 Rust `alloc` 与默认全局分配域带入生产依赖闭包，与项目目标冲突。raw guards 与 Vec 自身管理 metadata，不经全局堆。

### 15.5 facade 默认启用完整 bootstrap

这会使只需要 Core 的用户也依赖集合和 source crate，并模糊选择 allocator 的责任。默认空 feature 使依赖关系显式。

## 16. 已决事项与明确延期

M1 的以下事项已由本 RFC 定案，不再阻止实施：

1. **Extent 身份：** 不增加公开来源 generation、ID 或 opaque token。`Extent` 不可复制，source 的正确归属与生命周期由 unsafe 实现契约承担；来源如有诊断或内部 bookkeeping 需要，可使用私有 token。
2. **Arena 重置：** 不提供 checkpoint、回滚 offset 或 generation API。唯一重置入口是 `try_reset(&mut self)`，仅当追踪到的活块数为零时成功。这个运行时计数补足借用检查无法覆盖的 `mem::forget` 情况；它不运行析构，也不扫描内存。
3. **Raw helper 包边界：** 早期 M1 将共享实现放在独立 `allocx-raw` package，以满足下游 collection 的 Cargo 发布依赖。后续跨 crate contract 方案将 `BlockGuard`、`InitGuard` 和 `RawBuffer` 整体迁入 `allocx-core`，作为正式公共 API 并从 Core 根导出；`allocx-raw` 已从 workspace、依赖图和后续发布中退役，不保留 shim。已发布的历史 registry 版本不受影响。迁移前的 doc-hidden 路径不属于受支持应用 API，调用者应改从 `allocx-core` 导入。
4. **Vec 析构 panic：** 在 unwind 下，已开始析构的元素不重试，未处理元素允许泄漏；`Vec::drop` unwind 时 raw-buffer owner 仍释放 backing block 恰好一次，`clear`/`truncate` unwind 时 Vec 保持有效且继续持有该 block。`panic = "abort"` 只保证进程终止，不承诺后续清理。实现必须让字段 drop glue 或等价 guard 落实该保证。

以下能力明确不属于 M1，应由独立后续 RFC 根据具体消费者设计：多 extent arena 的获取失败和 metadata 布局、arena `Trim`、scoped checkpoint、动态 extent registry，以及更广泛的 OS/VM 来源（M4 方案见 [RFC 0005](RFC-0005-advanced.md)）。它们不得改变 M1 单 extent、无隐式 fallback 和 fallible-first 的既定语义。

## 17. 参考

- [RFC 0000: allocx — Composable Memory Allocation Framework](RFC-0000-allocx.md)
- [RFC 0001: Core — Workspace, Allocation Contracts, Safety, and Testkit](RFC-0001-core.md)
- [RFC 0003: Collections — Owned Containers, Strings, and Shared Pointers](RFC-0003-collections.md)
- [Core allocation contracts](../safety/core-allocation-contracts.md)
- [Unsafe review checklist](../safety/unsafe-review-checklist.md)
