# RFC 0005: M4 Advanced — 阻塞同步、TLS、线程缓存、VM 与 NUMA

- **Feature Name:** `allocx_m4_advanced`
- **Status:** Draft
- **RFC:** 0005
- **Created:** 2026-12-02
- **MSRV:** Rust `1.100.1` (stable)
- **Edition:** `2024`
- **Depends on:** [RFC 0000: allocx](RFC-0000-allocx.md), [RFC 0001: Core](RFC-0001-core.md), [RFC 0002: Bootstrap](RFC-0002-bootstrap.md), [RFC 0003: Collections](RFC-0003-collections.md), [RFC 0004: Composition](RFC-0004-composition.md)
- **Scope:** 平台阻塞锁、RAII `Mutex`、显式 `TLS`、线程本地缓存、`MPSC` remote-free、统计、虚拟内存和 `NUMA` placement

> 本 RFC 是 allocx 项目的提案，不是 Rust 官方 RFC 或已发布 crate API。MUST、MUST NOT、SHOULD、SHOULD NOT 和 MAY 分别表示强制、禁止、建议、反建议和可选。Core 分配及 unsafe 契约以 RFC 0001 为准，extent/source 语义以 RFC 0002 为准，M3 组合语义以 RFC 0004 为准。本 RFC 定义 M4 的规范边界；它仍是 Draft，不能将设计要求误认为已实现能力。

本 RFC 记录的源码基线中，工作区已有 `allocx-sync::SpinLock`、`allocx-cache::Cache` 和 `allocx-stats::Stats`。现有组件与 M4 新增能力的状态如下：

| 能力 | 当前源码基线 | 本 RFC 的 M4 状态 |
| --- | --- | --- |
| `SpinLock` | 已实现；仅在目标支持 8-bit atomics 时导出 | RFC 0004 的 M3 能力，不是阻塞锁 |
| 固定 class `Cache` | 已实现；单实例 `Cell` 状态、固定 slot、`Trim` 和 `Inspect` | 保留并作为 `ThreadCache` 的基础行为参考 |
| `Stats` | 已实现；单实例 `Cell` 计数及 `Inspect`，ThreadCache 固定原子计数和饱和状态也已实现 | 继续沿用 Core 记账边界；可测量的缓存与 Inspect 指标已覆盖，未测字段使用 `None` |
| `RawMutex` / `FifoRawMutex` / `Mutex` / `FairMutex` | `allocx-lock` 的 LIFO/FIFO 原始锁与 `allocx-sync` 的 `Mutex`、`FairMutex`、guard 和 `parking-mutex` feature 已实现 | 原始锁与高层锁已实现；TLS 等其他 M4 能力仍为 Draft |
| `LocalKey` / `ThreadCache` / remote-free | `allocx-tls` 的静态 key、fallible 初始化、重入检测及 pthread/FLS destructor 后端已实现；`allocx-cache` 的基础 `ThreadCache`（静态 storage、class header、固定本地 slots、上游 fallback、当前 context flush 与退出 flush）及 opt-in remote-free（固定 owner slots、引用计数、close/drain、同域 fallback）已实现并通过 Linux pthread 测试；Android 与 Windows runner 验证待补 | 基础策略与 remote-free 已实现；其他 M4 能力仍为 Draft |
| VM / NUMA | `allocx-vm` 提供调用方页状态表、reserve/commit/decommit、extent lease、部分进展与 Inspect；`allocx-numa` 提供 placement policy、strict/best-effort outcome、Inspect 退化计数和显式页节点 query | NUMA policy backend 已冻结：Linux x86_64/aarch64 支持五种策略；Android 和 Windows 仅支持 Default。Linux x86_64 单节点硬件测量及双节点 QEMU remote-read 验证记录于 [`numa-baseline.md`](../benchmarks/numa-baseline.md)；原生多节点硬件性能测量及 VM/NUMA 独立 unsafe review 仍待完成 |

因此，RFC 0004 中 M3 `SpinLock` 的验收状态不表示 M4 已全部验收。M4 的锁、TLS、ThreadCache、remote-free、Stats、VM 与 NUMA 实现均已进入源码；Linux x86_64 完成原生集成，Linux aarch64 在 QEMU 下完成集成，Windows x86_64 GNU 在 Wine 下完成集成。Android aarch64 与 Windows MSVC 的 feature 组合通过交叉编译检查；Android emulator 集成和 Windows MSVC runner 验证仍待完成。双节点 QEMU remote-read 验证已记录，但不代表物理 NUMA 性能；原生多节点硬件测量及 VM/NUMA 独立 unsafe review 仍待完成，因此本 RFC 保持 Draft。

## 目录

