# RFC 0001: Core — Workspace, Allocation Contracts, Safety, and Testkit

- **Feature Name:** `allocx_core`
- **Status:** Implemented (M0)
- **RFC:** 0001
- **Created:** 2026-12-01
- **MSRV:** Rust 1.100.1 (stable)
- **Edition:** 2024
- **Tracking Issue:** TBD
- **Depends on:** [RFC 0000: allocx](RFC-0000-allocx.md)
- **Scope:** Initial Cargo workspace, `allocx-core` public contracts, unsafe documentation, and `allocx-testkit`

> 本 RFC 是独立第三方 Rust 项目的规范，不是 Rust 官方 RFC。文中的 MUST、MUST NOT、SHOULD、SHOULD NOT 和 MAY 分别表示强制要求、禁止、建议、反建议及可选行为。M0 的实现与验证状态见第 13 节；其通过验收不构成 unsafe 契约的形式化证明。

## 目录

- [1. Summary and relationship to RFC 0000](#1-summary-and-relationship-to-rfc-0000)
- [2. Goals and non-goals](#2-goals-and-non-goals)
- [3. Workspace and crate boundaries](#3-workspace-and-crate-boundaries)
- [4. Core compatibility and dependency rules](#4-core-compatibility-and-dependency-rules)
- [5. Request and error model](#5-request-and-error-model)
- [6. Allocation capability traits](#6-allocation-capability-traits)
- [7. Unsafe contract documentation](#7-unsafe-contract-documentation)
- [8. `allocx-testkit`](#8-allocx-testkit)
- [9. Security model and resource limits](#9-security-model-and-resource-limits)
- [10. Verification and release gates](#10-verification-and-release-gates)
- [11. Compatibility and versioning](#11-compatibility-and-versioning)
- [12. Drawbacks and alternatives](#12-drawbacks-and-alternatives)
- [13. Implementation plan and acceptance criteria](#13-implementation-plan-and-acceptance-criteria)
- [14. Unresolved questions](#14-unresolved-questions)

## 1. Summary and relationship to RFC 0000

RFC 0000 定义了整体 `allocx` 分配与集合框架。本 RFC 将其 M0 交付物整理为可评审的 Core 规范，明确工作区结构、`AllocRequest`、分配错误、必需及可选能力 trait、unsafe 文档要求，以及可复用 testkit。

初始工作区只包含 `allocx-core` 和不发布的测试专用包 `allocx-testkit`。RFC 0000 路线图中的其他 crate 属于后续阶段的规划成员，不要求出现在 M0 代码树中。生产消费者直接依赖 `allocx-core`，MUST NOT 依赖 `allocx-testkit`。

后续 M1 的 bootstrap 边界见 [RFC 0002](RFC-0002-bootstrap.md)。该 RFC 保留本 Core request/error 与 unsafe 能力契约，并要求 Core 为被集合按值持有的 `&A` 提供同域 `Allocate`/`Release` 转发实现；该转发是 M1 增量，不属于当前 M0 验收状态。

若本 RFC 获接受，其中 Core 与 testkit 的定义即为相应 API 的依据。RFC 0000 继续规定内存来源、分配引擎、包装器、集合和 facade 的整体架构。在获接受前，两份 RFC 均为草案，不能据此推断实现或验证已经完成。

Core 的主要决策如下：

1. 使用 `core::alloc::Layout`，并以字段私有、仅表示非零大小的 `AllocRequest` 作为字节分配输入。
2. `Allocate` 和 `Release` 由 unsafe impl 实现；常规分配可失败，`Release` 按契约不得分配或 unwind。
3. `Release` 提供统一的 `try_resize` 入口及 allocate–copy–release 默认实现，allocator 可覆盖该完整操作；`InPlaceResize`、`Trim` 和 `Inspect` 保持独立可选能力。`Zeroed` 是基于 `Allocate` 的安全 helper trait，自动适用于所有 allocator，不增加实现义务。
4. 生产版 `allocx-core` 使用 `no_std`，不依赖第三方 crate、不启用默认 feature，也不依赖 Rust 的 `alloc` crate。
5. 测试辅助工具放在可使用 `std`、但不可发布的独立工作区包中；不通过生产 crate 的 feature 引入测试支持。
6. unsafe 契约既写在对应 API 附近，也写入版本控制的安全文档，便于使用者和实现者查阅。
7. M0 不提供 Rust 标准 allocator API 的适配器或互操作实现；未来若有需求，须由单独 RFC 定义边界和分配域规则。

## 2. Goals and non-goals

### 2.1 Goals

- 定义集合和独立后端都能使用的最小分配契约。
- 明确布局有效性、零大小请求、分配失败、所有权、释放和 resize 语义。
- 允许 allocator 只实现其确实能够保证的能力。
- 规定支持各 crate 独立构建的工作区结构，并阻止测试依赖进入生产依赖闭包。
- 提供可重复运行的契约测试、故障注入、trace 和模型工具，不要求生产 crate 采用特定测试框架。
- 明确每个 unsafe 边界所需的安全假设与评审材料。

### 2.2 Non-goals

- 本 RFC 不实现具体 allocator、内存来源、集合、全局 allocator 或平台后端。
- 本 RFC 不保证任意 Rust 代码都不会 panic，不保证进程总能从系统 OOM 恢复，也不保证逻辑释放会把内存返还给操作系统。
- 本 RFC 不把违反 unsafe 前置条件的调用当作普通负向测试。重复释放或访问已释放内存的测试本身可能触发未定义行为。
- 本 RFC 不定义稳定 Rust ABI 或默认 allocator，也不实现与 `core::alloc::Allocator` 的互操作：allocx allocator 不实现标准 `Allocator`，标准 `Allocator` 也不能直接作为 allocx 的 `Allocate`/`Release` 使用。
- 除共享 Core 边界外，本 RFC 不规定 `Vec`、B-tree、arena、配额、路由或同步包装器的算法及公共 API。

## 3. Workspace and crate boundaries

### 3.1 M0 workspace manifest

初始工作区使用 Cargo resolver 3，并显式列出成员。MUST NOT 使用宽泛的 `crates/*` 成员匹配规则，以免把未发布的实验 crate 或测试 fixture 意外纳入工作区。

```toml
[workspace]
resolver = "3"
members = [
    "crates/allocx-core",
    "crates/allocx-testkit",
]
default-members = [
    "crates/allocx-core",
    "crates/allocx-testkit",
]

[workspace.package]
version = "0.2.0"
edition = "2024"
rust-version = "1.100.1"
license = "MIT OR Apache-2.0"

[workspace.dependencies]
allocx-core = { path = "crates/allocx-core", version = "0.2.0", default-features = false }

[workspace.lints.clippy]
unwrap_used = "deny"
todo = "deny"
unimplemented = "deny"
unreachable = "deny"
panic_in_result_fn = "deny"
```

各 package 继承工作区元数据和 Clippy lint。每个工作区 package MUST 在 manifest 顶层 `[lints]` 表中设置 `workspace = true`，使这些拒绝规则覆盖库、二进制、示例、测试和基准 target。实现不得通过 `#[allow]`、`#[expect]` 或其他 lint 级例外绕过规则；需要处理可能失败或越界的情况时，应改用显式分支、checked arithmetic 和安全访问 API。应用可自行拒绝索引与切片语法：

```toml
[lints.clippy]
indexing_slicing = "deny"
```

该配置须位于应用 crate，才能检查经依赖类型解引用后调用的切片 API。Clippy 命令仍使用 `-D warnings`，将其他警告也作为 CI 失败处理。`rust-toolchain.toml` 固定用于验证 MSRV 的 CI 工具链，CI 还应检查声明的 Rust 1.100 版本线中最新可用的 patch 版本及当前 stable。

### 3.2 Initial package responsibilities

| Package | 是否发布 | 运行时依赖 | 职责 |
| --- | --- | --- | --- |
| `allocx-core` | 评审后发布 | 仅 Rust `core` | 请求、错误、分配与可选能力 trait、raw storage ownership helpers，以及对应 API 文档 |
| `allocx-testkit` | 否（`publish = false`） | `allocx-core`；测试代码可使用 `std` | 可复用 allocator fixture、契约测试运行器、故障注入、trace 记录和参考模型 |

`allocx-testkit` 是普通工作区 package，因此多个 crate 可以把它作为 `dev-dependency`。它不是任何生产 package 的普通依赖。`publish = false` 设置、package 命名和依赖方向共同构成这条边界；仅靠 `cfg(test)` 不足以在工作区内保证隔离。

### 3.3 Workspace layout

```text
allocx/
├── Cargo.toml
├── rust-toolchain.toml
├── docs/
│   ├── rfcs/
│   │   ├── RFC-0000-allocx.md
│   │   └── RFC-0001-core.md
│   └── safety/
│       ├── README.md
│       ├── core-allocation-contracts.md
│       └── unsafe-review-checklist.md
├── crates/
│   ├── allocx-core/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── contracts.rs
│   │       └── ownership.rs
│   └── allocx-testkit/
│       ├── Cargo.toml
│       └── src/
│           ├── lib.rs
│           ├── capabilities.rs
│           ├── conformance.rs
│           ├── fault.rs
│           ├── model.rs
│           └── trace.rs
└── tests/
    ├── core-raw-contract/
    ├── no-alloc-link/
    └── compile-fail/
```

安全文档属于持续维护的项目文档，不表示存在形式化证明。实现期间可以调整源码模块的具体拆分，但公共路径和依赖方向必须保持稳定。

Rust 源码 MUST 使用 Rust 2018+ 的 `name.rs` 和 `name/child.rs` 模块布局；禁止使用 `mod.rs`。子模块默认私有，公共 API 从 crate 根重新导出，子模块不得反向访问父模块的私有实现状态。格式化后，每个源码子模块 MUST 满足仓库有效代码行数范围（70–800 ELOC；不计空行、注释和测试作用域）。Core 的 request/error/trait 放在 `contracts.rs`；`BlockGuard`、`InitGuard` 和 `RawBuffer` 放在 `ownership.rs`，并只从 Core 根导出。Testkit 按 conformance、可选能力、故障注入、模型 allocator 和 trace 分成独立模块，各模块都达到相同的行数下限。Import 放在其作用域顶部，类型声明先于使用，模块声明位于 import 之前。实现子模块中的公共功能通过公共类型或 trait 的关联方法暴露。

### 3.4 Dependency direction

```mermaid
flowchart LR
    Testkit[allocx-testkit] --> Core[allocx-core]
    Consumer[future production crates] --> Core
    Facade[future allocx facade] --> Core
```

`allocx-core` MUST NOT 反向依赖 testkit 或未来的消费者 crate。未来 package 只能将 `allocx-testkit` 作为 dev-dependency 使用。Testkit 可使用 `std`、`alloc` 和仅用于测试的支持 crate；这不代表生产 package 可以使用这些依赖。

### 3.5 Core package manifest and crate root

```toml
[package]
name = "allocx-core"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true

[dependencies]

[features]
default = []

[lints]
workspace = true
```

该 package 没有生产依赖。`src/lib.rs` 使用 `#![no_std]`，声明私有模块，并重新导出获准的公共 API。它 MUST 包含 `#![deny(unsafe_op_in_unsafe_fn)]`；不得通过 `allow` 或 `expect` 抑制 lint。Core 不提供 `std`、`test-utils` 或 panic 便利 API feature。

Testkit manifest 继承相同的 package 元数据，并显式声明到 Core 的依赖：

```toml
[package]
name = "allocx-testkit"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
publish = false

[dependencies]
allocx-core.workspace = true

[lints]
workspace = true
```

## 4. Core compatibility and dependency rules

`allocx-core` MUST 在声明的 MSRV 和 2024 edition 上编译，且只能使用该 MSRV 已提供的 stable 语言与库功能。它 MUST NOT 导入 `std`、`alloc`、`System`、`GlobalAlloc` 或标准 `Allocator` trait。它 MAY 导入 `core::alloc::Layout`、`core::ptr::NonNull` 和其他 `core` API。

Core 公共类型和错误构造符合 `no_std`，不使用隐式或全局堆。显式的 `try_allocate` 操作本身就是请求分配内存。错误值为固定大小，不拥有字符串或集合。生产依赖闭包之外的文档、测试和构建工具可以使用标准库。

所有 Core trait 默认使用静态分发，并避免泛型方法；在满足对象安全条件时，所需分配 trait 可以通过 `dyn` 使用。动态分发是可选项，不会引入运行时元数据或默认全局分配域。

## 5. Request and error model

### 5.1 `AllocRequest`

`Layout` 是字节大小和对齐方式的标准描述。`AllocRequest` 只表示非零请求，并将字段设为私有，避免调用方用 struct literal 构造无效值。

```rust
use core::alloc::Layout;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AllocRequest {
    layout: Layout,
}

impl AllocRequest {
    pub fn try_new(layout: Layout) -> Result<Self, AllocRequestError>;
    pub const fn layout(&self) -> &Layout;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AllocRequestError {
    ZeroSize,
}
```

`Layout` 已验证对齐值是 2 的幂且大小不超过可表示上限。`try_new` MUST 拒绝 `layout.size() == 0`；不必重复 `Layout` 已保证的检查。零大小值由具备类型信息的消费者处理，不传给字节 allocator。消费者在计算容量、头部、padding 或组合布局时 MUST 使用 checked arithmetic，即使各个 `Layout` 单独有效也不例外。

如果后端无法提供某个有效请求所需的大小或对齐方式，allocator 可以拒绝请求，并通过 `AllocError::UnsupportedLayout` 报告。它 MUST NOT 降低对齐要求或少给字节来变更请求含义。

### 5.2 `AllocError`

```rust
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

pub struct ErrorFlags(u16);
pub struct BackendDomain(u8);
pub struct BackendError { domain: BackendDomain, code: i32 }
pub struct ErrorCause {
    kind: AllocErrorKind,
    backend: Option<BackendError>,
}
pub struct AllocError {
    first: ErrorCause,
    final_cause: ErrorCause,
    flags: ErrorFlags,
    failure_count: u16,
    context_truncated: bool,
}
```

- `AllocErrorKind` 表示最终 cause 的类别。`Exhausted` 表示当前可用资源不足；`UnsupportedLayout` 表示有效布局不属于实例支持范围；`QuotaExceeded` 表示显式策略上限拒绝；`MetadataExhausted` 表示必需 bookkeeping 资源不可用；`WouldBlock` 表示非阻塞操作未修改分配状态；`CorruptState` 表示检测到无法安全继续的内部不一致；`Backend` 表示没有更精确类别的后端失败。
- `AllocError` 的字段私有，保持 `Copy`、`Debug`、`Eq`、`PartialEq` 和固定大小。具名构造器创建普通类别；Backend 构造要求 `BackendDomain` 与 `i32` code，因此不能产生缺少 payload 的 Backend 或带 payload 的其他类别。
- `ErrorFlags` 是 Core 自有的 `u16` 类别集合。`contains`、`union`、`bits` 不分配；重复出现的同类错误仅占一位。flags 汇总类别，不表达顺序、重复次数或完整错误树。
- 单个直接错误的首末 cause 相同、失败数为 1、flags 仅含该类别。`kind()` 等于 `final_cause().kind()`；`later.with_prior(earlier)` 保留 earlier 的首 cause 与 later 的末 cause、合并 flags，并对 `failure_count` 饱和相加。原因数大于 2、输入已截断或计数饱和时，`context_truncated()` 为 true。
- `ErrorCause` 仅公开类别和可选 backend payload 访问器。`BackendError` 保留 namespace 与 code；`BackendDomain` 预定义 `UNKNOWN`、`POSIX_ERRNO`、`WINDOWS_LAST_ERROR`、`WASI_ERRNO`，并只接受 `128..=255` 的自定义域。自定义域不使用全局注册表，也不构成 OS ABI 或跨版本稳定性承诺。
- Backend code 不得编码指针、秘密信息或无界文本。`Display` 仅用于诊断，格式化不分配且文本不稳定。

`AllocErrorKind` 标记为 `#[non_exhaustive]`；调用方对 kind 做 enum match 时 MUST 包含通配分支。数值和 Rust 内存表示均不构成 ABI。Core 不根据目标平台猜测 Backend domain，也不定义 code 的通用转换。

`CorruptState` 保留为通用错误，用于报告实现检测到、且无法安全继续的内部状态不一致。返回该错误不得撤销此前成功返回的活块，也不得改变该次操作应保留的输入所有权。实现可以将受影响的分配域标记为 poisoned，并对之后依赖损坏元数据的操作继续返回 `CorruptState`。实现 MUST NOT 通过 unchecked 指针操作或未定义行为来恢复；若无法安全回收某个块，允许隔离并泄漏该块。实现仍须安全处理有效活块的释放请求，不能因 poison 状态 unwind 或使其他活块失效。

### 5.3 Consumer capacity errors

`ReserveError` 是集合和具备类型信息的 owner 使用的错误包装类型。它放在 Core 中，使不同消费者都能区分算术溢出和 allocator 拒绝。

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ReserveError {
    CapacityOverflow,
    Alloc(AllocError),
}
```

`AllocRequestError`、`AllocError` 和 `ReserveError` 实现 `core::fmt::Display` 及 `core::error::Error`。`ReserveError` 还实现 `From<AllocError>`，无损转换为 `ReserveError::Alloc`。这些实现 MUST 不分配内存，格式化输出 MUST NOT 包含后端指针或 payload 数据。

`CapacityOverflow` 表示有类型的操作无法表示请求的元素数量或字节布局。`Alloc(error)` 保留分配失败信息，不分配错误字符串。集合专用错误可以包装 `ReserveError` 并返还尚未消费的输入值；此类泛型拥有型错误留在集合 crate 中。

Core 错误本身不表示操作具有事务性。每个方法都必须独立说明状态保证。操作报告常规资源错误时，其文档 MUST 明确指出哪些原有状态和输入所有权得到保留。

## 6. Allocation capability traits

### 6.1 Required capabilities: `Allocate` and `Release`

```rust
use core::ptr::NonNull;

/// # Safety
/// Implementations must uphold the allocation postconditions and invariants
/// C1–C4, C7, C10, and C11 for every successful and failed operation.
pub unsafe trait Allocate {
    fn try_allocate(&self, request: AllocRequest)
        -> Result<NonNull<u8>, AllocError>;
}

/// # Safety
/// Implementations must preserve allocation-domain identity and uphold C5–C6
/// for every block returned by this allocation domain.
pub unsafe trait Release: Allocate {
    /// # Safety
    /// The pointer must be a live allocation returned by this same allocation
    /// domain for exactly `request`; the caller must own it uniquely, with no
    /// live reference or concurrent access to any byte in the allocation.
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest);
}
```

这两个 trait 都必须以 unsafe impl 实现，因为实现错误可能使安全消费者持有的指针失效并导致未定义行为。调用 `try_allocate` 是安全的：它返回 raw pointer，而安全 Rust 不允许在没有 unsafe 操作的情况下解引用该指针。返回 `Err` 时 MUST 保持所有已有活分配有效，也 MUST NOT 留下没有 owner 的新活块。

成功时，`try_allocate` MUST 返回非空且 provenance 有效的指针；指针须满足 `request.layout().align()` 对齐，覆盖至少 `request.layout().size()` 个可写字节，并且与同一分配域中其他活分配不重叠。除非方法明确承诺，否则字节均未初始化。移动 allocator handle MUST NOT 使活分配失效；存储位置敏感的实现必须使用稳定 owner 或 pinned 表示。只有在释放、合法 resize，或所有使用者都停止访问后销毁分配域时，该分配才失效。

`Release::release` 结束调用方对一个活块的逻辑所有权。它 MUST 匹配原分配域、指针和请求；MUST NOT unwind、分配新内存或使其他活块失效。它可以保留或缓存物理内存，但不表示会把内存返还给操作系统。`release` 本身没有可恢复错误通道；需要执行可能失败的物理回收时，必须推迟到 `Trim` 等单独记录契约的操作中。

分配域由具体 allocator 实例及其实现明确定义的共享底层域构成。`Clone`、指针相等或 `PartialEq` 相等都不能证明两个 allocator 值可以交叉释放彼此的分配。转发分配和释放的包装器 MUST 保留原始路由和所有权身份。

由于方法接收者是 `&self`，实现了 `Sync` 的 allocator MUST 在通过共享引用并发调用方法时保持内存安全。`Allocate` 和 `Release` 本身不要求 `Send` 或 `Sync`；这些 auto trait 由实现类型的字段和实现方式决定。

### 6.2 Unified `Release` resize

`ResizeRange` is a public plain data type. Its `source_offset`, `destination_offset`, and `len` fields are byte counts relative to the old and new allocation starts. Zero-length ranges are permitted. The type does not own or interpret the bytes.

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
```

`try_resize` is a complete fallible operation, not a capability probe. Its default implementation invokes `try_resize_via_allocate_copy_release`; overriding allocators may provide a faster implementation without changing collection bounds. The helper validates checked range endpoints, request bounds, and pairwise non-overlap before allocating. It then calls this same receiver's `try_allocate(new)`, copies the ranges into the disjoint replacement, releases the old pointer with the exact `old` request, and returns the replacement. It does not allocate range metadata, call `try_resize` recursively, or reinterpret allocation errors.

The unsafe caller supplies the unique live owner in the same allocation domain for exactly `old`, with no live references or concurrent access. Ranges must describe every initialized value to preserve as complete byte representations; source ranges and destination ranges must each be pairwise disjoint. All offsets and element-to-byte calculations use checked arithmetic. Destination addresses must satisfy the carried types' alignment and validity requirements. Padding and other uninitialized bytes are opaque memory copied as part of an object's complete representation; the helper does not treat them as initialized `u8` or validate Rust values. An initialized value omitted from the ranges remains the caller's responsibility.

On success, the returned pointer satisfies `new` in size, alignment, and provenance, and every destination range equals the corresponding source bytes as they existed at call entry. A fast implementation returning the same address must preserve simultaneous-mapping semantics when physical source and destination regions overlap; if it cannot prove that, it must use the disjoint helper. Storage outside the mapped ranges is uninitialized. On every `Err`, the old pointer, exact request, all bytes, and unique owner remain unchanged, and no new block is ownerless. The helper returns `try_allocate(new)` errors unchanged and releases the old block exactly once only after every copy has completed.

An implementation may use a private fast-path rejection signal to choose the helper only after determining that the mapping is unsupported and before changing the old owner. A real resource error from the complete fast operation is terminal. Wrappers MUST NOT catch an inner `UnsupportedLayout` and retry through the helper: it may be the final allocation error. A wrapper either checks route/owner/range compatibility before calling the inner operation and invokes its own helper at its boundary, or forwards the full operation and returns its error unchanged. `AllocError` and its `ErrorFlags` preserve the final failure summary; helpers do not hide earlier quota, fault-injection, backend, or diagnostic causes by retrying.

`Vec`, `String`, and `BinaryHeap` pass a single `0 → 0` prefix range whose byte length is the checked initialized element count times `size_of::<T>()`. `VecDeque` passes up to two ranges mapping its logical circular sequence into a contiguous destination prefix. Ordinary collection growth therefore uses the same `Release` method for default and optimized allocators.

### 6.3 Optional `InPlaceResize`

```rust
/// # Safety
/// Implementations must uphold C2–C5, C7–C8, C10, and C11 while preserving the
/// address and provenance on success.
pub unsafe trait InPlaceResize: Release {
    /// # Safety
    /// `ptr` must be uniquely owned, live in this allocation domain, and
    /// associated with the exact original `old` request.
    unsafe fn try_resize_in_place(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError>;
}
```

成功时保持地址和 provenance 不变，并保证新请求范围在新对齐条件下可访问。已初始化前缀保持不变，扩大的尾部保持未初始化。失败时保留旧分配及其全部内容。实现 MUST NOT 通过移动分配并隐藏新指针来伪装满足此 trait。

### 6.4 Optional `Trim` and `Inspect`

```rust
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

/// # Safety
/// Implementations must uphold invariant C9 and preserve all live blocks while
/// reclaiming storage.
pub unsafe trait Trim: Release {
    fn try_trim(&mut self, target_bytes: usize)
        -> Result<TrimReport, TrimError>;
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectNodeIndex(usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectNode {
    component: &'static str,
    instance_index: Option<usize>,
    parent: Option<InspectNodeIndex>,
    stats: MemoryStats,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectCounter {
    node: InspectNodeIndex,
    instance_index: Option<usize>,
    name: &'static str,
    value: usize,
    saturated: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectCounterSpec {
    instance_index: Option<usize>,
    name: &'static str,
    value: usize,
    saturated: bool,
}
impl InspectCounterSpec {
    pub const fn new(
        instance_index: Option<usize>,
        name: &'static str,
        value: usize,
        saturated: bool,
    ) -> Self;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InspectReport {
    nodes_written: usize,
    counters_written: usize,
    nodes_truncated: bool,
    counters_truncated: bool,
}

pub struct InspectOutput<'a> {
    nodes: &'a mut [Option<InspectNode>],
    counters: &'a mut [Option<InspectCounter>],
}

impl<'a> InspectOutput<'a> {
    pub fn new(
        nodes: &'a mut [Option<InspectNode>],
        counters: &'a mut [Option<InspectCounter>],
    ) -> Result<Self, InspectOutputError>;

    pub fn capture<A: Inspect + ?Sized>(&mut self, allocator: &A) -> InspectReport;
    pub fn push_counter(
        &mut self,
        node: InspectNodeIndex,
        name: &'static str,
        value: usize,
        saturated: bool,
    ) -> bool;
    pub fn push_indexed_counter(
        &mut self,
        node: InspectNodeIndex,
        counter: InspectCounterSpec,
    ) -> bool;
}

pub trait Inspect {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>);
}
```

`Trim` 必须以 unsafe impl 实现，因为有活分配的 raw pointer 存在时，它仍可能修改分配域。它只能回收不含活分配的内存，并 MUST 保持每个活块、其对齐及 provenance 不变。目标为零时不执行操作。受后端粒度限制，实际回收量可以低于目标。`bytes_released` 表示已返还给下一层 source 的字节数，不是返还给 OS 的字节数。部分完成后失败时，`TrimError::completed` 报告已完成的工作量。

`Inspect` 只用于观察状态。root 调用从 `parent = None` 开始；wrapper 先追加自己的 node，再将该 index 传给可观察的 inner subtree。写入只追加，不清空输出中已存在的记录；调用方可用同一个 `InspectOutput` 连续捕获多个 root。Core 不分配内存，也不调用 visitor 或用户回调。节点 tag、counter name 必须是静态、带 crate 命名空间的标识；instance index 区分相对 parent 重复出现的 class/backend。输出不使用 RTTI、动态字符串、全局 registry 或地址推导 domain ID。

实现 MUST 按各自并发模型同步读取。每个 node 的 `MemoryStats` 要么精确，要么用 `None` 表示未知；不得把估值伪装成精确值。基础字段按组件自己的同步契约读取。标有 `Independent` 的字段（例如 ThreadCache 的 class 计数）只保证独立读，节点内也不能推定联合快照；独立锁保护的子树可以来自不同瞬间。除非一个外层同步组件覆盖整条组合链的操作与 Inspect 写入，否则不得声称整树处于同一原子时刻。祖先与后代可观察同一物理内存，Core 不求全树总和或跨节点 owner 去重。

节点与 extension counter 使用分开的、调用方提供的有界缓冲。安全 API 只读取已经写入的 `Option` 记录，不要求调用方使用 unsafe。节点缓冲不足时停止该树剩余 node 写入并置 `nodes_truncated`；已有 node 构成合法前缀，parent 必须指向同一输出中更早写入的 node。counter 缓冲不足单独置 `counters_truncated`，不丢弃 nodes、不伪造统计值。report 给出累计写入的 node/counter 数与各自截断状态。

计数饱和时精确计数使用 `usize::MAX` 并设置对应饱和标记，不得回绕并影响 allocator 行为。具名扩展 counter 与 Core 字段分开；Core `failed_requests` 只表示失败的 allocation 请求，不包括 resize、trim 或 cache miss。

**可选第三轨（`inspect-ext`）。** `InspectOutput::new` 和 `InspectReport` 不改义；通过 `InspectOutput::with_diagnostics(nodes, counters, detail, request)` 附加一块初始全 `None` 的 `[Option<Diagnostic>]`。三个写位置独立，节点必须先存在，父索引仍是同次输出的局部坐标。丢失节点时停止该子树，不能先写诊断再回补节点。连续 `capture` 共用同一个节点空间和剩余预算；`diagnostics()` 只暴露已发布前缀，`diagnostic_report()` 单独报告写入量、截断、已发布饱和位、扫描收费与拒绝数。

- `MetricDef::new(name, revision, MetricShape::new(kind, unit, axis, period))` 可作静态初始化，原六参数和可写字段改为具名只读访问器；下游 `diagnostic_metrics!` 调用语法不变。`MetricDef` 用 `crate::field`、revision、kind、unit、axis、period 定义静态协议；改语义必须换名或升 revision。`DiagnosticRequest::cheap()` 不授权结构扫描。`selected` 最多 32 个不同描述符（每名至多 96 字节），`with_alignments` 最多 8 个不重复的二次幂字节值且只供显式选择使用。空选择不同于 cheap。描述符不使用地址作身份。
- `Reading` 区分 `Exact`、`Bounds`、`LowerBound`、带方法的 `Estimate`、`Saturated` 和附原因的 `Unavailable`。到达 MAX 不等于溢出，已知溢出读作饱和值 MAX；仅知旧粘性位且不能归因时只给下界。`Coverage::Sample` 另记取样数、可选人群数和方法。`Window::Node` 表示受本节点保护的状态，`Independent` 是各自读，`Batch` 是显式调用形成的一批观测。缺记录不等于 0；缺分母、混合窗口、截断或饱和时不报告精确比例。
- `prepare` 验证选择、节点和容量，在扫描前预扣逻辑工作量。`Cost::Unbounded` 或余额不足写一条 `ScanDenied`，不发布部分结果。`Batch::write`、`counts` 对整个向量校验长度、维度、严格递增索引和覆盖后一次性发布。错误、遗忘或放弃预约只会留下截断和可能已花掉的预算；不依赖析构收尾。直方图按完整向量提交，缓存 class 按整类预检；若别的家族装得下仍可继续。
- 内置锁用 `inspect_protected` 传递嵌套的 fast-only 约束；持锁不能用更大的预算恢复扫描权限。第三方同步包装器也必须使用此入口或等效约束。预算不含旧接口的锁等待、固定字段、第三方实现及显式采样，不是时间上限。导出不能重跑 Hash/Eq、读取客户块、调用系统查询、重试业务操作或触发额外回收。


| 统计项 | 含义 |
| --- | --- |
| `live_requested_bytes` | 当前活块请求大小之和，不计后端取整增加的空间 |
| `live_blocks` | 当前活块数量 |
| `retained_bytes` | allocator 保留的字节数；可测量时包括可复用空闲块 |
| `source_reserved_bytes` | 适用时，向下一层 source 预留的虚拟地址空间 |
| `source_committed_bytes` | 适用时，已提交或驻留的 source 字节数 |
| `peak_live_bytes` | 观测到的活跃请求字节总数峰值 |
| `failed_requests` | 如果实现计数，则为失败分配请求的数量 |

不适用或无法测量的计数返回 `None`；实现不得用零代替未知数据。

`Reset` 刻意不作为通用 Core 能力。region 的安全 reset 属于其 owner，并要求独占访问及相应生命周期模型，以阻止安全引用越过 reset 存活。无法通过类型系统证明这一点的强制 reset API 必须是 unsafe，并放在 region crate 中。

Core 提供自动适用于所有 `Allocate` 实现的安全 `Zeroed` helper：

```rust
pub trait Zeroed: Allocate {
    fn try_allocate_zeroed(&self, request: AllocRequest)
        -> Result<NonNull<u8>, AllocError>;
}
```

该 helper 先调用 `try_allocate`，再将请求的字节范围置零。它不要求底层 allocator 返回零字节，也不表示任意 Rust `T` 都有有效的全零位模式。

M0 的 `allocx-core` 公共 API MUST 包含 `Release::try_resize` 及其 allocate–copy–release 默认 helper、`InPlaceResize`、`Trim` 和 `Inspect`，并以各自契约作为 v0.1 基线。默认 resize 不增加 allocator 实现者需编写的方法；覆盖该入口的实现者须履行完整的 ranges、owner 和失败原子性后置条件。`InPlaceResize`、`Trim` 和 `Inspect` 不增加 `Allocate`/`Release` 实现义务。`Zeroed` 是由 `Allocate` 组合得到的安全 helper，不是后端可选能力。Core 还提供第 6.6 节定义的 `BlockGuard`、`InitGuard` 和 `RawBuffer`，作为跨 crate 的 raw ownership API；它们只使用 `core`，不依赖具体集合或 allocator 策略。

### 6.5 Capability composition

实现 `Allocate` 不代表实现了 `Release`；每个 `Release` 实现都带有可调用的 `try_resize` 默认操作，但不因此承诺原地调整、trim、reset、后端直接提供清零分配、线程安全或物理回收。优化实现覆盖 `Release::try_resize`，并承担同一完整 ranges 契约。Core 的 `Zeroed` helper 对所有 `Allocate` 可用，并在返回成功前显式清零请求范围。包装器 MUST 只转发或覆盖自己能够完整维持其后置条件的操作。

Core trait MUST NOT 要求 `Clone`、`Default`、`'static`、`Send`、`Sync` 或关联错误类型。高层操作如需这些性质，应在局部声明相应 bound。`&A` 与 `&mut A` 的 `Release` 转发必须将完整 `try_resize` 请求转发到同一 inner 实例，使借用 wrapper 能使用 inner 的覆盖实现；集合不需要额外的 resize trait bound。`InPlaceResize`、`Inspect` 按各自 trait 条件转发；`Trim` 仅由 `&mut A` 转发，因为它需要独占访问。转发必须始终指向同一分配域，并原样保留 pointer、request、ranges、错误、失败状态及安全前置条件。

RFC 0002 的 `&A` `Allocate + Release` 转发是该能力的一个子集；Core 还为 `&mut A` 提供对应转发，并为每种 optional capability 单独检查 inner trait bound。引用转发不要求 `A: Clone`，也不让共享 `&A` 获得 `Trim`。

0.3 另导出 [RFC 0008](RFC-0008-allocation-domain.md) 的 `Domain`、`DomainRef`、封闭的 `DomainMember`、`SameDomain` 与 `prove_same_domain`。只有锚点借用句柄及其引用保留证明能力，`dyn DomainMember` 允许动态分派；给句柄再包一层策略必须重新锚定。此能力不改变 `Release` 的虚表，不要求每个 allocator 实现新方法。

### 6.6 Raw ownership helpers

Core 根导出 `BlockGuard<'a, A: Release + ?Sized>`、`InitGuard<T>` 和 `RawBuffer<T, A: Release>`。这些类型是正式公共 API，字段私有，具有完整 rustdoc，不使用 `doc(hidden)`，且不由 facade 再导出。它们不增加 allocator trait bound 以外的实现义务，不依赖 `std`、Rust `alloc` 或测试工具。

- `BlockGuard::try_new` 以精确 `AllocRequest` 申请并独占持有一个来自该 allocator 实例的 block。allocation 失败时返回原错误且不创建 owner。`pointer()` 和 `request()` 只借用查看；armed guard 的析构对原 allocator 恰好 release 一次。`into_raw_parts()` 消耗 guard，是解除其 release 责任并转移指针和 request 的唯一方式。
- `InitGuard::new` 是 unsafe；调用者须提供对齐、有效、可写且独占的未初始化槽范围，并在 guard 生命周期内维持其有效性。容量为零时没有 slot 被访问，因而不要求 backing allocation。`try_push` 仅初始化下一个槽，容量不足时返还输入。`disarm` 转移已初始化前缀。析构先递减已初始化计数再调用用户析构；如果析构 panic，当前元素不会重试，未处理值可能泄漏。
- `RawBuffer::new` 产生无 byte allocation 的空 owner；ZST 的逻辑容量为 `usize::MAX`。非空、非 ZST 的 backing allocation 持有创建它的精确 request。`try_with_capacity_recovering_allocator` 在布局或分配失败时返还 allocator handle。`RawBuffer` 暴露容量、raw pointer 和 allocator 的共享访问，但不跟踪初始化长度，也不析构 `T`。
- `try_set_capacity` 和 `try_set_capacity_circular` 是 unsafe。调用者须准确标记 backing storage 中全部已初始化值的前缀或圆环区间，证明其唯一所有权、有效头部和调用期间无访问。新旧容量都非零时，RawBuffer 调用 allocator 的 `Release::try_resize`；连续存储传一个前缀 range，圆环存储传至多两个逻辑顺序 range。首次分配使用 `Allocate`，释放到零直接 `release`。操作只移动值，不运行析构；布局或分配失败保持原 buffer、request、指针和所有值不变。圆环版本在容量未改变时为 no-op，不线性化数据；成功后容器提交 `head = 0`。
- `RawBuffer` 的 `Send`/`Sync` 实现仅在 `T` 与 allocator handle 满足相应 `Send`/`Sync` bound 时成立，并保留原有 bounds。unsafe impl 必须说明 allocator 域随 handle 移动及共享访问的理由。

这些 helpers 只承载块所有权和逐步初始化事实，不把裸指针变成安全引用，也不维护集合长度、逻辑索引、类型不变量或 allocator 分配域之外的状态。每个 unsafe 条件按 C1–C11 标注；allocation 域与原 request、初始化/别名、失败原子性、析构 panic 和 owner 转移须在局部 rustdoc、共享安全文档及实现 SAFETY 注释中保持一致。

### 6.7 Admission does not grant ownership

`BudgetPort<K>` has a borrowing `Pending` implementing `BudgetHold`. The
sealed kinds Endpoint, Rebuild, Lease, Page, Metadata, Vm and Transaction identify
cuts, not release domains. An implementation grants the full checked
`BudgetCharge` or none. Its operations and destruction must not allocate,
unwind or run client callbacks. `Unmetered` is a zero-sized explicit opt-out.
Concrete limits, fixed owner slots and synchronization belong outside Core.

* C4–C6: a refused preflight changes no ownership. Dropping an unstarted hold
  cancels it. Before a possibly irreversible effect, `mark_started` makes
  abandonment isolate the entire amount instead. `settle(held, uncertain)`
  consumes the hold, returning only the proven unused remainder. This cannot
  roll back an OS effect or substitute for a live owner's C5 proof.
* C8–C10: prevalidate ranges, reserve before copying and retire the original
  only after handoff. Proven in-place growth and explicit replacement have
  different costs. No refund is justified by a timeout, a partial failure, a
  move of the handle or a matching address. Release, quarantine and resolution
  require exclusive authority for **those exact charges** in the original
  registration. Counter corruption closes admission, not mandatory cleanup.
* `BudgetError::Limit {cut, axis, requested, available}` describes the first
  failed preflight in the units of that axis; stage is the direct operation
  (allocate, rebuild, activate, etc.), not a shared last-error slot. Limit and
  Closed project to QuotaExceeded, slot exhaustion to MetadataExhausted,
  unsupported coverage to UnsupportedLayout, corruption to CorruptState. A
  detailed endpoint can distinguish its admission from a downstream error.
  Neither quota nor metadata failure is ordinary Exhausted.
* Verification uses the testkit's allocation faults plus per-owner admission,
  settlement, isolation, resolution and return events. At each event compare
  confirmed, pending and uncertain balances with the independent model;
  inspect attempted and successful peaks separately. No production trace is
  required. An unknown exact amount is not zero.

## 7. Unsafe contract documentation

### 7.1 Required documentation locations

安全契约必须以两种形式维护：

1. **API 附近的 rustdoc：** 每个公共 unsafe trait 和公共 unsafe 函数都必须有 `# Safety` 小节。unsafe trait 文档说明实现者义务；unsafe 方法文档说明调用者前置条件。每个 unsafe impl 附近都必须有 `SAFETY:` 说明。
2. **持续维护的安全文档：** `docs/safety/core-allocation-contracts.md` 通过示例说明共用不变量；`docs/safety/unsafe-review-checklist.md` 记录 unsafe 修改的评审问题。`docs/safety/README.md` 将这些文档链接到 Core API 和 RFC。

特定 API 的使用契约以对应 rustdoc 为准。安全文档阐释跨模块共用的模型；模型变化时必须同步更新。Checklist 不能取代代码评审，也不能取代某项 API 自己的 Safety 小节。

公共 raw ownership helpers 虽不属于 allocator 能力 trait，也受相同的文档要求约束。Safe 方法须描述容量、owner 与失败返回行为；unsafe 容量变更须逐项说明完整初始化范围、唯一所有权、别名、移动后状态和错误原子性。析构 panic 时剩余值可能泄漏这一结果必须明确，不得描述为仍会继续清理。

### 7.2 Core invariant identifiers

Core rustdoc 和安全评审使用稳定编号，以便实现注释和评审意见能够引用具体契约。

| 编号 | 不变量 |
| --- | --- |
| C1：请求 | 每个分配请求都有有效 `Layout` 且大小非零。指针运算前须检查大小、对齐、padding 和容量的算术运算。 |
| C2：活块 | 成功分配返回非空、对齐正确、provenance 有效的指针，并在整个存活期内覆盖请求的字节范围。 |
| C3：唯一性 | 同一分配域中的不同活分配不得重叠；活块不得再交给其他调用方。 |
| C4：失败 | 分配或 resize 失败后，所有此前分配仍有效，且没有新活块失去 owner。 |
| C5：所有权 | release 或 resize 使用稳定的同一分配域和当前精确请求，并要求唯一所有权、不存在活引用或访问。任何共享别名的安全操作不得改变活块的释放与 resize 路径。 |
| C6：释放 | 活块只释放一次；释放不得 unwind、分配内存或使其他活块失效。 |
| C7：初始化与别名 | 未初始化字节不得读取或作为已初始化值暴露；引用须满足 Rust 别名和生命周期规则。 |
| C8：Resize | 成功 resize 保留调用方声明的全部 byte range；失败时旧分配和内容保持完整。 |
| C9：Trim | 只回收不含活分配的存储，并保留所有活块。 |
| C10：并发 | 共享访问、内部可变性和同步机制防止数据竞争，并确保所有支持的交错执行均满足 C1–C9。 |
| C11：Provenance | 指针从有效来源指针派生；整数地址运算不得制造可解引用指针。 |

同域证明不证明块所有权。转交前必须以两个实际端点核对同域及精确请求，在独占借用内提交；完成后仅接收者负责释放。成功 resize 后新指针和新请求成为当前记录，失败时不得改变原记录。即使内层后端相同，也不能跳过路由、配额、缓存和统计。

Unsafe block MUST 附简洁的 `SAFETY:` 注释，列出相关不变量编号，并说明局部条件为何满足这些不变量。注释解释安全决策的依据，不可替代公共契约，也不得用作工作日志。

### 7.3 Review checklist

每个 unsafe 修改都须按以下问题评审：

- 是否保留精确分配域及原始请求；
- 指针来源、边界、对齐、provenance 和 checked arithmetic；
- 初始化状态，以及作为引用暴露的确切范围；
- 每次修改或释放时的独占所有权和别名情况；
- 部分初始化、panic/unwind 和清理行为；
- 分配失败的原子性及输入所有权；
- release/trim 是否可能分配、unwind 或使其他活块失效；
- 同步、重入、锁顺序和跨线程使用；
- 是否通过有效边界用例覆盖，同时避免触发未定义行为；
- 文档和不变量编号是否仍然准确。

不得使用宽泛的 `allow`、`expect` 或 lint 级例外来回避记录或解决 unsafe 问题。如果 lint 指出尚未解决的安全或正确性问题，应修复设计或收窄代码，直至解决根因。

## 8. `allocx-testkit`

### 8.1 Purpose and boundary

`allocx-testkit` 为 allocator 实现提供共用验证工具。它可以使用 `std`、标准集合、线程和拥有型测试数据。该 crate 不使用 `no_std`，不得成为生产 package 的依赖，也不发布。其行为和测试输出不属于生产 API 或 ABI。

Testkit 用于验证声明的契约，不能证明任意 unsafe 实现都是 sound。它 MUST 避免故意用外部指针、错误布局、过期指针或重复指针调用 `release`，因为这些违反调用方前置条件，可能触发未定义行为。此类误用应通过文档示例或编译期设计说明，不应成为可执行的契约测试。

### 8.2 Reusable fixture interface

契约运行器通过 fixture 创建 allocator，以便在全新状态下重复用例，并在不依赖具体后端的情况下测试移动 allocator handle。

```rust
use core::alloc::Layout;
use allocx_core::{AllocError, AllocRequest, Allocate, Release};

pub trait AllocatorFactory {
    type Allocator: Allocate + Release;

    fn create(&mut self) -> Result<Self::Allocator, AllocError>;
    fn supports(&self, layout: Layout) -> bool;
}

#[derive(Clone, Copy, Debug)]
pub struct ConformanceOptions {
    pub seed: u64,
    pub steps: usize,
    pub max_live_blocks: usize,
    pub max_request_size: usize,
    pub max_alignment: usize,
}

pub struct ConformanceRunner<F> {
    factory: F,
    options: ConformanceOptions,
}

pub struct ConformanceReport {
    pub options: ConformanceOptions,
    pub cases_run: usize,
    pub cases_passed: usize,
    pub cases_skipped: usize,
    pub failures: Vec<CaseFailure>,
    pub skipped_cases: Vec<CaseFailure>,
}

pub struct CaseFailure {
    pub case: String,
    pub step: usize,
    pub request: Option<AllocRequest>,
    pub detail: String,
}

impl<F: AllocatorFactory> ConformanceRunner<F> {
    pub fn new(factory: F, options: ConformanceOptions) -> Self;
    pub fn run(&mut self) -> ConformanceReport;
}
```

`run` 在创建 allocator 前验证选项：`steps`、`max_live_blocks`、`max_request_size` 和 `max_alignment` 必须非零，`max_alignment` 必须是 2 的幂，且最大 size/alignment 组合必须能构造有效 `Layout`。这保证所有生成的请求布局都可表示。选项无效时，记录具名失败用例且不调用 fixture。`supports` 描述 allocator 稳定支持的大小/对齐范围，不表示当前一定有足够容量。超出支持范围的布局预期返回 `UnsupportedLayout`；处于支持范围内的布局，在 fixture 资源耗尽时仍可返回 `Exhausted`、`MetadataExhausted`、`QuotaExceeded` 或 `WouldBlock`。对于 `supports=true` 的布局，`error.kind() == AllocErrorKind::Backend` 表示运行时后端失败，不作为契约违规：该请求检查计入跳过项，并在 `skipped_cases` 中保留包含 domain/code 的固定摘要。不受支持的布局仍须返回 `UnsupportedLayout`。给定相同 seed 和有效选项时，契约测试 MUST 保持确定性。报告指出失败或跳过的用例、请求、步骤编号和对应诊断，不保存或打印 payload 内容。Seed 和请求大小须有界，以便在资源有限的 CI worker 上复现。

M0 不引入第三方属性测试或随机数依赖。Testkit 使用固定且文档化的伪随机序列算法（SplitMix64）生成有界操作序列；算法版本、seed 和选项足以重现失败。测试可直接构造更小的边界用例，不要求测试框架自动缩减失败序列。未来若引入属性测试依赖，须先确认其 MSRV、依赖闭包和维护成本，并经 RFC 或等效评审。

### 8.3 Required conformance cases

对于 `Allocate + Release`，测试套件覆盖：

- 覆盖从小到大、包含常见和高对齐边界的有效请求（零大小由 `AllocRequest` 拒绝，不会传入 allocator）；
- 检查返回指针对齐、请求范围可写，以及同时存活的块互不重叠；
- 初始化并检查整个请求范围，再按原请求释放；后续操作后也检查每个活块的全部初始化字节；
- 在仍有活块时移动 allocator handle，且 MUST 保持所有活分配有效；
- 在已有活块时注入分配失败，并检查旧块仍可读取和释放；
- 重复分配/释放，并验证有界 metadata 耗尽行为；
- 检查包装器和嵌套包装器是否保留分配所有权和路由；
- 在成功测试路径中确定性释放每个新建块。

针对默认 `Release::try_resize`，测试套件覆盖增长、收缩、对齐变化、多个及零长度 range、checked arithmetic、范围边界与重叠检查、分配失败和旧块保留。快速 override 另测同址/异址结果、跨 range 的物理重叠处理、映射不适用时的 helper 路径及真实错误原样返回。测试套件 MUST NOT 读取或断言未映射的新存储。`InPlaceResize` 还要检查地址稳定性和其保留前缀的契约。`Trim` 验证活块保持完整，并确认部分失败时准确报告已完成工作。`Inspect` 验证字段语义，以及实现提供的计数器饱和行为。

契约测试的大小和对齐边界可配置，因为不存在适用于所有嵌入式或固定尺寸 allocator 的单一请求范围。有效但不受支持的请求可以返回 `UnsupportedLayout`；套件会检查实现声明的支持范围与实际行为是否一致。

`CapabilityConformanceRunner<F>` 对任何 `Release` fixture 都运行 `run_resize`，以覆盖默认 helper；有快速 override 的 fixture 也单独通过相同契约验证。`run_in_place_resize`、`run_trim` 和 `run_inspect` 仍只在相应可选能力存在时运行。Runner 使用独立 fixture 测试扩容、收缩、对齐变化、失败时保留旧块、trim 时保留活块，以及可测统计的准确性。报告区分跳过的范围/资源用例、后端运行时错误与契约失败，并保留跳过诊断以及完整的 `TrimReport` 或 `TrimError` 结果，供 fixture 的针对性测试核对部分进展。

### 8.4 Fault injection and traces

Testkit 提供非生产包装器，可在转发给底层 allocator 前让第 N 次分配请求失败。默认 resize helper 经 fault wrapper 自身的 `try_allocate`，因此会命中该注入点；override 的 resize 故障如需注入，使用独立 resize 点，并在返回错误前保持旧 owner 不变。启用记录时，trace 将一次逻辑 resize 作为单个事件记录，并包含 range 数或固定大小摘要，不拆成 helper 内部的 allocate/release 事件，也不保存无界 range 内容。若故障注入选择在转发前失败，MUST NOT 修改底层 allocator 状态。

Trace 存储有界且预先分配。记录空间用尽时，设置溢出标志并停止记录；MUST NOT 因此让 release panic，或在被观测操作中意外分配内存。默认 trace 仅含请求元数据和不透明序号，不含用户 payload 字节或 raw pointer 地址。测试可为本地诊断选择记录指针值，但不得将这类 trace 当作安全数据公开。

### 8.5 Reference model allocator

Testkit 包含确定且有界的模型 allocator，用于测试 allocator 消费者和包装器。它拥有固定 backing region 和预分配的 bookkeeping，支持配置的最大对齐，并采用简单的空闲区间模型，而非生产分配算法。资源耗尽和注入的 metadata 限制通过 Core 错误返回。其公共配置说明最大总字节数、最大对齐和 metadata 记录数。

此模型是测试 fixture，不是生产回退方案。它可以用标准库存储 backing state。其 unsafe 实现本身必须符合相同的 Core 安全契约；和其他 allocator 一样，模型也须经过评审和契约测试。当配置的区域或 bookkeeping 耗尽时，MUST 安全失败。

### 8.6 Testkit must not leak into production

CI 检查每个可发布 package 解析后的普通依赖图，并拒绝出现 `allocx-testkit`。Core 的常规 `cargo check` 不带 testkit 且不启用默认 feature。消费者 crate 只能将 testkit 添加为 dev-dependency。不得通过 `test-utils` feature 将 `std` 或 testkit 代码带入生产构建。

## 9. Security model and resource limits

### 9.1 Threat model

Core 将 unsafe allocator 实现视为须经评审的可信代码。只要所有 unsafe 实现遵守自身契约，Core 的保证就适用于安全消费者。安全调用方可以提供极端但有效的大小、对齐、操作序列和生命周期；这些输入必须导致有定义的错误或有界工作量，不得触发未定义行为。

威胁模型覆盖算术溢出、allocator metadata 耗尽或损坏、过期或重复的所有权记录、错误后端释放、并发访问、部分初始化，以及导致超大分配请求的不可信输入。本 RFC 不承诺从任意内核故障、进程终止、硬件故障、恶意 unsafe 代码或 `panic = "abort"` 中恢复。

### 9.2 Required defenses

- **大小与对齐：** 构造时验证请求；组合布局、容量、偏移和计数器均使用 checked arithmetic；改变活状态前先拒绝不支持的布局。
- **指针完整性：** 从有效分配或来源指针派生指针并维护 provenance；不得从整数地址或未经检查的地址掩码制造可解引用指针。
- **所有权：** 包装器无法重建原始请求或后端路由时，须保存精确信息；拒绝会使活块失效的安全操作；没有单独证明的所有权契约时，绝不扫描地址范围猜测 owner。
- **初始化：** 使用未初始化存储 API；区分已分配字节与已初始化的 `T`；仅在写入成功后增加初始化计数；正常完成时每个已初始化元素恰好析构一次。
- **失败与耗尽：** 在可能时先预留 metadata 再提交结构修改；`Err` 时保留活对象；暴露配额和 metadata 上限；避免隐式回退绕过显式策略限制。
- **并发：** 说明实现是否为 `Send`/`Sync`；使用能保护 metadata 和 payload 访问的同步方式；定义锁顺序和重入行为；不得将锁竞争转换为未文档化的 panic。
- **诊断：** 使用固定大小错误值和有界 trace；常规报告不得包含 payload、秘密数据或 raw 地址。

### 9.3 Panics, release, and secret data

Core 不保证程序链接的所有代码都不会 panic。但 `Release` 实现在析构和清理路径中调用，因此有明确的不得 unwind 义务。它 MUST 避免用户回调和任何通常可能 panic 的操作。若释放时检测到无法恢复的内部损坏，必须遵守有文档说明的 fail-closed 策略，不得继续进行无效指针运算；隔离并泄漏受影响的存储，比猜测所有权更安全。未来如要修改 release 契约，必须另行提交 RFC。

Core 释放的内存不会自动清零。处理秘密数据的应用必须选择明确的擦除策略，并考虑编译器优化、数据副本、缓存、swap 和硬件影响。本 RFC 不提供默认清零或 constant-time 保证。

### 9.4 Resource exhaustion

`AllocError` 区分资源耗尽、配额拒绝、metadata 拒绝、不支持的布局、非阻塞竞争、可检测的损坏和后端错误。这些区分仅用于诊断，不保证重试成功。仅当 allocator 尚未提交部分分配时才允许返回 `WouldBlock`。已有部分进展的后端必须回滚，或通过单独的带进展报告 API 暴露结果。

应用负责按自身信任边界设置请求上限。语法有效的 `Layout` 仍可能超过应用预算或平台能力；安全 allocator 代码必须妥善处理，不得溢出或触发未定义行为。

## 10. Verification and release gates

### 10.1 Required CI matrix for M0

| 检查项 | M0 要求 |
| --- | --- |
| MSRV | Core 和 testkit 可在 Rust 1.100.1 上编译；CI 还检查当前 stable |
| 格式 | `cargo fmt --check` 通过 |
| Lint | 工作区明确拒绝 `unwrap_used`、`todo`、`unimplemented`、`unreachable` 和 `panic_in_result_fn`；`indexing_slicing` 由应用按需启用；`cargo clippy --workspace --all-targets -- -D warnings` 通过，且不绕过 lint |
| 测试 | `cargo test --workspace` 通过 |
| Features | `allocx-core` 以 `--no-default-features` 构建；testkit 不进入生产依赖 |
| no_std | 最小下游 `no_std` 消费者可依赖 Core 并编译 |
| Ownership helpers | Core 测试覆盖 block guard 的精确 request、转移与失败；初始化前缀、drop、disarm、ZST 与满容量返回输入；RawBuffer 空/ZST/超对齐/溢出和容量变更失败原子性 |
| 依赖闭包 | Core 没有除 `core` 外的普通依赖；可发布 crate 不依赖 testkit |
| Unsafe | 对受支持的 testkit/model 路径运行 Miri；完成 unsafe 评审 checklist |
| 文档 | `cargo doc --workspace --no-deps` 无损坏的 intra-doc 链接；rustdoc 含 unsafe 契约 |

这些命令是 M0 的实现验收门槛。当前通过项列在第 13.2 节；Miri 使用 nightly 工具链运行受支持的 testkit/model 路径。

### 10.2 Consumer conformance and property testing

每个 allocator 实现 MUST 在其支持的请求范围内运行 Core 契约测试套件。失败时记录 seed 和选项，覆盖边界大小与对齐，并限制最大活块数量。

M0 使用 testkit 的确定性有界序列和模型 allocator，不添加第三方属性测试依赖。CI 固定并报告 seed、testkit 版本和选项；操作生成算法按版本文档固定，失败须以可重复的最小边界用例记录。集合测试只可在测试代码中使用独立的标准库集合充当 oracle；生产代码不得依赖它。

### 10.3 Compile-time and dependency checks

Compile-fail 测试覆盖必须由 Rust 拒绝的 API 使用方式，例如在独占 reset 后继续使用借用 region，或要求某个具体 allocator 并未实现的能力。Compile-fail fixture MUST NOT 依赖无效 unsafe 代码来触发 UB。

CI 检查每个可发布 package 的 `cargo tree -e normal,features`，并构建最小的下游 `no_std` target。仅有 `no_std` 属性不能证明没有链接标准 allocator 依赖；必须同时检查依赖图并执行下游链接测试。

## 11. Compatibility and versioning

在 0.x 阶段，Core 可以进行破坏性 API 或契约变更，但必须提供明确的 release note 和相应 RFC 修订。即使 Rust 签名未变，强化 unsafe 调用者前置条件、削弱后置条件、改变可释放某块的分配域，或改变错误原子性，都属于破坏性契约变更。

从枚举 `AllocError` 迁移到私有字段摘要结构体会破坏直接 variant 构造、模式匹配与 variant 等值比较；调用方应迁移到具名构造器、`kind()`、`flags()` 和 cause accessor。Fallback 的 route-local `Cell` diagnostics 也使其从 backend-handle 派生 `Sync` 的旧行为变为 `!Sync`，即使 backend 均为 `Sync`；跨线程共享应显式包入 `SpinLock`。这些变化不属于 Rust ABI 保证范围，发布时按破坏性 API 变更处理。

`BlockGuard`、`InitGuard` 和 `RawBuffer` 的旧 `allocx-raw` 路径曾是 doc-hidden 内部实现，不属于受支持的应用 API。迁移时从 `allocx-core` 根导入这些公开类型。`allocx-raw` 不再是 workspace package，也不再作为生产依赖发布；已存在的注册表版本不改变。Core 0.x 中这些新增公开项及其 unsafe 契约仍可按破坏性变更规则演进，必须同步更新本 RFC 和安全文档。

1.0 前，维护者必须评审并冻结：

- 安全契约及不变量编号；
- request 和 error 语义；
- `Allocate`/`Release` 必需方法；
- 可选能力语义；
- MSRV 和 edition 策略；
- 已发布 crate 的 feature 与依赖策略。

对使用通配分支匹配的调用方，`#[non_exhaustive]` 允许在兼容版本中增加错误 variant；但这不意味着改变现有 variant 的含义也兼容。Rust ABI 和内部 struct 布局不属于稳定保证。

## 12. Drawbacks and alternatives

### 12.1 Drawbacks

- Unsafe 分配 trait 会显著增加每个后端的评审负担。
- 不发布的 testkit package 增加了工作区边界和测试支持的维护成本。
- 显式的非零请求和精确释放布局要求调用方处理 ZST 并保留分配元数据。
- 固定大小错误无法承载丰富诊断信息；后端细节受限且可移植性较低。
- 分离可选能力让泛型代码更明确，但优化路径可能需要额外 trait bound。

### 12.2 Alternatives considered

1. **复用标准 allocator API：** 这会改善互操作，但不能定义 allocx 选择的错误、分配域、不得 unwind 的 release 和能力语义。M0 明确不提供双向适配器或 trait impl；只有单独 RFC 完成这些边界评审后，才可考虑 Core 之外的可选适配器。
2. **采用一个包含全部能力的 allocator trait：** 不采用，因为它会迫使后端实现自己可能不支持的 resize、reset、trim 或统计语义。
3. **把测试辅助代码放在 Core feature 后：** 不采用，因为 Cargo feature 会在依赖图中合并，可能将使用 `std` 的辅助代码带入生产构建。
4. **让 testkit 故意测试无效释放：** 不采用，因为违反 unsafe 方法前置条件可能触发未定义行为，不能作为可移植的预期失败。
5. **只用 prose 记录 unsafe 规则：** 不采用，因为实现者和调用者需要在 API 使用位置查看局部契约，并由共享不变量文档补充。

## 13. Implementation plan and acceptance criteria

### 13.1 M0 implementation order

1. 建立显式工作区和各 package manifest。
2. 实现 `allocx-core` 的 request/error 类型和必需分配 trait。
3. 加入本 RFC 定义的可选能力 trait；其实现仍完全可选，后置条件与安全契约不得留作实现时猜测。
4. 编写三份安全文档，并从每个公共 unsafe API 链接到相关不变量。
5. 在 `allocx-testkit` 中实现有界模型 allocator、契约运行器、故障注入和有界 trace 支持。
6. 增加下游 `no_std`、依赖闭包、compile-fail 和工作区 CI 检查。
7. 评审契约并运行 M0 验证矩阵，之后才能标记 RFC 已实现。

### 13.2 Acceptance criteria

只有满足以下所有条件，M0 才算完成：

- [x] 工作区成员显式列出，M0 仅含 `allocx-core` 和不可发布的 `allocx-testkit`。
- [x] Core 无生产依赖，使用 `no_std`、无默认 feature，且不依赖 `alloc` 或 `std` 构建。
- [x] 安全公共 API 无法构造零大小 `AllocRequest`。
- [x] 必需和可选 trait 的后置条件均有文档，并有相应 unsafe 实现契约。
- [x] M0 Core 在 `Release` 上暴露 range-based `try_resize` 与默认 allocate–copy–release helper，并保留独立可选的 `InPlaceResize`、`Trim`、`Inspect` 及由 `Allocate` 提供的 `Zeroed` helper；没有 allocator API 互操作实现或适配器。
- [x] 所有 workspace package 继承明确的 Clippy lint 配置；生产代码和测试代码均不通过 lint 例外绕过。
- [x] 分配和 resize 失败按规定保留原有块；release 文档明确其分配域、请求、唯一所有权、不得 unwind、不得分配等要求。
- [x] 每个公共 unsafe API 都有局部 `# Safety` 小节；`docs/safety/` 下有共享不变量和 unsafe 评审 checklist。
- [x] Testkit 不进入任何生产依赖闭包，并覆盖有效分配、错误、活块保留、resize、trim 和 trace 溢出。
- [x] Testkit 不把无效 unsafe 调用用作常规负向测试。
- [x] MSRV、stable、格式、Clippy、测试、文档、Miri 支持路径和下游 `no_std` 检查均通过。
- [x] RFC 0000 链接本 RFC，并指出在此明确的 Core 决策。

以上 M0 验收项已通过。RFC 0000 和 RFC 0001 都不能证明任意 allocator 实现 sound，或使 unsafe 契约成为形式化证明。

## 14. Unresolved questions

M0 的 `CorruptState` 语义、可选能力 trait 范围和确定性测试方案已在本 RFC 中定案。

1. 是否以及如何支持 Rust 标准 allocator API 与 allocx 互操作？此问题不属于 M0；在单独 RFC 获接受前，Core 与其他 allocx crate 不实现 `core::alloc::Allocator`，也不接收标准 `Allocator` 作为 allocx allocator。未来 RFC 须明确分配域身份、错误映射和释放保证。