- [1. 摘要与决定](#1-摘要与决定)
- [2. 动机、目标与非目标](#2-动机目标与非目标)
- [3. Crate 边界、依赖和 feature](#3-crate-边界依赖和-feature)
- [4. 共通契约与错误语义](#4-共通契约与错误语义)
- [5. `allocx-lock`：平台原始阻塞锁](#5-allocx-lock平台原始阻塞锁)
- [6. `allocx-sync`：`Mutex`、guard 与 allocator wrapper](#6-allocx-syncmutexguard-与-allocator-wrapper)
- [7. `allocx-tls`：显式 TLS key 与退出清理](#7-allocx-tls显式-tls-key-与-退出清理)
- [8. `allocx-cache`：线程本地策略](#8-allocx-cache线程本地策略)
- [9. `remote-free`：owner-directed lock-free `MPSC`](#9-remote-freeowner-directed-lock-free-mpsc)
- [10. `allocx-stats`：统计与 Inspect](#10-allocx-stats统计与-inspect)
- [11. `allocx-vm`：虚拟地址、commit 与回收](#11-allocx-vm虚拟地址commit-与回收)
- [12. `allocx-numa`：显式 placement policy](#12-allocx-numa显式-placement-policy)
- [13. 安全、auto traits 与资源限制](#13-安全auto-traits-与资源限制)
- [14. 验证、平台矩阵与性能基线](#14-验证平台矩阵与性能基线)
- [15. 实施顺序与验收](#15-实施顺序与验收)
- [16. 取舍与未决事项](#16-取舍与未决事项)
- [17. 参考](#17-参考)

## 1. 摘要与决定

M4 在不扩展 Core allocator trait、不启用默认 feature、不引入 Rust 全局堆的前提下补齐平台同步和高级内存来源能力。

本 RFC 作出以下决定：

1. `allocx-lock` 是低层平台 crate，负责构造、获取、尝试获取和释放原始阻塞 mutex，并在不可恢复错误时终止进程。`RawMutex` 保留单字 tagged-pointer LIFO waiter 链表与 barging 行为；显式公平性需求使用 `FifoRawMutex`，它使用状态字、FIFO waiter head/tail 和竞争线程栈上的节点，并由 unlock 直接把锁授予队首。两种原语共用平台 wait/wake backend，不接收 allocator、不保存 payload，也不调用用户闭包。
2. `allocx-sync` 在可选的 `parking-mutex` feature 下提供 `Mutex`、不可跨线程移动的 `MutexGuard`，以及由专用 `AllocMutex` / `FairAllocMutex` 条件转发的 `Allocate`、`Release` 等 Core 能力。它与 M3 `SpinLock` 并存，不做隐式后备切换。
3. `allocx-tls` 为长期存活的 `LocalKey` 提供 OS TLS key、显式 allocator 支持、闭包式借用和退出清理。TLS key 不在仍可能有线程状态时删除。
4. `allocx-cache` 保留现有固定 class、固定容量 `Cache`。`thread-local` feature 新增 `ThreadCache`；缓存、owner 状态和队列均有上界，首次初始化失败退化为同域上游分配。
5. remote-free 是 `ThreadCache` 上独立 opt-in 的 feature。每个 owner descriptor 使用固定容量原子状态槽，多个 producer 发布、唯一 owner consumer drain。槽以状态 CAS 管理，不把链表指针塞进用户小块，也不复用可能仍被 producer 观察的节点指针。
6. owner descriptor 由显式上游 allocator 创建。每个仍由客户端持有或仍在 remote queue 中的块持有 descriptor 引用；owner 退出先关闭入口、等待已进入的 producer 完成、drain 队列并 flush 本地槽，再释放 owner 引用。迟到释放检测到关闭状态后直接释放到同一上游。
7. `allocx-stats` 的 `Stats` 继续表示其包装边界上的客户 request 记账；计数和 Core `Inspect` 均不分配。现有 `Cell` 版 `Stats` 默认不是线程安全的，多线程记账通过外层 `AllocMutex` 明确串行化。
8. `allocx-vm` 只把已 commit、可访问的虚拟地址范围作为 `ExtentSource` 输出。reserve、commit、decommit、release 是不同操作；逻辑 release 不隐式承诺物理驻留或系统成功回收。
9. `allocx-numa` 只接受显式 placement policy。unsupported、strict failure 和 best-effort 降级都须可观察；它不改变 Core `AllocRequest`，不承诺 CPU affinity、永久驻留或自动迁移。

M4 的平台能力独立于 Core。无对应 OS 原语、TLS destructor 或经审计 lock-free pointer-width `AtomicUsize` 的 target 不导出相应能力；其余 allocx crate 仍可在该 target 构建。

## 2. 动机、目标与非目标

### 2.1 目标

- 避免长临界区中的 allocator 竞争持续占用 CPU，同时保留无 OS 依赖的 `SpinLock` 和单线程路径。
- 给线程缓存明确的创建、关闭、退出 drain、跨线程 release 和资源上界。
- 在 release 不分配、不返回错误且不 unwind 的 Core 契约下处理队列满、TLS 不可用、owner 退出和元数据压力。
- 把虚拟地址保留、可访问提交、extent lease、decommit 与 OS 错误分开表示。
- 让 NUMA 策略成为显式 source 配置与可检查结果，而不是根据线程或地址猜测。
- 给已有 `Stats`、`Cache` 和 `Inspect` 建立一致的 M4 使用语义，并保留 `no_std` / `no_alloc` 生产依赖边界。

### 2.2 非目标

本 RFC 不定义标准 Allocator 或 GlobalAlloc 互操作，不提供默认堆、GC、并发集合、OS 物理页/DMA handle、硬实时保证、自动 CPU 绑定、自动 NUMA balancing、跨所有线程的全局 cache flush，也不保证进程在任意系统级资源失败时可以继续运行。

OS TLS callback 只运行本 RFC 定义的状态清理，不调用用户注册的回调。通用 `LocalKey<T, A>` 清理仍须执行 `T::drop` 并通过创建该状态的 `A.release` 归还 backing block；因此 M4 自身不分配且不得 unwind，但调用方的 `T::drop` 仍须遵守其运行环境约束，panic 不得穿过 FFI callback。`ThreadCache` 只缓存原始 byte block，不拥有、不析构其中的 `T`。集合元素析构仍由 RFC 0003 的 typed owner 负责。

## 3. Crate 边界、依赖和 feature

### 3.1 Crate 职责

| Crate | M4 职责 | 生产依赖 |
| --- | --- | --- |
| `allocx-lock` | target-specific LIFO `RawMutex`、FIFO `FifoRawMutex` 与共享平台 wait/wake backend | `core` 与受支持 target 的原生 API |
| `allocx-sync` | `Mutex` / `MutexGuard`、由 `AllocMutex` / `FairAllocMutex` 转发 allocator capability；保留 `SpinLock` | `allocx-core`；`parking-mutex` 时可选 `allocx-lock` |
| `allocx-tls` | OS TLS key、fallible 状态创建、闭包访问、线程退出 callback | `allocx-core` 与 target 原生 API |
| `allocx-cache` | 固定类普通 `Cache`；`thread-local` 时增加 `ThreadCache` 和 owner 状态 | `allocx-core`；`thread-local` 可选 `allocx-tls` |
| `allocx-stats` | 固定大小计数、`Stats` 与 Core `Inspect` | `allocx-core` |
| `allocx-vm` | VM reservation、commit 状态和 `ExtentSource` | `allocx-core`、`allocx-source` |
| `allocx-numa` | placement policy、能力适配与退化报告 | `allocx-core`、`allocx-source`、`allocx-vm` |

依赖方向如下：

- `allocx-lock` 不依赖 `allocx-sync`、`allocx-cache`、`allocx-core` 或任何 allocator。
- `allocx-sync` 的 `Mutex` 使用 `allocx-lock`；`SpinLock` 继续只依赖 `core` 原子能力。
- `allocx-tls` 不依赖 `allocx-cache`；TLS state 的大小和分配域由调用方显式提供。
- `allocx-cache` 不依赖 facade。基础 `Cache` 不依赖 TLS；`thread-local` 显式启用 `allocx-tls`。
- `allocx-vm` 提供 source，不依赖 buddy、slab、collection 或 facade。
- `allocx-numa` 依赖 VM/source 接口，不改变 Core trait。不能建立 `vm -> numa -> vm` 循环依赖。

各 crate 默认 feature 为空。M4 所需 crate 作为可选依赖加入 workspace 及 facade，不得改变现有默认 feature。

### 3.2 Feature 约定

Facade 的规划 feature：

| Feature | 含义 |
| --- | --- |
| `blocking-mutex` | 选择 `allocx-sync` 的 `parking-mutex` API |
| `tls` | 显式导出 `allocx-tls` |
| `cache` | 导出普通固定容量 `Cache` |
| `thread-cache` | 启用 `cache` 与 `allocx-cache/thread-local` |
| `remote-free` | 启用 `thread-cache` 与 `allocx-cache/remote-free` |
| `stats` | 显式导出 `allocx-stats` |
| `vm` | 显式导出 `allocx-vm` |
| `numa` | 显式导出 `allocx-numa` 与其必要的 VM capability |

`remote-free` 必须依赖 `thread-local`；`thread-local` 必须依赖具备原生 TLS destructor 及固定状态/共享计数所需经审计 lock-free atomics 的 backend。`remote-free` 还必须通过 target 的 lock-free pointer-width `AtomicUsize` CAS capability gate。facade feature 只做弱依赖转发，不强迫使用者启用其他 M4 能力。

若选择了不支持的 `blocking-mutex`、`thread-local` 或 `remote-free` target，构建应以明确的 unsupported-target 诊断失败，不能静默替换为 `SpinLock`、线程全局变量或标准堆。

## 4. 共通契约与错误语义

### 4.1 分配域和无分配路径

所有 M4 allocator-owned metadata 必须内联、来自调用方显式传入的存储，或由明确指定的 allocx allocator 获取。RawMutex waiter 是同步状态而非 allocator metadata：每个竞争的 `lock` 调用使用固定在该线程栈帧上的 waiter，不由调用方或 allocator 管理。不得调用 Rust `alloc`、`std`、`GlobalAlloc`、`System` 或包装中的上游 allocator 来获取锁等待队列。

`ThreadCache` 的线程状态块、owner descriptor 和 class block 都由同一显式上游 `A` 分配，并按原 request 归还。lock 的竞争路径无 allocator 参数，因此不会回调 `ThreadCache` 或其上游。

### 4.2 错误映射

- `Allocate::try_allocate` 的普通 `TLS` 初始化不可用是 cache 优化不可用，不是必然的客户分配失败；实现绕过 cache 并调用 `A`。未匹配 class 的请求按客户原始 layout 透传；匹配 class 的请求仍使用第 8.2 节规定的 class header 与规范化 upstream request，以便 `Release` 精确重建 owner request。只有 `A` 对该 upstream request 的真实分配失败才向外返回其 `AllocError`。
- remote queue 满、owner 已关闭或 slot 竞争时，`Release::release` 直接对 `A` 执行同域 release。这不是 Core `WouldBlock`。
- blocking `Mutex` 的 `try_lock` 失败只表现为 `Option::None`，不包装成 `AllocError`。Core allocator wrapper 使用阻塞 lock；竞争不是 `WouldBlock`。
- OS VM 获取、commit、policy 安装失败映射为固定大小 backend error。不得把 `errno`、OS 错误码或目标 ABI 暴露为稳定 allocx ABI。
- 可能失败的 decommit 和 reservation close 是显式维护操作，可报告部分进展。`ExtentSource::release_extent` 仍不得失败或 unwind，因此不得在该方法里执行必须成功的 decommit/unmap。

### 4.3 Wrapper 顺序

Wrapper 的位置定义统计和预算口径。`Quota<ThreadCache<A>>` 看到客户请求，但不看到 `ThreadCache` 内部的状态块与 cache retain；`ThreadCache<Quota<A>>` 会把状态块、cache miss 和 flush 期间交给 `A` 的请求计入下游 quota。`Stats<A>` 只记录穿过这一层的请求。不同层的 live、retained、reserved 与 committed 不能相加后称作一个“总分配量”。

## 5. `allocx-lock`：平台原始阻塞锁

### 5.1 边界和 API

`allocx-lock` 在支持的 target 上提供 `RawMutex` 和 `FifoRawMutex`，二者均可 const 初始化，且具有相同的 unsafe 原始操作：

- `pub const fn RawMutex::new() -> Self` 与 `pub const fn FifoRawMutex::new() -> Self`
- `pub unsafe fn lock(&self)`
- `pub unsafe fn try_lock(&self) -> bool`
- `pub unsafe fn unlock(&self)`

两者都是独占、非递归、进程内 mutex。调用方必须保证锁对象活期、无递归获取、成功获取后恰好由持有线程解锁一次。它们不持有 payload，不提供 allocator trait，不实现 poisoning，也不调用用户 closure。waiter 使用自己的栈帧，不通过 Rust allocator 或调用方 allocator 创建节点。瞬时 wait 结果（信号中断、值已变化、虚假唤醒）回到共用事件协议，以 Acquire 重读原事件字。waiter 仍链接在锁状态中或释放方尚未完成对其事件字的最后一次访问时，不得异步取消或强制终止其线程；如平台不能排除这种终止，backend 必须提供取消清理，不能留下失效的栈指针。不可恢复的原语错误及已检测到的协议矛盾必须终止整个进程，不得只结束单个线程、unwind 或无限自旋（见 §5.4）。

### 5.2 Waiter 策略与状态

`RawMutex` 保留原有 LIFO 算法：锁字是一个指针宽度的 `AtomicPtr<Waiter>`，使用 waiter 指针最低位编码 `LOCKED`。竞争 waiter 固定在调用栈上，并通过 CAS 压入链表头；unlock 摘除头节点并通知它，之后 waiter 重新竞争锁。因此后入队者先被通知，未入队的新调用也可能 barging。该类型保持原有私有布局和无竞争路径，不承诺 FIFO、公平或无饥饿。

`FifoRawMutex` 使用状态字和独立的 waiter 队列，具体状态如下：

`FifoRawMutex` 由一个指针宽度的状态字、`head` / `tail` 两个 waiter 指针和每个竞争调用栈上的 pinned waiter 组成。状态字的 `LOCKED` 位表示锁已持有或已直接授予队首；`QUEUE_GATE` 位保护队列头尾和链接更新。队列以单链表从头部出队、向尾部入队：

| 状态字 / 队列 | 含义 |
| --- | --- |
| `0`，队列为空 | 未锁定 |
| `LOCKED`，队列为空 | 已锁定，无排队 waiter |
| `LOCKED`，队列非空 | 已锁定，队列按成功入队顺序排列 |
| `QUEUE_GATE`，队列为空 | 短暂修改队列或取得空闲锁；快路径暂不能获取 |
| `LOCKED \| QUEUE_GATE` | 已锁定，短暂修改队列元数据 |

释放队首后，锁位仍保持设置直到该 waiter 自己调用 `unlock`。因此稳定状态下不会出现“锁已空但队列仍有 waiter”，而快路径也不能越过已入队 waiter。`QUEUE_GATE` 持有期间，队列节点按 `Relaxed` 读写；成功取得 gate 的 `Acquire` 操作与前一持有者的 `Release` store 配对，发布或摘除的链接由释放 gate 的 `Release` store 对下一位持有者可见。gate 只保护短小的元数据操作，竞争者在此期间自旋。

每个竞争线程在自己的 `lock` 调用栈上建立一个固定地址 waiter，包含 `next: AtomicPtr<Waiter>` 和 `park: AtomicU32`。节点在入队前固定；其指针不做地址标记，也不从整数重建。队列内的每个指针都源自仍存活的 pinned waiter。通知字保留四态协议：

| `park` | 含义 |
| --- | --- |
| `0` | waiter 尚未开始等待 |
| `1` | waiter 已 armed，接下来会以 expected value `1` 调用 backend wait |
| `2` | unlock 已选中 waiter，wake 可能仍在执行 |
| `3` | unlock 已完成对 waiter 的最后一次访问，并授予锁所有权 |

#### FIFO 获取与入队

1. 无竞争快路径只对状态字执行一次 `0 → LOCKED` 的 `Acquire` CAS。`try_lock` 做同样的一次尝试；锁已持有、队列元数据正在更新或已有 waiter 时均失败。
2. 快路径失败后，`lock` 在栈上固定 waiter 并取得 `QUEUE_GATE`。若锁已空且队列为空，它在 gate 内设置 `LOCKED`，释放 gate 后取得锁。否则，它把 waiter 接到当前 tail 的 `next`，或在空队列时同时设置 head 和 tail；链接入队的顺序就是 FIFO 顺序。
3. 入队线程以 `Release` 发布 gate 后，将 `park` 从 0 armed 到 1 并等待。若 unlock 已先发布状态 3，CAS 失败后直接观察最终状态；若状态为 1，则调用 backend wait，返回后继续检查事件字。观察到 3 后该 waiter 已取得锁，无须重新竞争或再次入队。

#### FIFO 释放与直接交接

1. 持有者取得 `QUEUE_GATE`。若 head 为空，它释放 gate 时清除 `LOCKED`，使下一次 `0 → LOCKED` CAS 可以取得锁。
2. 若队列非空，它摘除 head，并在摘除最后一个节点时同时清空 tail。它释放 gate 时保留 `LOCKED`，再通知被摘除的 waiter；此步骤直接把锁授予队首，不会先开放状态字供新调用抢锁。
3. 释放方对队首的 `park` 执行 `AcqRel swap(2)`。旧值 0 表示 waiter 尚未 armed，跳过 backend wake 并以 `Release` store 发布 3；旧值 1 表示 waiter 已 armed，调用一次 backend wake，返回后以 `Release` store 发布 3。其他旧值表示状态机错误，进入 fatal path。waiter 以 `Acquire` 观察到 3 后才从 `lock` 返回，且此后释放方不再访问节点。

队列 gate 使同一时刻只有一个 enqueue/dequeue 修改 head、tail 和 next。tail 链接在 gate 释放前完成，因此后续 enqueue 不会越过先前成功入队者；unlock 只从 head 摘除，形成 O(1) FIFO 队列。由于锁位在交接期间保持设置，普通 `lock` 和 `try_lock` 均不能 barging。空队列 unlock 用状态字的 `Release` store 发布前一持有者的数据；排队交接还通过 `park.store(3, Release)` 和 waiter 的 `Acquire` 观察建立同步。

armed CAS 与 unlock 的 swap 仍覆盖两种通知先后顺序：若 armed CAS 先成功，swap 观察到 1 并执行一次 wake；若 swap 先发生，armed CAS 观察到 2 或 3 并不会睡眠。旧值 1 仍必须 wake，因为 armed 不表示 waiter 已经进入内核；旧值 0 跳过 wake 不会丢失通知。观察到 2 的 waiter 自旋到状态 3。所有 EINTR、EAGAIN、值变化和虚假唤醒都回到事件字检查；一次 OS wait 返回不表示已获得锁。

Linux / Android backend 对 waiter 的 32-bit `park` 字使用 process-private `futex wait/wake`；Windows backend 使用 `WaitOnAddress` / `WakeByAddressSingle`。事件字地址、宽度、对齐和生命周期在系统调用期间保持稳定。每次 unlock 至多对从 FIFO 队列摘下的节点调用一次 wake；backend 不依赖外部 opaque lock struct layout 或 native SRWLOCK ABI。

本仓库冻结的 `allocx-lock` target 与共享 ABI backend 为 Linux x86_64（`futex` syscall 202）、Linux aarch64 与 Android aarch64（`futex` syscall 98），以及 Windows x86_64（Windows 8 / Server 2012 起的 `WaitOnAddress` / `WakeByAddressSingle`）。Linux / Android 使用 `FUTEX_WAIT_PRIVATE = 128` 和 `FUTEX_WAKE_PRIVATE = 129`；Linux backend 直接执行目标 syscall ABI，不依赖 libc。仅返回 `EINTR`、`EAGAIN` 或成功的 futex wait 可恢复为重新检查 `park`；wake 错误及其他 wait 错误进入不 unwind 的 fatal path。Windows wait 使用无限超时，API 失败也进入不 unwind 的 fatal path。Rust target 必须同时声明 pointer-width 与 32-bit atomics；不满足这些条件或不在上述 target matrix 的构建不会导出这两种锁。

可导出这两种锁的目标必须同时支持并通过审计：pointer-width `AtomicUsize` / `AtomicPtr<Waiter>` 原子操作、waiter 通知字所需的 32-bit 原子操作，以及对应 OS wait/wake 和进程终止原语。`target_has_atomic` 仅是编译门槛，还须确认这些操作不经隐藏锁或分配实现。Linux futex 的通知字使用四态 `0/1/2/3` 协议；futex 只等待每个 waiter 自己的通知字。无对应能力的 target 不导出任一种锁，不允许用 `pthread`、`SpinLock` 或 heap-allocated parking queue 隐式回退。

`FifoRawMutex` 比 `RawMutex` 多占一个状态字和 head/tail 两个指针宽度字段；布局不是稳定 ABI。竞争时每个等待调用仍只使用固定大小的栈 waiter 节点，不分配。队列 gate 是短时自旋区；若持有 gate 的线程被抢占，竞争者会在元数据区等待。FIFO 顺序约束成功入队者的锁授予顺序，但不提供 OS 调度时限、优先级继承、owner-death recovery 或硬实时保证。两种 mutex 都不是 lock-free 或 wait-free。

#### 与 `usync 0.2.1` 的具体差异

`usync 0.2.1` 是算法参考，不是 allocx 依赖。其 `RawMutex` 透明包装 `RawRwLock`；底层一个 `AtomicPtr<Waiter>` 的低 4 位容纳 `LOCKED`、`READING`、`QUEUED`、`QUEUE_LOCKED` 等状态，剩余位在排队后保存 waiter 指针。`Waiter` 按 16 字节对齐，包含 `next`、`prev`、缓存的 `tail`、等待对象标识、状态和 `Parker`。它用更复杂的队列状态维护链接和尾部缓存；mutex 路径唤醒 waiter 后仍需重新竞争。allocx 的 `RawMutex` 保留单字 LIFO waiter 链表；独立的 `FifoRawMutex` 使用 `LOCKED` 与 `QUEUE_GATE` 状态字、pinned waiter 的单链 head/tail 队列，并在 unlock 时直接授予队首所有权。[`usync` mutex 源码](https://docs.rs/usync/0.2.1/src/usync/mutex.rs.html) [其 rwlock 队列实现](https://docs.rs/usync/0.2.1/src/usync/rwlock.rs.html) [其 waiter 结构](https://docs.rs/usync/0.2.1/src/usync/shared/waiter.rs.html)

两者都不依赖 allocx 的 Rust allocator；allocx 的通知通过目标 OS 对每个 waiter 的 `AtomicU32` 执行 park/wake，`usync` 使用 `std::thread::park/unpark` 和栈上 `Event`。allocx 不做 `usync` 的自适应短暂自旋，也不依赖 `std`、`lock_api` 或 `usync` crate。[`usync` Parker](https://docs.rs/usync/0.2.1/src/usync/shared/parker.rs.html) [`Event`](https://docs.rs/usync/0.2.1/src/usync/shared/event.rs.html) [自适应 spin](https://docs.rs/usync/0.2.1/src/usync/shared/spin.rs.html)

### 5.3 线程与调度边界

两种锁都不是 ISR-safe、signal-handler-safe 或 async executor mutex。LIFO `RawMutex` 允许 barging，不承诺公平或无饥饿；`FifoRawMutex` 按 waiter 成功入队顺序授予锁，不允许后来的 `lock` 或 `try_lock` 越过已入队者。FIFO 不约束操作系统调度某个已获锁线程的时限，也不提供优先级继承、鲁棒 owner-death recovery 或硬实时。持锁线程或已获 handoff 的队首 waiter 若被外部机制永久停止，等待者可永久等待。

`unlock` 在 RAII `Drop` 中运行，必须不 unwind。平台 callback 不允许 panic 穿过 `FFI`。任何不可恢复 backend 错误不得被伪装成锁已成功释放。两种 raw backend 的 unsafe caller 都必须保证没有线程在锁状态仍引用其 waiter 节点或释放方尚未完成事件字最后访问时被异步取消；实现若要支持取消，必须先定义并证明安全摘除 waiter 的协议。

### 5.4 不可恢复错误与进程终止

**行为变更**：原来永久自旋的致命分支现在直接终止整个进程。锁可能在 guard 析构、栈展开或持有队列 gate 时发现错误。此时 waiter 可能仍在链上，或已摘链却还停在 2；不得返回错误、补写 3、补发 wake、尝试第二次交接、只退出当前线程或调用用户代码。未完成的写入、析构、清理和日志都不保证完成。正常竞争、可恢复 wait、`try_lock` 失败、OOM、配额和布局错误不适用本策略。

| 平台 | wait：只允许重新检查原事件 | wake：只允许完成这次通知 | 致命错误 |
| --- | --- | --- | --- |
| Linux x86_64 | 私有 futex 原始返回 0、−4、−11 | 仅 0 或 1 | `exit_group` 231；若意外返回，立即 `ud2` |
| Linux / Android aarch64 | 同上 | 同上 | `exit_group` 94；若意外返回，立即 `udf #0` |
| Windows x86_64 | 无限期 `WaitOnAddress` 非零；FALSE 时立即取一次完整的 `GetLastError`，值为 0 也属失败 | `WakeByAddressSingle` 无返回值，不查上次错误 | `int 0x29`，ECX = 7（FAST_FAIL_FATAL_APP_EXIT） |

矩阵限于小端 64 位、默认 ABI，且同时支持 pointer 与 32 位原子：Linux GNU/musl、Android 及 Windows PC MSVC/GNU。非标准 ABI（如 x32、ILP32）不得直接套用这些 syscall 号。宿主必须允许进程终止；调试器、系统报告或拦截全部终止机制的环境不在进度保证内。Linux / Android 默认退出码为 70，不发送 SIGABRT；Windows 最低版本仍为 Windows 8 / Server 2012，fast fail 不是 POSIX 退出码。

最终应用可在启动时用 `try_install_fatal_policy(&'static FatalPolicy)` 注册一次；`allocx-sync/parking-mutex` 再导出同一接口。不注册等同于 `Abort`；`RecordThenAbort(&'static FatalSlot)` 尝试记录后终止；Linux / Android 另有 `ExitGroup` 支持非零 u8 退出码和可选记录。每个链接实例有独立注册表，静态策略和槽所在的映像必须一直有效。强 CAS 以 Release 发布不可变策略，失败返回 `AlreadyInstalled`；错误路径只 Acquire 读取一次，不等待安装。成功路径和锁布局不包含策略。

诊断只含版本、平台、锁种类、操作或不变量编号、结果类别和原始位模式；不保存指针、payload 或栈信息。事件值只使用出错时已经读到的副本，发布 3 后通知方绝不再访问节点。槽只尝试一次强 CAS（空 → 写入中），固定次数的原子写后以 Release 发布就绪；读取方仅在 Acquire 看到就绪后读字段。未获槽的并发或重入路径立即继续终止，不等待赢家。普通静态内存不在进程退出后保留；不保证记录送达、持久化或 core dump。禁止在此路径分配、懒初始化 TLS、格式化、调用日志或任意回调、获取其他锁或 unwind。

## 6. `allocx-sync`：`Mutex`、guard 与 allocator wrapper

### 6.1 高层 API

`parking-mutex` feature 导出：

- §5.4 的 `try_install_fatal_policy`、`AlreadyInstalled`、`FatalPolicy`、`FatalSlot`、`FatalInfo` 和诊断标签类型。
- `Mutex<A>`：包含 `RawMutex` 与 `UnsafeCell<A>`。
- `FairMutex<A>`：包含 FIFO `FifoRawMutex` 与 `UnsafeCell<A>`，按成功入队顺序授予竞争 waiter。
- `MutexGuard<'a, A>`：持锁期间访问 `A` 的借用 guard。
- `const Mutex::new(inner) -> Mutex<A>`。
- `Mutex::lock(&self) -> MutexGuard<'_, A>`。
- `Mutex::try_lock(&self) -> Option<MutexGuard<'_, A>>`。
- `Mutex::get_mut(&mut self)` 与 `Mutex::into_inner(self)`。
- `FairMutex` 提供相同的构造、获取、尝试获取和独占访问方法；其锁操作返回同一 `MutexGuard` 类型。

`Mutex` 仅由内联 `RawMutex` 与 inner 构成，可在 static 或其他静态存储中 const 初始化；该默认原语保留 LIFO/barging 行为。需要 FIFO 授予顺序的调用方可选择 `FairMutex`，它使用内联 `FifoRawMutex`，不改变 `Mutex` 的默认行为。两种 `lock` 都是阻塞操作；`try_lock` 的失败不修改 inner。两种 wrapper 都不实施 poisoning；guard unwind 时通过 `Drop` 释放锁。Guard 不允许跨线程移动，因为若目标原语具有线程所有者约束，必须由获取锁的线程释放。由于 guard 可通过 `Deref` 暴露 `&A`，`MutexGuard<'_, A>` 只有在 `A: Sync` 时才可实现 `Sync`；不得仅凭 `Mutex<A>: Sync` 令 guard 自动成为 `Sync`。Guard 的借用规则禁止在 guard 存活时销毁其 mutex。

### 6.2 Thread safety 与能力转发

**0.3 破坏性调整（[RFC 0008](RFC-0008-allocation-domain.md)）**：`Mutex` 和 `FairMutex` 的 guard 可替换 A，因此通用锁不再转发 allocator 能力。改用 `AllocMutex::new(a)` 或 `FairAllocMutex::new(a)` 私有拥有对应通用锁。专用锁没有 guard、内部锁引用、替换入口或可写回调。

`Mutex<A>` 与 `FairMutex<A>` 只在 `A: Send` 时实现 `Sync`；它们不要求 `A: Sync`。两种 wrapper 在 `A: Send` 时可以 `Send`。锁只保护 allocator metadata 访问；返回给客户的 payload 在锁释放后按其独立 owner 继续存活。

在 `A: Send` 且 `A` 实现对应 Core capability 时，`AllocMutex` 与 `FairAllocMutex` 条件转发 `Allocate`、`Release`、`InPlaceResize`、`Trim` 和 `Inspect`。`Release` 同时包含 unified `try_resize` 操作，因此该操作总是在满足 `Release` bound 时可用：

- `Allocate` 与所有通过共享引用的 allocator 操作都在对应的 raw mutex 内调用 `A`；`AllocMutex` 使用 `RawMutex`，`FairAllocMutex` 使用 `FifoRawMutex`。
- `Release` 必须阻塞获取锁并完成 inner release；不得返回 `WouldBlock`，不得分配或 unwind。
- `Release::try_resize` 及 `InPlaceResize` 在锁内完整完成；默认 helper 的 allocate、range copy 和 release 全程持有同一把锁。
- `Trim` 接受 `&mut AllocMutex` 或 `&mut FairAllocMutex`，可通过独占访问直接调用 inner，不再获取 mutex。
- `Inspect` 在锁内输出 wrapper 节点及 inner 子树；整个子树只对该 wrapper 覆盖的状态有一致窗口，不构成其他 allocator node 的全局快照。

两种 mutex wrapper 都不执行用户 closure。不得在持锁时调用比较器、析构器、formatter、hook 或上游回调同一 wrapper。锁顺序必须外层到内层固定，内层不得反向获取外层。

分片端点使用 `AllocMutex`（或可选的其他稳定分配端点），不能把具有替换 guard 的 `Mutex` 直接当分配器。固定池只锁每片最外层引擎；实验性 owner 旁表另以私有 `Mutex` 锁定单桶，仅保护普通数据，绝不持桶锁进入分配、归还或用户回调。两个功能遵循 `parking-mutex` 平台门槛，不扩大底层 `Send` / `Sync`，不提供等待上界或异步终止安全。

### 6.3 与 SpinLock 的关系

M3 `SpinLock` 保持独立 API、原子 feature gate 和既有无 OS 依赖语义。分配器必须显式选择 `AllocMutex`、FIFO `FairAllocMutex` 或 `SpinLock`。低竞争、短临界区、无阻塞平台可继续使用 `SpinLock`；可能出现长临界区或高竞争的线程 allocator 可使用 `AllocMutex`，需要 FIFO waiter 授予时可使用 `FairAllocMutex`。性能优劣由 benchmark 决定。

## 7. `allocx-tls`：显式 `TLS` key 与退出清理

### 7.1 `LocalKey` 规则

`LocalKey<T, A>` 是长期存活的 key descriptor，并持有或引用一个生命周期覆盖 key 与所有 TLS state 的显式 allocator `A: Allocate + Release + Sync`。为使同一 API 在 pthread TLS 与 Windows FLS 上有一致的安全边界，`T` 必须满足 `Send + 'static`：FLS state 随 fiber 迁移，fiber 可在不同线程上依次运行，cleanup 也可能不在创建 state 的线程中执行。`T` 不需要 `Sync`，因为同一个 TLS context 的可变访问必须保持互斥。概念操作包括：

- `LocalKey::try_with<R>(&'static self, closure) -> Result<R, TlsError>`：只访问当前 TLS context 已经初始化的状态。closure 对任意借用期接收 `&mut T`，返回值 `R` 不得借用该引用。
- `LocalKey::try_with_or_init<R>(&'static self, initializer, closure) -> Result<R, TlsError>`：若无状态则从 `A` 分配固定 `T` storage，以 `FnOnce() -> T` 初始化，再访问。initializer 是普通 Rust closure；它 panic 时 panic 继续向调用方传播，初始化 guard 释放未提交的 block 并尝试清除 reentrant sentinel；若 backend 无法清除则 poison key，且不留下指向已释放 storage 的 TLS 值。
- TLS 操作返回固定大小 `TlsError`，至少区分 key creation/backend failure、state allocation failure、not initialized、reentrant access 和无法安全恢复的 poisoned key。

closure 取得独占 `&mut T`；返回值不能借用该引用或把引用存入线程外。每个 TLS state block 包含一个 context-local `in_use` 标记；已初始化状态的访问先设置该标记并以 RAII 在正常返回或 Rust unwind 时清除它，递归进入相同 `LocalKey` 返回 `Reentrant`，不在每次 closure 调用时改写 OS key。首次初始化期间原生 key 暂时保存 reentrant sentinel，避免 initializer 递归创建同一状态。状态 allocation 或 OS key-value 写入失败时，释放未提交的状态块并清除 sentinel；不得发布半初始化 `T`。若 backend 连 sentinel 都无法清除，则把该 key 标记为不可用或保留 sentinel，并返回 backend error；不得留下指向已释放 storage 的 TLS 值。

每个 TLS 状态 block（包含 `in_use` 元数据与 `T`）的 `Layout` 与 owner allocator 必须保存到稳定 descriptor 或从固定状态类型的 `Layout` 精确重建。初始化失败不能留下指向已释放状态的 TLS 值。TLS 存储属于 `A` 的分配域，不使用 `Box`、`alloc` 或标准堆。

### 7.2 OS key 与析构

v1 每个 LocalKey 最多创建一个 OS key，key descriptor 及其 destructor 函数指针拥有进程期生命周期。OS key 资源有限；应用复用长期 key，不为请求或短生命周期对象不断创建 key。只允许在所有线程状态已确认清除时删除 key；本 RFC 的静态 LocalKey API 不提供运行期删除。

Linux / Android 后端使用 `pthread_key_create` key destructor；Windows 后端使用 `FLS` callback。Linux / Android 的 `pthread` key value 属于 native thread；Windows `FLS` value 属于当前 fiber，在线程没有 fiber 切换时表现为 thread-local，fiber 切换时状态随 fiber 切换。因而 `ThreadCache` 的 owner 是 `LocalKey` 实际绑定的 TLS context；Windows fiber 可在线程间迁移，其 owner identity 仍随 fiber。`FLS` callback 在 fiber 删除或线程退出时执行。callback 必须先按 backend contract 清除当前槽，再调用内部 cleanup，避免重复析构轮次重入。若平台槽无法确认已清除，callback 不得释放仍可能被再次回调读取的 state；允许泄漏该 state 以保留安全。cleanup 不分配、不 unwind、不重新创建该 TLS 状态。析构期间发生不可恢复错误时不得穿过 `FFI` unwind。

TLS 状态的 `T::drop` 若 panic，不能越过 C ABI；这会触发目标的 abort 语义。对 `ThreadCache` 使用的内部状态类型必须采用不调用用户析构的字段和 cleanup。释放状态 block 时使用创建它的 `A` 与 exact request。

### 7.3 初始化与并发

OS key 的惰性创建必须并发安全且不通过全局 allocator。失败后保留可重试或明确永久失败状态；同一 key descriptor 的并发初始化不能重复创建而丢失 key。TLS key value 的读写仅访问当前 native thread 或 fiber 槽位。平台的 `pthread_setspecific` / `FlsSetValue` 写入失败时，不得发布新 state；释放新建 state 前必须确认 TLS 槽不再指向它。若无法清除可能存在的指针，保留 state 并将 key 标记为 poisoned，不能释放后留下悬垂 TLS 值。

本地 key 的 reentrant access、可重试的 TLS key 创建失败和 TLS state allocation failure 是可恢复的优化不可用状态。若 OS key-value 清理失败而 key 只能安全地保留 sentinel，则 descriptor 标记为 poisoned，后续访问返回固定 `TlsError`，不能重试初始化。`ThreadCache` 对分配路径绕过本地 cache；一般 `LocalKey` 使用者收到 `TlsError`。

## 8. `allocx-cache`：线程本地策略

### 8.1 现有 `Cache` 与 `ThreadCache`

已有 `Cache<A, C, B>` 是使用 `Cell` 的单线程固定容量 cache，保持原 class mapping、`Trim` 和 `Inspect` 语义；它不因 M4 而自动成为 `Sync`。

新 `ThreadCache<A, C, S, R>` 使用 `&'static A`，其中 `A: Allocate + Release + Sync`；`C` 是 class 数，`S` 是每个 owner 每 class 的本地 slot 上限，`R` 是该 owner 的 remote slot 上限。容量为固定编译期常量或显式初始化配置，不在运行路径增长。`ThreadCache` 默认只提供 owner-independent thread-local 策略；`remote-free` 必须单独启用。

`ThreadCache` 必须通过固定 storage 初始化，避免把 `&'static self` 与普通运行期构造混为一谈。概念 API 为 `const ThreadCacheStorage::new() -> ThreadCacheStorage`，以及 `storage.try_init_in(&'static self, &'static A, classes) -> Result<&'static ThreadCache, InitError>`。调用者将 storage 放在 `static` 或其他确实满足 `'static` 的静态存储中；初始化采用 `EMPTY -> INITIALIZING -> READY` 的原子 once 状态。只有一个线程写入实例，失败时清理已构造字段并回到可重试状态或固定失败状态；其他线程不能观察部分初始化值。整个过程不用 `Box` / `leak` / global allocator，classes 在 `READY` 后不可变。

线程本地 API 可限制为 `&'static ThreadCache`，以保证 `LocalKey`、owner descriptor 和 destructor callback 活得比 TLS context 槽长。若未来提供非静态 handle，必须另行证明 shutdown 在所有相关 TLS context 退出、所有 client block release 后才能完成。

### 8.2 Class 与内部 header

class 表按 RFC 0000 的 size/alignment 规则校验并固定。`ThreadCache` 仅缓存命中 class 的请求；其他 request 精确透传给 `A`，不带 hidden header。

为命中 class 的块使用固定 header layout。即使 TLS 初始化暂时不可用，class request 仍会沿用同一规范化 upstream layout；这样释放端无需额外分配或猜测该块是否来自 cache fallback。`remote-free` 打开时 header 保存 owner descriptor；未打开时 owner 字段为空。未匹配 class 的请求不带 header，按原始 request 透传。

- header 至少包含 owner descriptor pointer（可空）、class index 和状态校验字段。Header 只用于 ThreadCache 命中 class 的路径，不覆盖未匹配 class 的精确透传路径。
- 对 class payload layout 计算 `prefix = align_up(size_of::<Header>(), class_alignment)`，`upstream_alignment = max(class_alignment, align_of::<Header>())`，`upstream_size = prefix + class_payload_size`。所有加法与对齐使用 checked arithmetic。
- upstream 返回 `base` 后，在 `base` 写 header，客户指针是 `base + prefix`。release 从原始客户 request 经固定 class 表重建同一 prefix 和 base，再按该 class upstream request 释放或缓存。
- class 表覆盖的请求使用原始 request 选择唯一 class；不同 class 的同一个 address 不会改变 owner reconstruction。`ThreadCache` 继承 `Release::try_resize` 的默认 helper，由自身分配新 header owner、复制 ranges，并按旧 header 释放旧 block；它不提供专用快速 override 或 `InPlaceResize`，因为 header 重定位与原地调整的安全性尚未建立。
- Header 不改变 payload 的初始化状态；再次分配时元素仍是未初始化字节，typed owner 负责构造对象。

启用 `remote-free` 时，如果 TLS 初始化、owner descriptor 初始化或 owner reference 获取不可用，class block 仍用相同 header layout 分配，但 owner pointer 为空；该 block 不进入 remote queue，释放直接交还 `A`。未启用 `remote-free` 时 owner pointer 恒为空，普通本地 cache 行为不变。这样 fallback 不需要在 release 时猜测 block 是否带 header。启用 class header 会增加 upstream size/alignment，因而可能比直接使用 payload layout 更早遇到 `Exhausted` 或 `UnsupportedLayout`；这属于 ThreadCache 的明确存储开销，不能归因成 TLS 初始化失败的错误改写。

### 8.3 缓存行为

每个 TLS context 的状态有 `C` 个本地固定 slot 列表。`Allocate` 在本地 class slot 命中时取出一个 base；启用 remote-free 且成功取得 owner reference 时才在 header 写入当前 owner descriptor，然后返回用户 payload pointer。cache miss 在退出 TLS closure 后调用 `A`；不得在持有 TLS 的可变借用时调用 `A`，避免重入和借用耦合。

未启用 `remote-free` 时，当前 TLS context 的 `Release` 若本地槽有空间，将逻辑释放的 base 放入本地槽；满槽或无 TLS state 时退出 TLS closure 后直接 release 到 `A`。跨 TLS context 释放归释放 context，可进入释放 context 的 cache 或直达 `A`，不保存原分配 context owner。启用 `remote-free` 时，release 只查询已初始化的 TLS state：若非空 owner pointer 与当前 TLS owner 相同，走该 owner 的本地槽；否则尝试 owner remote queue，包括释放线程没有 TLS state 的情况。owner pointer 为空、owner 已关闭、队列满或有限 CAS 扫描失败时直接 release 到 `A`。进入本地槽前先清除 header 中的 owner pointer 并归还该 block reference；本地 TLS state reference 保证这些 slot 在退出 flush 前有效。`Release` 不初始化 key/state。

每个 TLS context 的 block 保留上限（不含仍由客户持有的 live blocks）为本地 slot 的 class upstream size 之和；若 `S` 是每 class slot 上限，则其上界为 `S * Σ(class_upstream_size)`。启用 `remote-free` 时最多另有 `R` 个排队 block，排队字节上界为 `R * max(class_upstream_size)`；queue record、TLS state 与 owner descriptor 的 metadata bytes 另行计入总资源预算。所有乘加均须 checked，初始化时容量不合法则失败。总保留量随实际创建的 TLS contexts 增长。`ThreadCache` 不实现 Core `Trim`；`flush_current_thread` 只能 drain 当前 TLS context 的 remote queue（`remote-free` 启用时）并 flush 当前 context 本地 slots，不能枚举其他 contexts。Windows FLS backend 下该操作的范围是当前 fiber context，不是当前 native thread 的所有 fibers。

## 9. `remote-free`：owner-directed lock-free `MPSC`

### 9.1 语义与 queue 结构

启用 `remote-free` 后，class block 在分配时记录 owner descriptor。若 release 在 owner 所属 TLS context 发生，按本地策略缓存或返还 `A`；若 release 在其他 context 发生，则该 context 尝试把 base 与 class index 发布到 owner 的 remote slots。owner TLS context 是唯一 consumer，在后续 allocation、`flush_current_thread` 与 TLS-context cleanup 时 drain。

Queue 是固定 `R` 槽的多 producer、单 consumer 无序邮箱。释放顺序不承诺 `FIFO`；各 block 的释放互相独立。每个槽包含一个 `AtomicUsize` 状态和固定的 `RemoteRecord` storage。状态为 `Empty`、`Writing`、`Ready`、`Reading`。

Producer 对不超过 `R` 个槽各做一次 `Empty -> Writing` 的 `compare_exchange`。成功后写入 record，再以 `Release` store 将状态改为 `Ready`；该 store 是入队线性化点。所有槽都不可用或 CAS 竞争失败时，此次 enqueue 失败并走上游 `Release`。Producer 不等待槽位，不分配，不获取 `Mutex` / `SpinLock`。单次入队尝试最多扫描 `R` 个槽，因而队列尝试有固定工作上界；队列尝试失败后的上游 `A.release` 可能阻塞，所以本设计不声称整个 Core `Release` 操作是 lock-free 或 wait-free。

唯一 consumer 以 `Acquire` CAS 将 `Ready -> Reading`，复制 `RemoteRecord`，再处理该 block，最后以 `Release` store `Empty`。被缓存的 block 先转为本地 owner slot；超出本地容量的 block 直接交还 `A`。Consumer 一旦把 record 复制到自己的局部状态，就可释放 queue slot；不得在 slot 清空前重复处理 record。若转入本地 cache，先清除 block header 的 owner pointer，再存入本地 slot并归还该 block reference；owner TLS reference 保证 slot 存活到退出 flush。

槽状态的唯一合法转移为：

| 转移 | 执行者 | 含义 |
| --- | --- | --- |
| `Empty -> Writing` | 任意 producer | 独占该槽并开始写 record |
| `Writing -> Ready` | 同一 producer | 发布完整 record，入队线性化 |
| `Ready -> Reading` | 唯一 owner consumer | 取得该 record |
| `Reading -> Empty` | 唯一 owner consumer | record 已复制并处理，不再占队列容量 |

该算法不以指针作 queue head，不将节点 detach 后立即复用，因此没有 Treiber-list ABA 窗口。队列槽存储在 owner descriptor 的固定布局中；所有 class 共用同一 `RemoteRecord`，最小 client block 不需要容纳 intrusive link。每个合法槽状态只由表中所列 TLS contexts 写入。

### 9.2 Owner descriptor 生命周期与 close

Owner descriptor 由 `A` 通过固定 `Layout` 分配，包含本地 slots、remote slots、关闭 gate、producer 数和引用计数。其地址在所有引用归零前保持稳定，不放入可重用的 owner registry。

引用计数至少包含：

- owner 当前 TLS handle 的一个引用；
- 每个已交给客户且带该 owner 的活 block 一个引用；
- 每个已发布但尚未 drain 的 remote record 所保留的原 block 引用。

分配时先成功获取 owner reference，再把 owner pointer 写入 block header 并向客户返回。reference 计数溢出时不得返回带 owner 的 block。若已有本地 cached block，可将其作为 owner-null block 直接交给客户；cache miss 可用 owner-null header 从 `A` 申请。该路径不进入本地 cache，之后 release 直达 `A`，不额外返回 `MetadataExhausted`。release 在直接上游释放完成后才归还其 block reference；remote enqueue 成功后，该 reference 转由 queue record 持有，直到 owner drain 并完成 cache/store 或上游 release。

关闭 gate 使用一个 `AtomicUsize`：高位是 `CLOSED`，低位记录已进入 queue publication 的 producer。Producer 在读取/触碰 queue 前 CAS 增加低位计数；若 gate 已关闭或低位计数将饱和，就不访问 queue，直接 `A.release` 并归还 block reference。Producer 完成 `Ready` 发布或确定 fallback 后递减计数。

TLS destructor 的顺序必须为：

1. 以 `AcqRel` 原子操作设置 `CLOSED`，禁止新 producer 进入。
2. 等待已进入的 producer 数归零。这个退出同步可能受被暂停 producer 影响，不承诺硬实时；等待期间 descriptor 由 owner reference 和活 block references 保活。
3. 作为唯一 consumer drain 所有 `Ready` 槽。所有已进入 producer 都已结束，因此不存在 `Writing` 槽。
4. 将本地 cache slots 全部按精确 class storage request release 给 `A`；TLS context 退出不保留 cache block。
5. 清空 native TLS 槽，释放 TLS handle 状态，然后释放 owner reference。

若仍有客户持有的块，owner descriptor 保持为 `CLOSED` 并留在 `A` 中。之后的释放读取该 descriptor、发现 `CLOSED`，直接释放到同一 `A` 并归还 block reference。最后一个 reference 归零的线程负责恰好一次释放 owner descriptor。因为每个可能访问 descriptor 的活 block 先持有一个 reference，descriptor 不会在迟到释放仍可能读取时被释放。

线程异常退出但平台没有运行 TLS destructor 时，可能永久保留 owner state 与 cache blocks；descriptor 不会被回收或复用，remote queue 满后释放仍可走上游 fallback。此情形可能泄漏资源，但不得造成 use-after-free、丢失 block 或重复 release。

### 9.3 Memory ordering 与安全边界

- `Empty -> Writing` CAS 使用 `Acquire` / `AcqRel`；Producer 写完 `RemoteRecord` 后对 `Ready` 使用 `Release`。
- Consumer 以 `Acquire` 观察 `Ready`，再读取 record；`Reading -> Empty` 使用 `Release`。
- close gate 的 producer admission / `CLOSED` 发布使用 `AcqRel`；owner 只有在 closed 且 producer count 为零后执行终态 drain。
- reference acquire 使用不会回绕的 CAS；release 使用 `AcqRel fetch_sub`。只有返回旧值为 `1` 的线程可以释放 descriptor。
- 客户 release 的 Core precondition 仍要求 exact owner request。header reconstruction 属于 wrapper 内部 unsafe 实现边界；每个 class 的前缀、size、alignment 与状态均须由单一 helper 计算。
- queue full、竞争失去、owner `CLOSED`、metadata 不可用都只能转到相同上游 `A` 的精确 release；不得返回 Core error、丢弃 record、把 block 放到另一分配域或从地址范围猜 owner。

`remote-free` feature 仅在 TLS destructor 与经审核的 lock-free pointer-width `AtomicUsize` target matrix 同时成立时导出。`target_has_atomic` 的可用性不是唯一证明；每个 target 还须确认 `AtomicUsize` CAS 不由隐藏锁或分配调用实现。无此能力时基础 thread-local `Cache` 仍可用。

此处的 lock-free 范围仅指槽状态与 producer admission 所用的原子操作；队列满、owner closing 或 metadata fallback 会调用 `A.release`，其进展保证继承自 `A`。Owner close 等待已准入 producer 归零，也可能因被暂停的 producer 延迟；这不提供析构延迟上界或硬实时保证。

## 10. `allocx-stats`：统计与 `Inspect`

### 10.1 现有 Stats 的口径

`allocx-stats::Stats<A>` 在其 wrapper 边界记录客户 request 的 live requested bytes、live blocks、peak bytes、失败 request 和 Core `ErrorFlags` 分类；`Resize`、`InPlaceResize`、`Trim` failure 另有计数。计数溢出饱和并设置标志，不影响 allocator 操作。每个最终失败的 `Allocate` request 只增加一次 `failed_requests`；`ErrorFlags` 对每种不同类别最多各计一次。由内层 `Fallback` 已恢复的 primary failure 不穿过 `Stats` 时，不计为最终客户失败。

错误类别扩展 counter 名称为 `allocx-stats::failed_exhausted`、`failed_unsupported_layout`、`failed_quota_exceeded`、`failed_metadata_exhausted`、`failed_would_block`、`failed_corrupt_state` 和 `failed_backend`。Core 对 `MemoryStats.counters_saturated` 的定义覆盖该节点报告的计数。`StatsState::core_saturated` 汇总 Core 计数、错误类别计数及 `resize_failures`、`in_place_resize_failures` 和 `trim_failures` 的饱和位。

`Stats` 使用 `Cell`，默认是单线程状态，不能因 `A: Sync` 而声称 `Stats` 为 `Sync`。需要同时共享时，把整个 `Stats` 放在 `AllocMutex<Stats<A>>` 或其他经审计同步组件内。

### 10.2 Inspect 与 Cache 指标

`Inspect` 使用调用方提供的固定节点和 counter buffer；输出截断通过 `InspectReport` 表示，不扩容、不分配。各 wrapper 节点代表其观察边界，不同层 counters 不要求全树在同一时刻原子一致。每个扩展 counter 独立饱和并在 `InspectCounter` 上报告饱和；`MemoryStats.counters_saturated` 同时反映本节点已输出的所有 Core 与扩展计数的饱和状态。

现有 `Cache` 使用稳定 crate-qualified 名称：按 class index 输出 `allocx-cache::cached_blocks`，并输出全局 `allocx-cache::hits` 与 `allocx-cache::misses`。`ThreadCache` 增加 `allocx-cache::remote_enqueued`、`allocx-cache::remote_drained`、`allocx-cache::remote_fallback`、`allocx-cache::tls_fallback` 和 `allocx-cache::owner_close_waits`；按 class 输出的 counters 使用同一名称与 class `instance_index`。`ThreadCache` 的 `Inspect` 不枚举 TLS contexts，而由固定共享计数记录跨 context 汇总值；这些 counters 可分别精确或饱和，但来自不同原子采样点时不构成事务快照。每个 counter 饱和后保持 `usize::MAX` 并设置对应饱和标记。统计写入不能使 `Release` 失败。

`ThreadCache` 不在没有可证明一致性的情况下伪报 exact live bytes。它可以报告 local cached/queued retained bytes；若多字段来自不同原子采样点，文档须说明它们各自精确、但组合快照非事务一致。Core `MemoryStats` 的 unavailable field 用 `None`。

### 10.3 包装顺序与校验

`Stats<ThreadCache<A>>` 记录客户穿过 cache 的逻辑 request；`ThreadCache<Stats<A>>` 记录 cache miss、TLS/owner 元数据和 flush 穿过 Stats 的上游请求。二者均有意义，但统计不可互换。Stats 的 `Inspect` 子树应保留本地节点和 inner 子树；wrapper 不复制 inner counters 后再求和。

M4 不修改 Core `Inspect` schema，也不增加统一全局事件总线。应用若需事件导出，应把固定大小 `Inspect` snapshot 复制到调用方拥有的缓冲区，再由应用处理。

### 10.4 AtomicStats

`allocx-stats/atomic`（facade：`atomic-stats`）增加固定内联记录的 `AtomicStats<A, N = 1>`。根调用用 0 号片；`lane(i)` 只选外层统计片。`allocx-stats/quota-lanes`（facade：`quota-stats-lanes`）为 `AtomicStats<ShardedQuota<A, N>, N>` 增加 `quota_lane(i)`，一次选定两层。外层统计能看到配额拒绝；反过来不能。共享要求 inner 自身为 `Sync`；借用句柄不能调用 `Trim`。只有同一实例的不同片才能交接 owner。不要按线程退出清零记录。

**统计语义。** 每片以模 2^usize::BITS 的余数保存成功请求的字节和块数净变化。跨片归还时允许本片从零减；单片值不是 live。对所有片求模和，只有经共同观察窗口验证后才解释为精确值。在受支持的平坦地址空间中，非空、非零、两两不重叠的客户块在静止时总大小及数量都可表示。只适用于客户逻辑请求，不统计物理峰值、内层双块复制或 cache retained。失败请求、七种错误类别、resize / in-place / trim 分别保持 §10.1 的统计边界。事件逐片饱和，聚合再检查溢出；恰好等于 MAX 不算溢出。节点饱和位不依赖输出缓冲容量。

`PeakMode::Off` 不写共享峰值，读作 `None`。`Exact` 按成功操作在一个全局 CAS 字上提交净变化的顺序计峰值，以本次 CAS 产生的值更新最大值，不能重读可能已减少的 live。inner 刚归还、外层尚未记账的块仍可能计入峰值；无法表示后以 MAX 和粘性饱和位报告，不影响独立 live 余数。它不是提交内存量，也不是各片局部峰值之和。

**共用观察协议。** 两种并发包装各自拥有一个 `allocx-observe` 探针，协议字和数据均为 SeqCst 原子。写者只登记自己的发起片，覆盖调用 inner、跨片收拢及回滚；计数从零或正数加一，若遇读标记 ARMED 则直接改为 1，退出时只减计数，绝不补回标记。计数逼近保留值后粘性停用共享采样，不回绕。读者只尝试一次 reader 闸门，逐片将 0 改为 ARMED；全部成功才采样，最后逐片条件清理。任何标记丢失即舍弃结果，包括采集中看似非法的混合读；不能据此污染业务状态。读者互斥，故标记不能被另一读者重建。成功时从最后一次标记到第一次验证之间，所有片必有共同无写窗口。写者不访问 reader 闸门，读者停顿不阻挡写入。

`try_snapshot` 区分 Busy、Disabled 和不可信账本 Corrupt。独占 `snapshot_mut` 重置探针而不清账，不能治愈已损坏的余额。`Inspect` 采样失败时动态字段为 `None` 并报告 `snapshot_available=0`；扩展缓冲满仍遍历可输出的子节点。节点之间没有同时刻保证，inner.inspect 也未承诺无阻塞。持续写入下共享快照可能一直不可用。

两种新包装仅在具备指针 CAS 的 Linux x86 / x86_64 / aarch64、Android aarch64 和 Windows x86_64 导出；构造可在静态存储中常量求值。它们不替换旧类型，不隐式启用外部堆、OS 锁或 TLS。参见[安全审查](../safety/accounting-review.md)和[实测边界](../benchmarks/sharded-accounting.md)。

## 11. `allocx-vm`：虚拟地址、commit 与回收

### 11.1 类型与状态

`allocx-vm` 管理 OS virtual address reservation，并可实现 `ExtentSource`。其接口至少区分：

- `Reservation`：已保留、地址稳定，但不一定已进入 source 可供分配的状态。
- `Committed range`：VM source 当前可供 CPU 读写并作为 Rust allocation backing 的页范围。这里的 committed 是 source/platform 状态，不承诺物理页已驻留或有不可超额承诺的 backing。
- `Extent lease`：由 `VmSource` 发给下游 engine 的线性所有权；释放前不得 decommit/unmap。
- `Reclaim report`：显式 decommit 进展、失败原因及未完成字节。

`Reservation` 不实现 `Allocate`。未 commit 的页不得返回给 `Buddy`、`Slab`、`Arena` 或集合。

### 11.2 无隐藏 metadata 与 extent acquisition

`VmSource::try_new` 必须显式接收 reservation 大小及 caller-owned page-run metadata。metadata 容量不足、布局溢出、OS page size 无效或 reservation 失败均在构造时返回固定错误并保留调用方 metadata owner。页状态以固定 bitmap / run table 表示，不用 Rust global allocator。

页面状态至少区分 `ReservedFree`、`CommittedFree` 和 `Leased`。`ReservedFree` 表示页属于 reservation、未租给下游且 source 未将其记为 committed；它不跨平台保证页当前不可访问。`CommittedFree` 表示页已按该 backend 的 commit/activation 语义准备好，但尚无下游 lease；`Leased` 表示页正由唯一 `Extent` 持有。`try_acquire` 按实际 OS page granularity 向上舍入并检查溢出，在固定状态表内选连续虚拟页；`ReservedFree` 页先 commit/activate 成可访问状态，`CommittedFree` 页可复用。返回的 `Extent` base 必须满足原始 request 的 alignment，而不只是 OS page alignment；当 alignment 大于 page size 时，backend 必须在 reservation 中寻找满足该 alignment 的 page run，并用 checked arithmetic 计算对齐地址、覆盖页数及 reservation 边界。若没有足够的对齐连续页，返回固定 source error，不得降低 alignment 或发布部分 lease。对齐 padding 不属于 lease，仍由 source 管理。只有全部检查与必要 OS 操作成功后才发布 `Extent` lease。若部分 commit 成功但整个 extent 未能取得，source 不发布部分 `Extent`；已成功页记为 `CommittedFree` 供后续重用或显式 decommit。`try_acquire` 仍按 `ExtentSource` 固定错误返回，状态表和 `Inspect` 反映 source 已知状态；不得让 source bookkeeping 与其已知的 OS 操作结果失配。

成功 extent 是稳定、可写、连续的虚拟地址区间，不蕴含物理连续、resident、锁页、DMA 或 NUMA placement。OS overcommit 下 commit 成功不保证后续每次访问都能避免系统级 OOM。

### 11.3 Release、decommit 与 close

`ExtentSource::release_extent` 只将无 live derived block 的 lease 标记为 `CommittedFree`，不调用可能失败的 decommit 或 unmap。它不得使任何已提交页失效。

`try_decommit_free(target_bytes)` 是单独的 fallible 维护 API，只选择 `CommittedFree` 页。只有 backend decommit/discard 操作成功后，metadata 才转为 `ReservedFree`；失败页保留为 `CommittedFree`，可稍后重试。报告区分已处理字节、仍 committed 字节和 backend error；“已处理”表示 backend 接受了该状态转换，不表示可证明同量物理页已返还 OS。部分进展必须可见。

Linux 匿名私有映射的 `madvise(MADV_DONTNEED)` 会丢弃当前页内容，后续访问仍可成功并按需得到零页；它本身不会像 Windows `MEM_DECOMMIT` 一样令地址不可访问。因此 Linux backend 的 `ReservedFree` 可继续映射且可访问，但已不属于下游 lease，不能被用来声称物理驻留量或保证物理回收。Windows `VirtualFree(MEM_DECOMMIT)` 的地址访问语义不同；API 名称相近不表示两种状态转换完全等价。平台报告应按各自可验证的 source 状态计数，无法精确测量 Core `source_committed_bytes` 时返回 `None`。

显式 `try_close` 仅在没有 `Leased` extent 时尝试释放 reservation；失败时返回保留 source owner 的错误。若 Rust `Drop` 遇到仍 `Leased` 的 extent 或 OS release 失败，不得 unmap 活 extent；可保留映射并泄漏 OS resource，以避免已返回 Rust pointer 变悬垂。应用应在 owner 生命周期结束前显式处理 decommit/close 报告。

VM source 的维护报告不等同于 Core `TrimReport`。Core `Trim` 的 `bytes_released` 表示返回到下一 source 的存储；OS decommit 是另一层操作，不能将 VM release/decommit 字节重复累加。

### 11.4 目标 API

`allocx-vm` 通过 `VmPlacement`、`VmPlacementKind` 和 `VmSource::try_configure_placement` 暴露不含 NUMA crate 类型的 capability。配置要求没有 committed page 或 live lease，因此会在下一次 page activation 前生效；`allocx-numa` 将自身 `NumaPolicy` 转换为 VM request，配置成功后再交付 extent。这样 numa 依赖 vm，不形成反向依赖。请求失败后 source 不发布 extent；best-effort 恢复会丢弃旧 reservation 并重新建立默认 reservation，避免保留一个策略状态不确定的 range。

M4 初始平台适配目标为：

- Linux / Android：匿名 `mmap` reservation、`mprotect` / access transition 与 `madvise`-based page discard；discard 不是解除映射，也不保证物理页实际释放。系统调用与 `errno` 通过 target-local `FFI` 映射。
- Windows：`VirtualAlloc` reserve/commit、`VirtualFree` decommit/release。
- 未列 target 暂不导出 `VmSource`；不得 fallback 到 `System` 或标准 allocator。

实际实现须针对目标验证页大小、地址对齐、错误码映射、commit/decommit 失败后内核状态、32/64-bit 差异及 `no_std` link。不同 OS 的 VM 保证不能仅凭函数同名视作等价。

## 12. `allocx-numa`：显式 placement policy

### 12.1 Policy

NUMA policy 在 source/page acquisition 层生效，不加入 Core `AllocRequest`。v1 提供显式的 `Default`、`LocalAtFault`、`Preferred(node)`、`Bind(node set)` 和 `Interleave(node set)` policy；node set 由调用方固定存储提供，不在配置或分配路径动态分配。

- `Default`：继承当前 thread memory policy；未设置时由 OS 使用系统默认策略。
- `LocalAtFault`：尝试将首次物理页放置在发生 fault 的 CPU 所在节点。
- `Preferred`：请求优先节点，backend 可按显式策略降级。
- `Bind`：只允许从指定 node set 选择；unsupported 或不可满足时失败。
- `Interleave`：按 OS 支持的节点集合交错 placement；不能仅因 source 从多个 node 申请就声称已 interleave。

`Strict` 与 `BestEffort` 是 policy 的显式属性。`Strict` 在 backend 不能表达或安装所请求的策略时失败且不发布 extent；`BestEffort` 可退回 `Default`，但必须标记降级原因。两者描述策略配置结果，不保证 OS 实际 page placement。

### 12.2 后端适配和保证

策略变体是平台无关的请求词汇，不表示每个 backend 都支持每个变体。backend 必须按实际 API 语义声明支持项；不支持的变体返回固定 `Unsupported` 结果，不能近似映射成另一种策略：

| Policy | Backend 最低语义 |
| --- | --- |
| `Default` | 不安装额外策略并使用目标 OS 默认行为。 |
| `LocalAtFault` | 仅当 API 提供局部首次触页策略时支持；不得把 CPU affinity 当作内存 policy。 |
| `Preferred(node)` | 将 node 作为首选位置；OS 接受请求不代表所有物理页都会落在该 node。 |
| `Bind(node set)` | 只有 API 能限制分配到给定 node set 时才支持；仅提供 preferred node 的 API 不满足该语义。 |
| `Interleave(node set)` | 只有 API 能对该 range 按 node set 交错放置时才支持；多个 node 分别申请 extent 不构成 interleave。 |

当前 v1 backend support 冻结如下：

| VM target | 支持策略 | 实现与边界 |
| --- | --- | --- |
| Linux x86_64 / aarch64，kernel 3.8+ | Default、LocalAtFault、Preferred、Bind、Interleave | `mbind` syscall range policy；node mask 由调用方固定存储提供，最多表示 node 0–4095。策略安装在 `mmap` reservation 后、首次 commit/activation 前。Linux `move_pages` 仅用于显式诊断 query。 |
| Android x86_64 / aarch64 | Default | 不启用 `mbind` 或 placement query；当前不冻结 Android kernel/API level 的 NUMA 语义。 |
| Windows x86_64 | Default | 当前 `VirtualAlloc` reservation 生命周期不能在既有 range 上安装 NUMA policy；`VirtualAllocExNuma` / `VirtualAlloc2` 的 Preferred 能力暂不导出，Bind/Interleave 也不做近似映射。 |

该矩阵表示 backend 能否表达对应 policy 的语义，不代表当前机器具有多个 online nodes，也不代表 kernel 一定接受某次 node mask。Linux syscall 不可用、node 不存在或权限不允许时，Strict 返回 backend failure；BestEffort 释放旧 reservation 并建立 OS-default reservation，然后报告 `BackendRejected`。不支持策略则 Strict 返回 `UnsupportedPolicy`，BestEffort 报告 `UnsupportedBackend`。Windows `WaitOnAddress` 的最低版本不能推导出 NUMA policy 支持。

策略必须在页面可能被 first-touch 前安装。调用线程、CPU affinity 与内存节点是不同状态；`LocalAtFault` 不设置线程 affinity。

Core `ExtentSource::try_acquire` 成功时只能返回 `Extent`，不能携带成功时的 placement report。因此 `NumaVmSource::try_acquire_with_report` 返回具名 `PlacementOutcome { extent, report }`。`PlacementReport` 是固定大小 DTO，包含请求策略标签和接受/降级结果，不复制调用方 node set。实现 `ExtentSource` 的适配路径将成功的 BestEffort 降级 acquisition 累计到固定 `Inspect` counter `allocx-numa::placement_degraded`。不得文档暗示通用 `ExtentSource::try_acquire` 本身返回了报告。

报告区分“请求已由 OS 接受”与“placement 已观测”：`PlacementResult::Accepted` 表示平台调用接受了指定 policy，不代表实际物理 placement；Linux 的 `NumaVmSource::observe_placement` 通过 `move_pages` 显式查询单页节点。query 可能因页尚未 resident、权限或 kernel 限制返回 unavailable。请求接受和查询值均不代表永久驻留、物理连续、永不迁移、内存压力下必然成功或管理员改变系统配置后的行为；普通 allocation fast path 不扫描全区域。

NUMA source 不做隐式自动 node selection、热迁移、负载采样、thread pinning 或失败后偷偷换节点。若 wrapper 使用 `BestEffort`，`Inspect` 必须暴露退化计数。Strict policy setup failure 返回固定大小 `NumaInitError`，并保留 source；VM commit/activation 等 acquisition backend failure 继续通过固定 domain/code 的 `SourceError::Backend` 返回。unsupported policy 在 source 构造时由 Strict 拒绝，或由 BestEffort 明确降级到 Default。

`HomeHint` 返回的节点编号只能表达首选片，不是 NUMA 放置策略或归还凭证。严格局部性要求独立来源、正确 first touch 和真实驻留验证；必要时禁用跨片探测。不能仅凭分片测试声称 VM 预留可跨线程，或声称真实 NUMA 加速。

### 12.3 与 VM 的关系

`NumaVmSource` 通过 `allocx-vm` 的 placed acquisition capability 配置 placement，并实现或包装 `allocx-source` 的 `ExtentSource`。`allocx-vm` 只接收 VM 层平台无关 request，不依赖 `allocx-numa`；`allocx-numa` 负责验证 node set 并转换 policy。策略影响新 commit/activation 的页，不会自动迁移已经提交或已有活 block 的页面。decommit/discard 后重新 activation 才可重新应用策略。

如果平台不能保证指定策略与 VM API 的组合语义，`allocx-numa` 不导出该严格组合；调用方可显式选择 `BestEffort` 或普通 `VmSource`。物理页、HugeTLB、large page、DMA、锁页和 page migration 不属于本 RFC 的隐含能力。

## 13. 安全、auto traits 与资源限制

### 13.1 Unsafe 边界

新增 unsafe 仅限于：`RawMutex` 的 tagged-pointer LIFO waiter 压入/摘除、`FifoRawMutex` intrusive queue 的 pinned 指针链接、head/tail 更新与直接 handoff、固定栈 waiter 的发布/摘链与 OS event 地址转换、`unlock` 配对、VM address/extent FFI、`ThreadCache` header 指针回退、TLS raw pointer 与退出 callback、`ThreadCache` owner reference/remote slot 状态机，以及必要的 `Send` / `Sync` 实现。每个 unsafe 边界都须具备局部 SAFETY 说明和 RFC 0001 的 Core invariant 对照。锁审查须分别证明 tagged-pointer provenance 与 FIFO gate/head/tail 线性化顺序，并证明节点在摘链和 wake 最后访问前不会移动、销毁或异步取消。

`ThreadCache` header 所有字段只能从 `ThreadCache` 对应 class 的上游块推导。release 必须先由原始 request 选择 class，再读取 header；不得通过搜索地址区间恢复 owner。header 或 slot 状态损坏时隔离该块，不得用 unchecked pointer 继续释放或把不确定 owner 交给 `A`。

### 13.2 Auto traits

- `Mutex<A>`、`FairMutex<A>`、`AllocMutex<A>`、`FairAllocMutex<A>`：`A: Send` 时可 `Send + Sync`；不得要求 `A: Sync`。
- `MutexGuard<A>`：不实现 `Send`；只有 `A: Sync` 时才实现 `Sync`；其借用 lifetime 不超过 `Mutex`。
- `ThreadCache`：只有在上游 `A: Sync`、TLS key descriptor 和 owner state 共享语义已审计后才实现 `Sync`。
- `LocalKey<T, A>`：`T: Send + 'static`；只有平台 key 可安全并发读写不同 TLS context 槽位、descriptor 生命周期静态且 callback 状态受保护时才实现 `Sync`。`T` 不要求 `Sync`，因为同一 context 的访问由 `in_use` 状态串行化。
- `VmSource` 和普通 `VmReservation` 默认 `!Sync`；如后续实现共享访问，须同步 page state 与 mapping lifetime。
- Numa policy 的纯配置 DTO 可 Send/Sync；不据此推导底层 source 可并发访问。

任何 allocator wrapper 的线程安全都只覆盖 allocator metadata；不扩大 collection、用户对象或返回 payload 的 `Send` / `Sync`。

### 13.3 资源上界和失败原子性

TLS key 数量、每线程 class slots、每 owner remote slots、owner state bytes、VM reservation、page metadata、NUMA node mask 均有显式容量。metadata 不可用时在返回 pointer 之前选择可证明的 direct path 或返回固定分配错误；release 和 TLS destructor 不得因容量问题丢失块。

线程数变化会改变 `ThreadCache` 保留上界。owner state 对仍活的 client blocks 保持引用，即使 owner 已退出；这些 block 未释放时，相应 metadata 无法回收。OS 线程被不运行 destructor 的方式终止时可泄漏缓存状态。文档须把该资源成本公开。

### 13.4 重入与锁顺序

Allocator 上游不得回调同一 `ThreadCache` 或分配器锁。TLS initializer 可调用显式上游，但不能递归构造同一 `LocalKey`。分配器锁持锁期间只调用其内层 allocator capability；内层不得回头获取此锁。多锁组合由应用固定全局顺序。allocator 不运行用户代码，因此不应在临界区内触发用户析构。

## 14. 验证、平台矩阵与性能基线

### 14.1 构建与依赖矩阵

- Rust `1.100.1` 与当前 stable；每个新 crate 单独 `no-default-features` 构建。
- 默认 workspace 依赖图不加入 `allocx-lock`、TLS `FFI`、VM `FFI` 或额外 OS runtime。
- M4 feature 单项与组合分别检查；不支持 target 的能力必须 compile-fail 或不导出。
- `allocx-lock` 冻结 target 与共享 ABI backend 见 §5.2、§5.4：Linux x86_64、Linux aarch64、Android aarch64 和 Windows x86_64。两种 raw mutex 都要求 pointer-width CAS、32-bit waiter event atomics、对应 park/wake API 和可靠的进程终止原语；不满足 atomic gate 或 target matrix 的构建不导出它们。Linux x86_64 已通过真实 wait/wake 测试；其他目标仍须在对应 runner 完成真实 OS 集成验证。TLS、VM 等其他 M4 capability 的平台矩阵仍按各节审议。
- 最小 `no-alloc` binary 验证 `core` 与单线程组件不需要 global allocator；OS features 验证 link map 中没有 Rust `alloc`/`std` shim。

### 14.2 Mutex 验证

`RawMutex` 与 `FifoRawMutex` 各自的生产状态机均由 Loom backend 替换原子与 wait/wake 原语进行建模。LIFO 模型覆盖 tagged-pointer CAS、LIFO 摘链、barging 与四态通知协议；FIFO 模型覆盖队列两端更新和直接 handoff、状态 gate 与 waiter 入队/unlock 的交错、`park` 的 `0→1` armed CAS 与 unlock `swap(2)` 的两种先后顺序、wake 完成前 waiter 不返回，以及晚到者和 try_lock 不能越过队首。Native backend 由真实 OS wait/wake 集成测试验证。

竞争测试覆盖单线程、多个 producer、长临界区、无饥饿承诺声明、`try_lock` 和 unwind guard release。模型及交错测试覆盖：

- LIFO `RawMutex` 的 tagged-pointer CAS 竞争、头部入队/摘除、barging 期间互斥性与节点生命周期正确；
- `FifoRawMutex` 的 `QUEUE_GATE` 保护 tail.next/head/tail 更新、unlock 摘除、最后节点到空队列和 grant 后新 waiter 入队交错均不丢失、不重复 waiter；
- waiter 在 OS wait 前后与 unlock 并发；事件先置位后进入 wait 时不得丢失唤醒；
- Linux futex 的 `EINTR`、`EAGAIN` 和虚假唤醒，以及 Windows wait 的值变化和虚假唤醒均回到事件字检查；
- FIFO `try_lock` 仅在状态字为 0 时成功，队列 gate、锁持有或 handoff 状态下失败；后来的 `lock` 不能越过已发布 waiter；
- FIFO unlock 只从 head 摘除，保留 `LOCKED` 并恰好 grant 队首一次；空队列 unlock 才清除 `LOCKED`；
- `Acquire`/`Release` 建立队列链接可见性、前后持有者的数据可见性；
- waiter 不会在释放方 OS wake 返回及 `park = 3` 发布之前释放栈节点；释放方在该最终 store 后不再访问节点；
- armed CAS 与 unlock swap 的任一先后顺序都不丢失唤醒；未 armed 的旧值 0 不调用 wake，旧值 1 恰好调用一次 wake；
- waiter 被授予锁后不会重新 CAS 竞争或重入队；直接 handoff 期间 `try_lock` 不得取得锁；
- waiter 节点在整个链入区间保持固定地址，摘链前不会离开栈帧；异步取消/强制终止受契约禁止或由单独清理协议覆盖；
- waiter 指针直接来自固定栈节点，链接、摘链和解引用都保留有效 provenance；pointer-width CAS、指针原子和 32-bit event atomic 没有隐藏锁或分配；
- 普通 waiter 链接、tail/head 转换和栈节点生命周期通过 Miri 覆盖；Loom 状态模型在常规测试运行；
- `A: Send + !Sync` backend 可由 `AllocMutex` / `FairAllocMutex` 安全共享；
- `RawMutex` 与 `FifoRawMutex` 销毁都不与 `lock/wait/wake` 并发；
- OS primitive 路径无 Rust global allocator、`std`、`alloc` 或包装 allocator 调用；
- 分离的事件模型验证异常返回只分派一次、不重试、不补写 3；Windows mock 只在 FALSE 后读取一次错误码。测试替身不在真实队列上拦截终止决策；
- 注册与诊断槽分别验证竞争、写入中重入以及已发布记录不可覆盖。生产终止入口只由隔离子进程中的工作线程以预设错误调用，父进程校验退出状态和超时；不诱发实际 OS 错误。Loom、Miri、QEMU user-mode 及 Wine 不能代替原生进程终止验证。

### 14.3 TLS 与 ThreadCache 验证

覆盖 key 初始化并发、key 数量耗尽、`pthread_setspecific` / `FlsSetValue` 失败、TLS context 隔离、递归访问、closure 引用不能逃逸、Linux pthread state 随 native thread、Windows FLS state 随 fiber（包括受同步保护的 fiber 迁移）、状态分配失败回退、`Release` 不初始化 TLS、class 重建一致、cache 满 direct release、精确退出 drain 和不运行 destructor 的资源泄漏边界。

Remote-free 额外覆盖多个 producer 同时发布、每个 record 不丢不重、slot 状态转换、queue full fallback、CAS 竞争失败 fallback、连续 drain、owner close 与 producer admission 竞态、close 后迟到 release、owner state 引用恰好归零、TLS destructor callback 不 unwind、header alignment/prefix/owner reconstruction、所有 class 包括最小类，以及 pointer-width `AtomicUsize` target gate。

并发模型验证必须显式枚举 close、Ready 发布、consumer claim、owner ref decrement 与迟到 release 的交错。多 producer stress 不能替代内存序与 owner lifetime 的论证。Miri 用于可覆盖的 raw-pointer/slot 状态测试；OS destructor 和 wait/wake 必须在真实目标集成测试。

### 14.4 VM / NUMA 验证

VM 测试覆盖 page-size 校验、地址/长度溢出、reservation 重叠、commit 部分失败、extent 唯一 lease、release_extent 后仍可访问已提交页、decommit 仅处理无 lease 页、decommit 失败保留状态、close 时活 extent 拒绝、OS release failure 不使活 pointer 悬垂、overcommit 限制说明以及 no-alloc link。

NUMA 测试验证 node mask、Default acquisition/report、Strict failure、BestEffort 降级及 source recovery；backend support matrix 逐 target 声明 Default、LocalAtFault、Preferred、Bind、Interleave 能力。Linux x86_64 当前通过 `move_pages` 在真实硬件观测 placement；双节点 QEMU guest 已验证 Default placement query 和跨节点 remote-read。真实多节点硬件上的 Bind/Interleave 与 remote placement 性能仍待测量。只有实际平台 query 可用时才将 placement benchmark 作为事实；模拟器结果不得声称硬件局部性。

### 14.5 Benchmarks

| 范围 | 必须记录 |
| --- | --- |
| `RawMutex` / `FifoRawMutex` / `Mutex` | LIFO 与 FIFO 原始锁在无竞争/不同竞争度下的吞吐、CPU 时间、p50/p99/p99.9/max acquire 延迟、wait/wake 调用数、active-call demand 与实际 waiter 队列深度；FIFO handoff 按队首、队尾和 late arrival 分开报告；历史数据见 [原始基线](../benchmarks/raw-mutex-baseline.md)，另见[终止策略回归复测](../benchmarks/raw-mutex-fatal-policy.md) |
| `ThreadCache` | `TLS` lookup、cache hit/miss、上游请求数、每线程 retained bytes、线程数量变化 |
| `Remote-free` | producer 数变化下 enqueue/drain/fallback、p50/p99 release latency、队列容量与 fallback 比例 |
| `VM` | reserve/commit/decommit 延迟、地址保留量、commit 和 decommit 部分失败 |
| `NUMA` | 节点 placement、first-touch 与 remote access 吞吐，记录 CPU affinity 与系统配置；当前 Linux x86_64 单节点结果见 [`numa-baseline.md`](../benchmarks/numa-baseline.md)，无 remote-node 数据 |
| `Stats` | 无统计与 `Stats` wrapper 的请求成本、inspect buffer 大小和截断成本；当前本机结果见 [`stats-baseline.md`](../benchmarks/stats-baseline.md) |

结果记录编译器、版本、目标 OS/kernel、CPU、线程绑核、page size、随机种子、class 表、owner/queue 容量及上游 allocator。不得在没有实测时承诺优于 `SpinLock`、全局 allocator 或平台默认分配器。

## 15. 实施顺序与验收

实施按以下顺序推进；后续阶段不得绕过前一阶段的生命周期审查：

1. [x] `allocx-lock`：冻结 target raw-lock contract 与共享 ABI backend；`RawMutex` 保持 LIFO，另提供 FIFO `FifoRawMutex`；完成 wait/wake 交错模型验证和 `no-alloc` link 检查。
2. [x] `allocx-sync` `Mutex` 与 FIFO `FairMutex`：实现 RAII guard、`A: Send` auto-trait 边界；0.3 由专用分配器锁转发 Core 能力。
3. [x] `allocx-tls`：实现静态 `LocalKey`、fallible initialization、reentrancy sentinel 和目标 destructor integration。
4. [x] `ThreadCache` 基础策略：static storage 初始化、class header、固定本地 slots、失败直达上游、退出 flush。
5. [x] `remote-free`：实现固定状态槽 `MPSC`、owner references、close/drain/fallback；完成独立 unsafe review 与并发状态机 review，记录见 [`remote-free-review.md`](../safety/remote-free-review.md)。
6. [x] `Stats` 接入：记录 `ThreadCache` counters、`Inspect` buffer 截断与饱和；不修改 Core schema。
7. [x] `VM` source：caller-owned page metadata、reservation/commit/decommit、extent lease 和部分进展报告；Linux x86_64 运行及 no-alloc link 测试通过，Android aarch64 与 Windows x86_64 编译通过。
8. [x] `NUMA`：明确支持的 VM policy backend、strict/best-effort 结果、可见降级、Linux x86_64 真实硬件测量及双节点 QEMU remote-read 验证；原生多节点硬件测量仍待补。

M4 进入可验收状态的条件：

- [x] `allocx-lock` 与 `allocx-sync` 分层，`Mutex`、`FairMutex` 与两种 raw lock 在不支持 target 不导出，默认 feature 不变。
- [x] `Mutex`/guard 满足 `A: Send` 边界；所有 Core wrapper 在锁内完整转发，`Release` 阻塞完成、无 `WouldBlock`、无分配且不 unwind。
- [ ] Linux/Android 和 Windows 的每个列入 target matrix 的 raw lock backend 通过真实 wait/wake 集成与 lost-wakeup 验证。
- [ ] TLS key、per-thread state allocator、reentrancy、static key lifetime、失败恢复及 OS exit destructor 契约实现并通过真实平台集成。
- [x] `ThreadCache` class 表和每线程 slots 固定有界；metadata failure 和 TLS failure 不改变客户 allocation 的上游错误语义；`Release` 不创建 TLS state。
- [ ] `remote-free` feature 只在审计通过的 TLS destructor 与 lock-free pointer-width `AtomicUsize` targets 导出。
- [x] remote queue 线性化点、memory ordering、无 ABA 证明、owner reference、close gate、迟到 `Release`、队列满 fallback 和线程退出 drain 完成独立审查；Android/Windows TLS destructor 集成仍待各平台 runner 验证。
- [x] 每个 class header 从 exact request 可安全重建；队列和 metadata 耗尽时 block 仍恰好一次交回同域上游。
- [x] `ThreadCache` 缓存总量、owner state、remote slots 有可计算上界；`Inspect`/`Stats` 的口径与 wrapper 顺序文档一致。
- [x] `Stats` 保持 fixed-size、no-allocation，类别失败与饱和语义符合 RFC 0000/Core；`ThreadCache` 未测准的字段报告 `None`。
- [x] VM 只向 allocator 暴露可访问的 committed extent；release_extent 无 OS decommit；显式 reclaim 报告部分进展；活 lease 不会被 Drop/unmap 变成悬垂指针。Android/Windows 运行集成、各目标 no-alloc link 与独立 unsafe review 仍待完成。
- [x] NUMA Strict/BestEffort 和 Default/Local/Preferred/Bind/Interleave 均有明确 backend support；降级可观察，不宣称 CPU affinity 或永久驻留。双节点 QEMU remote-read 已记录，原生多节点硬件测量仍未完成。
- [ ] 所有 M4 crate 通过无 `std`/`no-alloc` link、依赖闭包审计、target support checks、unsafe review、并发模型测试及实测平台 integration。
- [x] 发布的性能 baseline 包含竞争、保留量、remote fallback、VM reclaim、NUMA placement 和 Stats/Inspect 开销，且不把优化选项加入默认 feature。

当前状态：设计草案。实现、测试、OS capability 审计与 unsafe review 完成前，不得将 M4 标记为 Implemented。

## 16. 取舍与未决事项

### 16.1 取舍

- 固定槽 queue 让每个 producer 有界完成，不使用动态节点与 ABA 标签；代价是有限队列容量、无 `FIFO` 顺序和竞争时更频繁上游 `Release`。
- owner descriptor 在最后一个 block reference 释放前保留，避免 owner 线程退出后悬垂。长期存活或忘记释放的 block 会保留 descriptor 与其 metadata。
- TLS key 是进程期资源，避免跨线程枚举状态和删除 key race；代价是 OS key 稀缺，不支持短命大量 `LocalKey`。
- `ThreadCache` 仅 flush 当前线程，避免维护一个需要全局锁和动态注册的线程列表；代价是活跃 idle thread 可继续保留块。
- `VM` extent release 不做 decommit，保持 Core `Release` 无失败语义；物理回收变为显式可能部分失败的维护操作。
- `NUMA BestEffort` 必须报告降级，`Strict` 对策略安装失败返回错误；OS 接受策略不等于保证永久物理位置。

### 16.2 仍需平台审议

1. `RawMutex` 与 `FifoRawMutex` 的首批 target 与共享 wait/wake ABI 已按 §5.2 冻结；其他体系结构、Android 具体 API level 和无 libc target 是否加入仍需平台审议。编译时 atomic capability gate 不能代替各 target 的无隐藏锁、无分配与实际 OS 集成审计。
2. 已按 §5.4 决定不可恢复错误终止整个进程。新增目标必须另行审查终止原语、ABI 和宿主约束；不能只依据相同架构或模拟器结果开放。
3. caller-owned `VmSource` page metadata 的具体压缩格式，以及部分 commit 留下的 `CommittedFree` 页如何体现在显式 reclaim report 和 `Inspect` 中，需在实现前固定。部分 commit 成功后保留已成功页为 `CommittedFree` 已由 §11.2 决定，不再是开放选项。
4. OS overcommit 和 NUMA policy 的用户可见承诺须按目标文档校准；不支持严格 placement 的 target 不得以名称相近的 API 暗示支持。
5. `MPSC` 的无序槽模型满足本 RFC 的 remote-free 需求；若未来 consumer 要求 `FIFO`，必须单独证明队列节点回收和 lock-free 性质，不能悄然替换状态机。

## 17. 参考

- [RFC 0000: allocx — Composable Memory Allocation Framework](RFC-0000-allocx.md)
- [RFC 0001: Core — Workspace, Allocation Contracts, Safety, and Testkit](RFC-0001-core.md)
- [`usync 0.2.1` crate documentation](https://docs.rs/usync/0.2.1/usync/) — one-word synchronization primitives and userspace waiter queues; used only as an algorithm comparison.
- [`usync 0.2.1` mutex source](https://docs.rs/usync/0.2.1/src/usync/mutex.rs.html), [rwlock queue source](https://docs.rs/usync/0.2.1/src/usync/rwlock.rs.html), [waiter source](https://docs.rs/usync/0.2.1/src/usync/shared/waiter.rs.html), [Parker](https://docs.rs/usync/0.2.1/src/usync/shared/parker.rs.html), [Event](https://docs.rs/usync/0.2.1/src/usync/shared/event.rs.html), and [adaptive spin](https://docs.rs/usync/0.2.1/src/usync/shared/spin.rs.html) — concrete source used for the comparison in §5.2.
- [RFC 0002: Bootstrap — Raw Ownership, Sources, Arena, Vec, and Facade](RFC-0002-bootstrap.md)
- [RFC 0003: Collections — Owned Containers, Strings, and Shared Pointers](RFC-0003-collections.md)
- [RFC 0004: Composition — Buddy, Slab, Size Classes, Quota, Route, and Sync](RFC-0004-composition.md)
- [Core allocation contracts](../safety/core-allocation-contracts.md)
- [Unsafe review checklist](../safety/unsafe-review-checklist.md)
- 终止路径：[Linux `exit_group(2)`](https://man7.org/linux/man-pages/man2/exit_group.2.html)、[Windows `__fastfail`](https://learn.microsoft.com/en-us/cpp/intrinsics/fastfail)、[`GetLastError`](https://learn.microsoft.com/en-us/windows/win32/api/errhandlingapi/nf-errhandlingapi-getlasterror)、[Rust 内联汇编契约](https://doc.rust-lang.org/reference/inline-assembly.html#options)
- Linux man-pages, [`futex(2)`](https://www.man7.org/linux/man-pages/man2/futex.2.html), [`mmap(2)`](https://www.man7.org/linux/man-pages/man2/mmap.2.html), [`mprotect(2)`](https://man7.org/linux/man-pages/man2/mprotect.2.html), [`madvise(2)`](https://man7.org/linux/man-pages/man2/madvise.2.html), [`mbind(2)`](https://man7.org/linux/man-pages/man2/mbind.2.html)
- Microsoft Learn, [`WaitOnAddress`](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitonaddress), [`WakeByAddressSingle`](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-wakebyaddresssingle), [`FlsAlloc`](https://learn.microsoft.com/en-us/windows/win32/api/fibersapi/nf-fibersapi-flsalloc), [`FlsSetValue`](https://learn.microsoft.com/en-us/windows/win32/api/fibersapi/nf-fibersapi-flssetvalue), [`PFLS_CALLBACK_FUNCTION`](https://learn.microsoft.com/en-us/windows/win32/api/winnt/nc-winnt-pfls_callback_function), [Fibers and fiber-local storage](https://learn.microsoft.com/en-gb/windows/win32/procthread/fibers?redirectedfrom=MSDN), [`VirtualAlloc`](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-virtualalloc), [`VirtualFree`](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-virtualfree), [`VirtualAllocExNuma`](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-virtualallocexnuma), [`VirtualAlloc2`](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-virtualalloc2)
- The Open Group, [`pthread_key_create`](https://pubs.opengroup.org/onlinepubs/9799919799/functions/pthread_key_create.html) and [`pthread_setspecific`](https://pubs.opengroup.org/onlinepubs/9799919799/functions/pthread_setspecific.html)
