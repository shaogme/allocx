# RFC 0005: M4 Advanced — 阻塞同步、TLS、线程缓存、VM 与 NUMA

- **Feature Name:** `allocx_m4_advanced`
- **Status:** Draft
- **RFC:** 0005
- **Created:** 2026-12-02
- **MSRV:** Rust `1.100.1` (stable)
- **Edition:** `2024`
- **Depends on:** [RFC 0000: allocx](RFC-0000-allocx.md), [RFC 0001: Core](RFC-0001-core.md), [RFC 0002: Bootstrap](RFC-0002-bootstrap.md), [RFC 0003: Collections](RFC-0003-collections.md), [RFC 0004: Composition](RFC-0004-composition.md)
- **Scope:** 平台阻塞锁、RAII `Mutex`、显式 `TLS`、线程本地缓存、保留预算与显式退休、统计、虚拟内存和 `NUMA` placement

> 本 RFC 是 allocx 项目的提案，不是 Rust 官方 RFC 或已发布 crate API。MUST、MUST NOT、SHOULD、SHOULD NOT 和 MAY 分别表示强制、禁止、建议、反建议和可选。Core 分配及 unsafe 契约以 RFC 0001 为准，extent/source 语义以 RFC 0002 为准，M3 组合语义以 RFC 0004 为准。本 RFC 定义 M4 的规范边界；它仍是 Draft，不能将设计要求误认为已实现能力。

本 RFC 记录的源码基线中，工作区已有 `allocx-sync::SpinLock`、`allocx-cache::Cache` 和 `allocx-stats::Stats`。现有组件与 M4 新增能力的状态如下：

| 能力 | 当前源码基线 | 本 RFC 的 M4 状态 |
| --- | --- | --- |
| `SpinLock` | 已实现；仅在目标支持 8-bit atomics 时导出 | RFC 0004 的 M3 能力，不是阻塞锁 |
| 固定 class `Cache` | 已实现；单实例 `Cell` 状态、固定 slot、`Trim` 和 `Inspect` | 保留并作为 `ThreadCache` 的基础行为参考 |
| `Stats` | 已实现；单实例 `Cell` 计数及 `Inspect`，ThreadCache 固定原子计数和饱和状态也已实现 | 继续沿用 Core 记账边界；可测量的缓存与 Inspect 指标已覆盖，未测字段使用 `None` |
| `RawMutex` / `FifoRawMutex` / `Mutex` / `FairMutex` | `allocx-lock` 的 LIFO/FIFO 原始锁与 `allocx-sync` 的 `Mutex`、`FairMutex`、guard 和 `parking-mutex` feature 已实现 | 原始锁与高层锁已实现；TLS 等其他 M4 能力仍为 Draft |
| `LocalKey` / `StaticBindingKey` / `ThreadCache` | 显式上游 key 与静态绑定并存；固定注册、预算、显式退休与限量托管已实现 | 同代复用，其他归还直达同域上游；平台退出按后端分别验证 |
| VM / NUMA | `allocx-vm` 提供调用方页状态表、reserve/commit/decommit、extent lease、部分进展与 Inspect；`allocx-numa` 提供 placement policy、strict/best-effort outcome、Inspect 退化计数和显式页节点 query | NUMA policy backend 已冻结：Linux x86_64/aarch64 支持五种策略；Android 和 Windows 仅支持 Default。Linux x86_64 单节点硬件测量及双节点 QEMU remote-read 验证记录于 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）；原生多节点硬件性能测量及 VM/NUMA 独立 unsafe review 仍待完成 |

RFC 0004 中 M3 `SpinLock` 的验收状态不表示 M4 已全部验收。新版线程缓存已在 Linux x86_64 做原生集成；AArch64 Linux、Android 与 Windows 的编译和模拟不代替相应平台原生退出与 fiber 迁移验证。以往锁、VM 与 NUMA 的平台结果见各自基线。双节点 QEMU remote-read 已记录，不代表物理 NUMA 性能；原生多节点硬件测量及 VM/NUMA 独立 unsafe review 仍待完成，因此本 RFC 保持 Draft。

## 目录

- [1. 摘要与决定](#1-摘要与决定)
- [2. 动机、目标与非目标](#2-动机目标与非目标)
- [3. Crate 边界、依赖和 feature](#3-crate-边界依赖和-feature)
- [4. 共通契约与错误语义](#4-共通契约与错误语义)
- [5. `allocx-lock`：平台原始阻塞锁](#5-allocx-lock平台原始阻塞锁)
- [6. `allocx-sync`：`Mutex`、guard 与 allocator wrapper](#6-allocx-syncmutexguard-与-allocator-wrapper)
- [7. `allocx-tls`：显式 TLS key 与退出清理](#7-allocx-tls显式-tls-key-与-退出清理)
- [8. `allocx-cache`：线程本地策略](#8-allocx-cache线程本地策略)
- [9. 登记代次、显式退休与托管交接](#9-登记代次显式退休与托管交接)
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
3. `allocx-tls` 保留上游分配状态的 `LocalKey`，另用 `StaticBindingKey` 绑定静态共享对象，不分配每 context 外壳。key 进程期保留。
4. 普通 `Cache` 不变。`thread-local` 提供使用调用方固定注册表的 `ThreadCache`，可选实例总预算、各类限额、局部信用、补货及协作回收。
5. 当前登记同代归还才可能缓存；跨 context、迟到和未登记块直接经原上游按规范化请求归还。缓存表不存客户活块，块头不存登记指针。
6. 显式退休和退出通知必须共用一次性清理。`managed-retire` 只增加已静止登记的主动交接，消费资格来自唯一工作票。
7. `allocx-stats` 的 `Stats` 继续表示其包装边界上的客户 request 记账；计数和 Core `Inspect` 均不分配。现有 `Cell` 版 `Stats` 默认不是线程安全的，多线程记账通过外层 `AllocMutex` 明确串行化。
8. `allocx-vm` 只把已 commit、可访问的虚拟地址范围作为 `ExtentSource` 输出。reserve、commit、decommit、release 是不同操作；逻辑 release 不隐式承诺物理驻留或系统成功回收。
9. `allocx-numa` 只接受显式 placement policy。unsupported、strict failure 和 best-effort 降级都须可观察；它不改变 Core `AllocRequest`，不承诺 CPU affinity、永久驻留或自动迁移。

M4 的平台能力独立于 Core。无对应 OS 原语、TLS destructor 或经审计 lock-free pointer-width `AtomicUsize` 的 target 不导出相应能力；其余 allocx crate 仍可在该 target 构建。

## 2. 动机、目标与非目标

### 2.1 目标

- 避免长临界区中的 allocator 竞争持续占用 CPU，同时保留无 OS 依赖的 `SpinLock` 和单线程路径。
- 给线程缓存明确的创建、关闭、退出 drain、跨线程 release 和资源上界。
- 在 release 不分配、不返回错误且不 unwind 的 Core 契约下处理保留额度不足、TLS 不可用、登记已退休和元数据压力。
- 把虚拟地址保留、可访问提交、extent lease、decommit 与 OS 错误分开表示。
- 让 NUMA 策略成为显式 source 配置与可检查结果，而不是根据线程或地址猜测。
- 给已有 `Stats`、`Cache` 和 `Inspect` 建立一致的 M4 使用语义，并保留 `no_std` / `no_alloc` 生产依赖边界。

### 2.2 非目标

本 RFC 不定义标准 Allocator 或 GlobalAlloc 互操作，不提供默认堆、GC、并发集合、OS 物理页/DMA handle、硬实时保证、自动 CPU 绑定、自动 NUMA balancing、跨所有线程的全局 cache flush，也不保证进程在任意系统级资源失败时可以继续运行。

缓存使用的静态绑定只执行本 RFC 的内部退出清理。公开 `StaticBinding` 的实现者必须遵守 callback 的运行环境和不展开约束。通用 `LocalKey<T, A>` 清理仍须执行 `T::drop` 并通过创建该状态的 `A.release` 归还 backing block；因此 M4 自身不分配且不得 unwind，但调用方的 `T::drop` 仍须遵守其运行环境约束，panic 不得穿过 FFI callback。`ThreadCache` 只缓存原始 byte block，不拥有、不析构其中的 `T`。集合元素析构仍由 RFC 0003 的 typed owner 负责。

## 3. Crate 边界、依赖和 feature

### 3.1 Crate 职责

| Crate | M4 职责 | 生产依赖 |
| --- | --- | --- |
| `allocx-lock` | target-specific LIFO `RawMutex`、FIFO `FifoRawMutex` 与共享平台 wait/wake backend | `core` 与受支持 target 的原生 API |
| `allocx-sync` | `Mutex` / `MutexGuard`、由 `AllocMutex` / `FairAllocMutex` 转发 allocator capability；保留 `SpinLock` | `allocx-core`；`parking-mutex` 时可选 `allocx-lock` |
| `allocx-tls` | OS TLS key、fallible 状态创建、闭包访问、线程退出 callback | `allocx-core` 与 target 原生 API |
| `allocx-cache` | 固定类普通 `Cache`；`thread-local` 时增加 `ThreadCache` 和固定注册表 | `allocx-core`；`thread-local` 可选 `allocx-tls` |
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
| `managed-retire` | 启用 `thread-cache` 与 `allocx-cache/managed-retire` |
| `stats` | 显式导出 `allocx-stats` |
| `vm` | 显式导出 `allocx-vm` |
| `numa` | 显式导出 `allocx-numa` 与其必要的 VM capability |

`managed-retire` 依赖 `thread-local`；后者要求支持原生 TLS destructor、经审计的指针宽度 CAS、完整的平台 TLS/FLS 绑定。facade 不自动启用其他 M4 能力。

不具备该平台实现时不得把 `blocking-mutex` 或线程本地缓存静默换成 SpinLock、全局变量或标准堆。直接请求不支持的 `allocx-cache/thread-local`（含 `managed-retire`）会给出 unsupported-target 诊断。

## 4. 共通契约与错误语义

### 4.1 分配域和无分配路径

所有 M4 allocator-owned metadata 必须内联、来自调用方显式传入的存储，或由明确指定的 allocx allocator 获取。RawMutex waiter 是同步状态而非 allocator metadata：每个竞争的 `lock` 调用使用固定在该线程栈帧上的 waiter，不由调用方或 allocator 管理。不得调用 Rust `alloc`、`std`、`GlobalAlloc`、`System` 或包装中的上游 allocator 来获取锁等待队列。

`ThreadCache` 的控制器、登记与表来自调用者静态存储；只有 class block 与透传块从同一显式上游 A 取得并按精确 request 归还。锁的竞争路径无 allocator 参数，不回调缓存或 A。

### 4.2 错误映射

- `Allocate::try_allocate` 遇到无登记、重入或无法读取绑定时是 cache 优化不可用，不是必然的客户分配失败；实现绕过 cache 并调用 `A`。未匹配 class 的请求按客户原始 layout 透传；匹配 class 的请求仍使用第 8.2 节规定的 class header 与规范化 upstream request，以便 `Release` 精确重建 owner request。缓存未命中时，客户主请求保留 A 的错误，额外预取失败不更改已成功的结果。
- 未取得同代准入、额度不足或表满时，`Release::release` 直接对 A 执行同域 release，不是 Core `WouldBlock`。
- blocking `Mutex` 的 `try_lock` 失败只表现为 `Option::None`，不包装成 `AllocError`。Core allocator wrapper 使用阻塞 lock；竞争不是 `WouldBlock`。
- OS VM 获取、commit、policy 安装失败映射为固定大小 backend error。VM 使用 custom(128)；Reserve / Commit / Decommit / Release / SetPlacement / Repair 依次为 1–6。无可租段但把隔离页视为空闲即可找到解时，返回 Repair 错误而非 Exhausted。不得把 `errno`、OS 错误码或目标 ABI 暴露为稳定 allocx ABI。
- 可能失败的 decommit 和 reservation close 是显式维护操作，可报告部分进展。`ExtentSource::release_extent` 仍不得失败或 unwind，因此不得在该方法里执行必须成功的 decommit/unmap。

### 4.3 Wrapper 顺序

Wrapper 的位置定义观察口径。外层 quota 限制客户活请求；内层共享 quota 才看到完整的 class 申请，缓存块在释放前继续占用内层额度。空票不构成上游活块，预置的注册表也不是一次 A 申请。不同层的 live、retained、reserved 与 committed 不能相加后称作一个“总分配量”。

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

Linux / Android 的 pthread key 属于原生线程；Windows FLS state 跟随 fiber，受同步保护的 fiber 可迁移执行。退出通知不能假定当前 context 就是被销毁的 context。通用 `LocalKey` 的动态外壳与下一节静态绑定使用不同的清理路径和失效策略。清理不得分配、重新初始化该状态或经 FFI 展开。

通用 `LocalKey` 的 `T::drop` 若 panic 不能越过 C ABI。释放其状态块时使用创建它的 A 与 exact request。缓存的静态槽没有这一步。

### 7.3 初始化与并发

OS key 的惰性创建必须并发安全且不通过全局 allocator。失败后保留可重试或明确永久失败状态；同一 key descriptor 的并发初始化不能重复创建而丢失 key。TLS key value 的读写仅访问当前 native thread 或 fiber 槽位。平台的 `pthread_setspecific` / `FlsSetValue` 写入失败时，不得发布新 state；释放新建 state 前必须确认 TLS 槽不再指向它。若无法清除可能存在的指针，保留 state 并将 key 标记为 poisoned，不能释放后留下悬垂 TLS 值。

通用 `LocalKey` 报告递归、key 创建和状态分配失败。原生清理失败且不能再安全重试初始化时，保守保留无法证明脱绑的状态并报告错误。

### 7.4 静态绑定：只传引用，不分配每线程外壳

`StaticBindingKey<T>` 与上面的 `LocalKey<T, A>` 分离。前者只保存非零大小、进程期的 `&'static T`，其中 `T: StaticBinding + Sync`，不分配 TLS state，不向调用者借出可变表。只有 `bind` 能惰性创建原生 key；`current`、释放、显式脱绑和回调均不创建 key。key 竞争不等待；初始化失败可重试。OS 管理 key 或设置值本身可能使用平台资源，这不等于 Rust 全局堆分配。

原生值只有 null、内部静态标记或已验证类型的共享地址。读不到值仅说明本次未观察到绑定，不能证明上次绑定已撤销。`bind` 的原生写入报错时不能推断未发布。`begin_detach` 必须先读到匹配地址，成功写入禁止重入标记后才能交接；`end_detach` 只清理该标记，失败不会恢复旧指针。公开 trait 回调不是资格证明。缓存绑定类型、key 与表均私有，状态机另行裁决。

pthread 在析构前清除该 key。静态回调先设退出标记，失败则放弃通知、保留登记；标记的后续回调不做清理。Windows FLS 的通知参数标识被销毁的 context；删除其他 fiber 时，当前执行者可能是父 fiber。静态回调绝不清写当前 FLS，也不以线程 ID 寻找旧表。此性质专指静态 key，不扩展到旧 `LocalKey`。两平台均要求不可重入、不可越过回调 ABI unwind；不得在操作中异步取消、从信号处理器调用或在 key 存活时卸载实现代码。正常退出通知不是异常中断安全保证。

## 8. `allocx-cache`：线程本地策略

### 8.1 迁移、存储与登记

普通 `Cache<A,C,B>` 不变。`ThreadCache<A,C,S>` 与 `ThreadCacheStorage<A,C,S>` 删除旧的远端槽参数；`remote-free` feature、队列、producer 计数和 owner 引用已删除，**不是兼容空开关**。旧调用先删 feature 和第四个泛型，再提供独占租约并在 worker 中显式登记。下面的 `A` 与 `UPSTREAM` 由宿主提供：

```rust
static STORAGE: ThreadCacheStorage<A, 2, 16> = ThreadCacheStorage::new();
static OWNERS: OwnerRegistry<A, 2, 16, 64> = OwnerRegistry::new();
let budget = CacheBudget {
    block_bytes: 64 * 1024,
    class_bytes: [48 * 1024, 32 * 1024],
    high_bytes: 56 * 1024,
    low_bytes: 32 * 1024,
};
let cache = STORAGE.try_init_in(&UPSTREAM, classes, &OWNERS, Some(budget),
                                CachePolicy::default())?;
// 下列操作在同一个 worker 的 TLS / FLS context 内执行。
let registration = cache.try_register_current_thread()?;
run_worker(cache);
if registration.created { cache.retire_current_thread()?; }
```

登记号只是诊断值，不能用来接管或退休其他 context。长期 worker 每次任务结束可保留登记并主动 flush，退出时显式退休。上例要求期间不自行换代；嵌套调用不能用旧的 `created` 推断当前登记仍是原代。

- `A: Release + Sync + 'static`。类表按 `(size,align)` 严格递增；初始化检查规范化布局、总几何上界、登记数、预算和非零批次。先争取 storage 的初始化权，后一次性租用注册表；争用不等待。租用失败使 storage 恢复空；成功后控制器及槽固定，发布 storage 的 Release 与读取方 Acquire 配对。
- `N` 是调用方预置的登记数，只出现在 `OwnerRegistry<A,C,S,N>` 与构造阶段。元数据的确切字节数是两个显式 storage 类型的 `size_of` 之和，另有上游和平台资源；不是 `N` 份从 A 动态申请的外壳。一个注册表不能绑定多个实例。
- 当前 context 已登记时重复登记返回原 tag；尚未登记的普通操作不隐式注册。满表、代次耗尽、重入、原生 key 失败均可显式区分。无法进入时分配和释放走原上游规则，不把缓存不足映射成客户的 `QuotaExceeded`。重复退休返回 `AlreadyDetached`；无法确认解绑的槽禁止复用。

### 8.2 原请求决定归还域

class 选择第一个同时覆盖 size 和 align 的不可变项。未命中原样透传；命中时即使旁路，也使用 `ThreadCacheClass::storage_request()`。前缀是整数头大小按 payload alignment 向上取整；上游对齐为两者最大值。头记录 class、状态、tag 与诊断签名。只从原始请求重算相同 class，沿原指针减去已检查前缀，不从整数还原指针，不按地址范围猜 owner。签名不替代 C5 的有效块与精确 request 前提。

取得登记的分配写入非零 tag，未登记分配写 0。只有当前成功独占的登记与非零 tag 相等时才尝试缓存。其余（包括不同 fiber、旧代、同一线程重新登记、无可用 key、预算拒绝）都直接用原 `A` 和精确归一化请求归还；绝不通过 tag 解引用另一张表。客户块不引用登记槽，退休不回收客户活块。缓存入槽改为缓存态，命中重新发放时写当前代。损坏的活块头只隔离不猜测释放；检测到损坏的缓存头则一并隔离登记并保留账。`try_resize` 沿用 Core 在本 wrapper 边界建立新块、复制指定区间、成功后恰好一次归还旧块的路径。

### 8.3 硬账、信用与批次

令 `s[i]` 为 class 的完整上游请求字节数（含头和 padding），S 为每槽每类可持的块加空票数。经 checked 算术验证 `N × S × Σs[i]` 可表示。`None` 不启用字节账，几何上界依然有效。`Some(CacheBudget)` 另有每实例 B 与各类 L[i]；总额最高位与压力标志共用，故 `B ≤ usize::MAX >> 1`。B=0 要求两水位为 0，仍能正常服务客户但不留块。其他配置要求 `low < high ≤ B`。L[i] 允许小于单块或独立大于 B。

每一份双重额度只属于下列一种职责：空票、预取在途、缓存块、摘出待交付或待归还、托管待清、隔离持有。以 Q[i] 计其和；G 为全局收费，K[i] 为类账。逻辑时点上：

```text
0 ≤ Q[i] ≤ K[i] ≤ L[i]
ΣQ[i] ≤ G ≤ B
实际保留的完整请求字节 ≤ G
```

1. 先用强 CAS 向 K[i] 申请批次字节，再用一次成功的全局 CAS 同时提交 G 与压力位；后者是准入线性化点。仅有 class 的预留不授予保留权。两级准入各最多尝试 8 次；失败撤销未配对的 class 账。批次申请失败再试一块，不足则直还。计数、退账和 A 自身没有等待时间上界。
2. 命中交付后可将票留成本地空票或退账。实际归还时直到 A 的 `release` 返回才退账，先 G 后 K[i]，因此另一方只可能保守地少用容量。退账 CAS 不因竞争丢失；算术失配关闭新准入，绝不以饱和减掩盖欠账。收费不包括客户活块、固定注册存储、上游碎片、OS key 或 RSS，也不是全程峰值限制。
3. 默认 `credit_batch=1`、`refill=0`、`flush_batch=8`。批次信用只在本类内使用；未用的空票照样占预算。自动补货始终先满足客户，额外每块先取票再申请上游；失败留下成功前缀并退未用票，展开时守卫也归还尚未交给客户的主块。`prefill_current_thread(index,limit)` 可显式预取；不争用已预留的本地空票。

### 8.4 协作回收

G 到达 high 时设置压力，至不高于 low 才取消。期间拒绝新票；全局余额不足一块、但 G 未到 high 时，拒收本身不触发全员回收。压力和 `request_reclaim()` 的人工代次独立，后者在无预算时也可用，不会因降到 low 而丢失；代次饱和后保持保守维护。入口自动检查；`poll_current_thread(WorkBudget { classes, blocks })` 提供主动安全点。每步轮转检查限定数量的类、优先退空票，再归还限定块数；零预算不做释放。`try_flush_current_thread` 全部清完但保留登记，`flush_current_thread` 的 0 不证明成功。无全局 `Trim`。

没有轮询的 idle context 可以长期高于 low；此时只能靠宿主在 idle 前 flush、退休或明确交接。协作信号没有公平性、时限或饥饿自愈保证。上游若为分片 wrapper，应把它整体视为 A，归还仍以 A 自己的可信 owner 信息路由，而非以回收者 CPU、lane 或 tag 路由。

## 9. 登记代次、显式退休与托管交接

### 9.1 唯一访问资格

每槽控制字将 tag 与 4 位 phase 打包。首代 tag 为下标加一；换代加 N，超出 `usize::MAX >> 4` 时永久 `Exhausted`。每次争取资格须原子比较同一代和同一 phase（AcqRel CAS），拥有者完成最后一次表访问后才 Release 发布后继。表中的 `Cell` 从不因静态地址而允许并发访问。

```text
Free(g) → Binding → Active ⇄ Busy
                    Active → Closing → Draining → Free(g+N)
                                     ↘ Ready ⇄ Claimed → Free(g+N)
不确定的绑定或损坏的缓存表 → Quarantined
不能继续换代 → Exhausted
```

只有显式登记调用者争取 Free。原生安装失败时，只有确定从未发布才撤回；无法证明就隔离。正常操作须持 Busy，守卫仅借出受本次调用限制的私有表视图，重入拒绝或旁路。普通退休和原生通知争用同一个 `Active → Closing`。显式路径先撤销原生绑定，无法确认则永久隔离；回调路径只接受 OS 对该绑定的唯一最终通知，不对当前 fiber 做显式脱绑。任何一方都不能抢走 Busy。正常退出和显式退休同步经 Draining 退票并逐批释放，全部完成才换代。结束时清标记失败返回 `Detached`，不重新安装旧绑定。

静态地址和读取“当前 tag”都不能证明迟到通知属于该代。复用还要求原生绑定已撤销、此前通知不可能再执行、原持有人不再接触旧表。原生最终通知或同一 context 的成功显式解绑提供这一前提。回调丢失、强制终止或中途消失可能搁置槽、块和额度；不能以超时、thread ID、join 或心跳证明静止，不强改状态，不跨线程扫描活跃表。此机制不提供异步取消安全。

### 9.2 有限托管

托管同时要求 `managed-retire` feature 和实例 `CachePolicy { managed: true, ..Default::default() }`，只接收 `handoff_current_thread()` 明确脱绑后发布的 Ready。未提供可构造的死亡凭证，未启动后台线程。普通退出仍同步清理。

- `reap_retired(ReapBudget { slots, classes, blocks })` 轮转检查至多 min(slots,N) 个控制字，每项至多一次强 CAS，报告本次检查、忙、待证、隔离、耗尽并最多返回一份独占 `work`。任一预算为零则不尝试。扫描不等待持有人、不读取活跃表、不申请内存、不调用 A。
- `work.finish()` 在宿主允许调用上游的维护点执行，按 class / block 预算退还，可能因 A 阻塞。部分完成持久化游标并重新发布 Ready，清空才换代。丢弃未处理工作票只重新发布 Ready；遗忘票会搁置 Claimed 和全部剩余额度，绝不另发一票。结果的 `complete`、块数、实还字节与空票退款分别记录。
- 非托管或槽已全部占用时仍不影响未登记的同域旁路。要重新引入远端归还协议，需作为独立组件重新证明其准入、生命周期和退出边界，不能恢复到本状态机中。

## 10. `allocx-stats`：统计与 `Inspect`

### 10.1 现有 Stats 的口径

`allocx-stats::Stats<A>` 在其 wrapper 边界记录客户 request 的 live requested bytes、live blocks、peak bytes、失败 request 和 Core `ErrorFlags` 分类；`Resize`、`InPlaceResize`、`Trim` failure 另有计数。计数溢出饱和并设置标志，不影响 allocator 操作。每个最终失败的 `Allocate` request 只增加一次 `failed_requests`；`ErrorFlags` 对每种不同类别最多各计一次。由内层 `Fallback` 已恢复的 primary failure 不穿过 `Stats` 时，不计为最终客户失败。

错误类别扩展 counter 名称为 `allocx-stats::failed_exhausted`、`failed_unsupported_layout`、`failed_quota_exceeded`、`failed_metadata_exhausted`、`failed_would_block`、`failed_corrupt_state` 和 `failed_backend`。Core 对 `MemoryStats.counters_saturated` 的定义覆盖该节点报告的计数。`StatsState::core_saturated` 汇总 Core 计数、错误类别计数及 `resize_failures`、`in_place_resize_failures` 和 `trim_failures` 的饱和位。

`Stats` 使用 `Cell`，默认是单线程状态，不能因 `A: Sync` 而声称 `Stats` 为 `Sync`。需要同时共享时，把整个 `Stats` 放在 `AllocMutex<Stats<A>>` 或其他经审计同步组件内。

### 10.2 Inspect 与 Cache 指标

`Inspect` 使用调用方提供的固定节点和 counter buffer；输出截断通过 `InspectReport` 表示，不扩容、不分配。各 wrapper 节点代表其观察边界，不同层 counters 不要求全树在同一时刻原子一致。每个扩展 counter 独立饱和并在 `InspectCounter` 上报告饱和；`MemoryStats.counters_saturated` 同时反映本节点已输出的所有 Core 与扩展计数的饱和状态。

普通 `Cache` 与 `ThreadCache` 均以 class index 输出 `allocx-cache::cached_blocks`，并保留全局 `hits` 与 `misses`。后者额外输出 `tls_fallback`、`foreign_returns`、`refilled`、隔离、代次耗尽及交接等指标；有预算时还输出 `charged_bytes` 与 `credit_bytes`。事件计数饱和不参与准入计算。`snapshot()` 另外提供各类收费与拒收、压力与 epoch、退还中等字段。

`retained_bytes` 单字记录已接收的实际缓存块（含已摘出、尚未完成上游归还的块）；不含空票、客户活块和注册表。`charged_bytes` 为预算保留的总额，不是 RSS 或精确的常驻内存。无预算时该项为 `None`。多字段独立采样，跨字段等式只能在静止点核验。

VM 的 Inspect 只读固定计数。无隔离页且映射状态已知时，`source_committed_bytes` 含 C 和 L；否则为 None，另列上下界、隔离、整笔租约数和维护信号，不因输出缓冲为空重扫页表。

### 10.3 包装顺序与校验

`Stats<&ThreadCache<…>>` 记录客户逻辑请求；`ThreadCache<AtomicStats<A, N>, …>` 记录实际穿过内层的未命中、额外补货及归还。普通 `Stats` 非 Sync，不能裸放在共享 cache 内层。统计包装器保留各自的 `Inspect` 子树，不跨层累加。

M4 不修改 Core `Inspect` schema，也不增加统一全局事件总线。应用若需事件导出，应把固定大小 `Inspect` snapshot 复制到调用方拥有的缓冲区，再由应用处理。

### 10.4 AtomicStats

`allocx-stats/atomic`（facade：`atomic-stats`）增加固定内联记录的 `AtomicStats<A, N = 1>`。根调用用 0 号片；`lane(i)` 只选外层统计片。`allocx-stats/quota-lanes`（facade：`quota-stats-lanes`）为 `AtomicStats<ShardedQuota<A, N>, N>` 增加 `quota_lane(i)`，一次选定两层。外层统计能看到配额拒绝；反过来不能。共享要求 inner 自身为 `Sync`；借用句柄不能调用 `Trim`。只有同一实例的不同片才能交接 owner。不要按线程退出清零记录。

**统计语义。** 每片以模 2^usize::BITS 的余数保存成功请求的字节和块数净变化。跨片归还时允许本片从零减；单片值不是 live。对所有片求模和，只有经共同观察窗口验证后才解释为精确值。在受支持的平坦地址空间中，非空、非零、两两不重叠的客户块在静止时总大小及数量都可表示。只适用于客户逻辑请求，不统计物理峰值、内层双块复制或 cache retained。失败请求、七种错误类别、resize / in-place / trim 分别保持 §10.1 的统计边界。事件逐片饱和，聚合再检查溢出；恰好等于 MAX 不算溢出。节点饱和位不依赖输出缓冲容量。

`PeakMode::Off` 不写共享峰值，读作 `None`。`Exact` 按成功操作在一个全局 CAS 字上提交净变化的顺序计峰值，以本次 CAS 产生的值更新最大值，不能重读可能已减少的 live。inner 刚归还、外层尚未记账的块仍可能计入峰值；无法表示后以 MAX 和粘性饱和位报告，不影响独立 live 余数。它不是提交内存量，也不是各片局部峰值之和。

**共用观察协议。** 两种并发包装各自拥有一个 `allocx-observe` 探针，协议字和数据均为 SeqCst 原子。写者只登记自己的发起片，覆盖调用 inner、跨片收拢及回滚；计数从零或正数加一，若遇读标记 ARMED 则直接改为 1，退出时只减计数，绝不补回标记。计数逼近保留值后粘性停用共享采样，不回绕。读者只尝试一次 reader 闸门，逐片将 0 改为 ARMED；全部成功才采样，最后逐片条件清理。任何标记丢失即舍弃结果，包括采集中看似非法的混合读；不能据此污染业务状态。读者互斥，故标记不能被另一读者重建。成功时从最后一次标记到第一次验证之间，所有片必有共同无写窗口。写者不访问 reader 闸门，读者停顿不阻挡写入。

`try_snapshot` 区分 Busy、Disabled 和不可信账本 Corrupt。独占 `snapshot_mut` 重置探针而不清账，不能治愈已损坏的余额。`Inspect` 采样失败时动态字段为 `None` 并报告 `snapshot_available=0`；扩展缓冲满仍遍历可输出的子节点。节点之间没有同时刻保证，inner.inspect 也未承诺无阻塞。持续写入下共享快照可能一直不可用。

两种新包装仅在具备指针 CAS 的 Linux x86 / x86_64 / aarch64、Android aarch64 和 Windows x86_64 导出；构造可在静态存储中常量求值。它们不替换旧类型，不隐式启用外部堆、OS 锁或 TLS。参见[安全审查](../safety/accounting-review.md)和历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）。

## 11. `allocx-vm`：虚拟地址、commit 与回收

### 11.1 类型与状态

`allocx-vm` 管理 OS virtual address reservation，并可实现 `ExtentSource`。其接口至少区分：

- `Reservation`：已保留、地址稳定，但不一定已进入 source 可供分配的状态。
- `Committed range`：VM source 当前可供 CPU 读写并作为 Rust allocation backing 的页范围。这里的 committed 是 source/platform 状态，不承诺物理页已驻留或有不可超额承诺的 backing。
- `Extent lease`：由 `VmSource` 发给下游 engine 的线性所有权；释放前不得 decommit/unmap。
- `Reclaim report`：显式 decommit 进展、失败原因及未完成字节。

`Reservation` 不实现 `Allocate`。未 commit 的页不得返回给 `Buddy`、`Slab`、`Arena` 或集合。

### 11.2 从候选区间到唯一租约

实施依据：《allocx VM：按连续空闲区间找页，按已确认状态分层回收》。有效映射按实际页长 P 和基址 B 管理 N 页；元数据不得与映射重叠。稳定点上 R+C+L+Q=N，活租约数为零当且仅当 L 为零。四态为：

| 状态 | 可选作租约 | 普通回收 | 激活计量 |
| --- | --- | --- | --- |
| R ReservedFree | 是，须先激活 | 否 | 0 |
| C CommittedFree | 是，可直接重用 | 是 | P |
| L Leased | 否，唯一整租约 | 否 | P |
| Q Quarantined | 否，仅显式修复 | 否 | 0..P |

`VmSource::try_new` 保留 Flat 入口；`try_with_options` 选择批长和水位。`VmOptions::default().with_max_batch_pages(n).with_purge(policy)` 代替原 struct literal；无效选项仍由计划验证。`CommitBounds` 通过 `known_active_bytes()`、`committed_upper_bytes()` 公开数值；`MaintenanceError` 通过 `error()`、`completed()` 返回错误与已确认进度。大区先 `VmPlan::try_new`，或 `try_aligned` 配 0–2 个严格大于 P、互异的二幂**字节**对齐，再 `try_indexed_in` 借用已对齐的 `[MaybeUninit<u8>]`。只使用 `metadata_layout()` 确定的前缀；`page_layout().offsets()` 描述列偏移。初始化复核系统页长、页数、长度、表容量和对齐，在成功预留、校验基址后才原地写表。失败返回未改动的 `VmMetadata`，不会偷偷调整基址或换档。`page_states()` 改为按值读取的逻辑视图，提供 `len/get/iter/copy_to`，仅 Flat 有 `as_slice()`。构造错误中的无效映射清理记录不属于页表。

以 64 页为一字，M=ceil(N/64)，H 为从 M 开始反复向上除 64（向上取整）至 1 的结果和，不含初值。T 为不小于 M 的最小二幂。借用表最小长度不含 handle、诊断、调用方超配和业务数据：

| 档位 | 元数据字节 | 定位和更新 |
| --- | ---: | --- |
| Flat | N | 按真实基址相位从障碍 j 跳到 j+1 以后首个合法位置，检查区间不重叠，最坏 O(N) |
| Bitmap | 8(2M+2H) | F、D 位平面；R/C/L/Q=(10/11/00/01)。F 和 C=F&D 的非零摘要。普通单页、下一 C 页定位 O(1+log₆₄ M)，多页或高对齐跳跃最坏 O(N) |
| Runs(d) | round_up_8(8(2M+H)+4(3+d)(2T−1)) | F、D、C 摘要及连续树；N≤u32::MAX。已配置列或普通连续查段 O(1+log₂ T+64)，未配对齐回退跳跃；根不足可直接否决 |

`ceil(A/P)` 对合法二幂至少为 1，合法起点满足 (B/P+i) mod a=0。只用整数选页号，原映射指针加核验过的偏移才产生指针。尾部无效位和补齐叶不提供空间。Runs 结点记录空闲前缀、后缀、最长段及每列对齐后可容纳的最大长度。合并取左右子记录和跨界段的最大值；搜索依序左、跨界、右，返回最早合法起点。R 与 C 的连续性合并不改变后端页态。无 L/Q、普通对齐时可直接预检页 0；热 C 区间核验成立时不再二次计数。无论哪种候选都须在操作系统调用前按权威状态确认整段可租，计算需新增激活的页数，绝不降低对齐。可表示但过大的请求返回 Exhausted；无法表示返回 Unsupported。仅错误路径可因 Q 做额外 O(N) 诊断扫描。

索引不是一次申请的完整成本。初始化 Flat 为 Θ(N)，Bitmap 为 O(M+H)，Runs 另有 O((1+d)T)。连续变更跨 w 个基本字，Bitmap 更新 O(w+1+log₆₄ M)，Runs 若可租性改变另有 O((1+d)(w+log₂ T+64))。R↔C 不改 F 树。Flat 处理 k 页为 O(k)。取得候选后还要按状态复核、枚举子段、处理后端调用和发布。设各连续 R 子段长为 rᵢ，批长 b>0（默认 256），完整成功时激活次数 Σceil(rᵢ/b)，全 C 为零。分批不跨 C/L/Q、地址尾或来源。密封后端同步且不可重入；独占期间以已处理前缀长度和本次新增页数记录成功进度，首错或全成功统一刷新前缀，不逐页更新树。只有整个区间确认可写，才从保留原指针构造唯一 `Extent` 并发布 L。没有物理连续、零填充、常驻或过度承诺下免于 OOM 的保证。

### 11.3 失败、显式维护与映射生命周期

失败证据描述“确认成功前缀 + 未定区间 + 证实未变后缀”。已激活页成为 C，已确认 discard 页成为 R；**只有证实未变才保留原状态**。原生批次只有笼统失败时整批隔离，未提交批次保持原状。此前进度不回滚；`last_failure` 提供操作、失败范围、累计确认量、未定量及当时的激活上下界。Q 仅能经 `try_repair(page_range, limits)` 对本映射内的隔离页重新建立 RW，确认成功转 C、失败仍 Q，不能通过探读推断可访问性。普通提交计量下界 (C+L)P，上界 (C+L+Q)P；有 Q 时 `committed_bytes()` 与 `committed_bytes_remaining()` 为 None。所有取还维护均不动其他活租约。

逻辑 `release_extent` 必须交回同域、完整、原始整租约，只做 L→C、更新索引、计数与水位，无 OS 操作、分配或回调。页态检查不能替 unsafe 调用方证明两笔相邻租约没有被拆拼。显式 `try_decommit_free(target)` / `ReclaimFree` 从低地址仅处理 C，最多 ceil(target/P) 页，零目标无检查或调用，忽略保留低水位。每个离散批次分别计搜索、状态更新和 OS 代价。只算确认接受量，不承诺 RSS；引擎 trim 与后端 discard 不能相加。

`PurgeStep` 是独立 opt-in 来源能力。Manual 下手动步进无低水位；Watermarks 校验 0≤low<high≤N，稳定 C 达 high 置 due、降至 low 清除；未调度不会自动回收。步进按环形 cursor 至多一周，限制页数、调用数和基本搜索单位（Flat 单页，压缩表单个被遮罩的基本字；首单元内定位与扩展合计一次，不是物理读取次数；后续批次重访另计，摘要维护成本另列）。每批受 b 和低水位约束，限额允许短批，任一限额为零不做工作。首次后端失败立即停止，下次从失败批次之后继续。repair 只扫指定半开范围，不改变 purge cursor。不存在后台线程或硬实时保证。

Linux / Android 使用私有匿名 mmap(PROT_NONE)、mprotect(RW)、madvise(DONTNEED)、munmap。成功 discard 不等于切回 PROT_NONE；R 即使仍有写权限也必须重新激活。Windows 使用 VirtualAlloc(MEM_RESERVE / MEM_COMMIT) 和 VirtualFree(MEM_DECOMMIT / MEM_RELEASE)；decommit 后不可访问，整体释放用原始地址与长度零。显式大页、稀疏租约和普通活租约打洞不在此协议中。

`try_close(&mut self)` 拒绝任何 L；已知仍持有时允许重试。若不能证实仍拥有整个映射，清除旧地址、进入 OwnershipLost，禁止再次 unmap，Inspect 不再宣称精确映射量。`try_into_metadata` 消费后明确区分 Closed（归还全表）、Retry（原 owner）及 Lost（仅独立表和保守上界）。构造时异常映射的明确清理失败同样由 `VmInitError` 保留诊断和 `try_cleanup`，未知清理不重试。Drop 绝不解除活租约，也不猜测所有权；泄漏优于悬垂。Linux 映射到零地址同样须清理一次。

与独立预算实现组合时，取整预留须在 reserve 前准入；已选区的 R 页在激活前整体准入，未尝试及证实未变的 R 才能退还，Q 仍计保守上界。C↔L 与 Q→C 不动票，只有确认 discard 或整映射消失才退对应票。重建先结清旧映射，再取得新映射；不把保留、上游激活、外置表和客户逻辑请求相加。此处定义记账边界，不在默认 VM 内置另一份账本。

### 11.4 目标 API

`allocx-vm` 通过 `VmPlacement`、`VmPlacementKind` 和 `VmSource::try_configure_placement` 暴露不含 NUMA crate 类型的 capability。配置要求没有 committed page 或 live lease，因此会在下一次 page activation 前生效；`allocx-numa` 将自身 `NumaPolicy` 转换为 VM request，配置成功后再交付 extent。这样 numa 依赖 vm，不形成反向依赖。请求失败后 source 不发布 extent；best-effort 恢复会丢弃旧 reservation 并重新建立默认 reservation，避免保留一个策略状态不确定的 range。

M4 初始平台适配目标为：

- Linux / Android：匿名 `mmap` reservation、`mprotect` / access transition 与 `madvise`-based page discard；discard 不是解除映射，也不保证物理页实际释放。系统调用与 `errno` 通过 target-local `FFI` 映射。
- Windows：`VirtualAlloc` reserve/commit、`VirtualFree` decommit/release。
- 未列 target 暂不导出 `VmSource`；不得 fallback 到 `System` 或标准 allocator。

实际实现须针对目标验证页大小、地址对齐、错误码映射、commit/decommit 失败后内核状态、32/64-bit 差异及 `no_std` link。不同 OS 的 VM 保证不能仅凭函数同名视作等价。

### 11.5 分层预算与批量状态的结算

`VmSource<'m, P = Unmetered>` 的 Flat 和索引版可选择 `BudgetPort<Vm>`。构造先校验几何和存储，再按整段页舍入的真实虚拟范围计 V，按完整借入的 Flat 表或索引存储切片计 M；两轴一次准入，失败不调用 OS。M 直到表真正脱绑才退，原地 `try_close` 只结束映射，不结束 metadata 借用。依靠 `try_into_metadata` 可区分确认关闭、仍持有可重试、未知地址不再可访问；失败构造保留可恢复 metadata 与已知清理责任。

开始一次申请前，为该候选区内所有尚未激活的 R 页预占 C。已是 C 的页不二次预占，只有所有页确认激活后才公开一笔完整租约。批量结果按已确认前缀、未确认区间和已证明未发生变更的后缀结算。确认激活转 C，结果未知转 Q 且保守占票；后端未访问或确认无变化的预算才取消。后端返回不可信范围时整批视作未知；不猜前缀。 `try_acquire_detailed` 保留预算拒绝或确认激活/新增隔离字节，普通 `ExtentSource` 保留 `SourceError` 类别。

逻辑租约交还 C↔L 不退 C。维护只能从 C 选择普通清理候选；确认丢弃后退 C，未知丢弃转 Q 仍占原额。显式修复确认 Q→C 不新增也不返还 C。确认解除映射释放该映射全部仍持有 V/C（含已隔离 C）；解除结果未知则既不返还也不再向该地址发后端操作。仍有活租约时 Drop 只能脱绑表，不能退款或解除地址。NUMA strict 不重建被拒绝的映射；best-effort 先确认原映射释放，再重新取得 V，M 不重复收费。Linux 激活计量不等于 RSS。

合并验收同时覆盖单页与索引批次故障模型：预占上限减一、部分成功、隔离、修复、重新出租和确认关闭；另检验两个 VM 源竞争最后一页，以及门面无堆链接中的预算化 Bitmap/Run 路径。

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

Linux 根据实际掩码中最后一个有效位计算位数，再加一传给 `mbind` 的 maxnode；[内核 get_nodes](https://github.com/torvalds/linux/blob/v6.18/mm/mempolicy.c#L1494-L1526) 先自减再取位。直接传有效位数会丢失最高节点。绑定调用使用固定本地补零掩码，含字边界保护，策略报告不保存该掩码。

该矩阵表示 backend 能否表达对应 policy 的语义，不代表当前机器具有多个 online nodes，也不代表 kernel 一定接受某次 node mask。Linux syscall 不可用、node 不存在或权限不允许时，Strict 返回 backend failure；BestEffort 释放旧 reservation 并建立 OS-default reservation，然后报告 `BackendRejected`。不支持策略则 Strict 返回 `UnsupportedPolicy`，BestEffort 报告 `UnsupportedBackend`。Windows `WaitOnAddress` 的最低版本不能推导出 NUMA policy 支持。

策略必须在页面可能被 first-touch 前安装。调用线程、CPU affinity 与内存节点是不同状态；`LocalAtFault` 不设置线程 affinity。

Core `ExtentSource::try_acquire` 成功时只能返回 `Extent`，不能携带成功时的 placement report。因此 `NumaVmSource::try_acquire_with_report` 返回具名 `PlacementOutcome { extent, report }`。`PlacementReport` 是固定大小 DTO，包含请求策略标签和接受/降级结果，不复制调用方 node set。实现 `ExtentSource` 的适配路径将成功的 BestEffort 降级 acquisition 累计到固定 `Inspect` counter `allocx-numa::placement_degraded`。不得文档暗示通用 `ExtentSource::try_acquire` 本身返回了报告。

报告区分“请求已由 OS 接受”与“placement 已观测”：`PlacementResult::Accepted` 表示平台调用接受了指定 policy，不代表实际物理 placement；Linux 的 `NumaVmSource::observe_placement` 通过 `move_pages` 显式查询单页节点。query 可能因页尚未 resident、权限或 kernel 限制返回 unavailable。请求接受和查询值均不代表永久驻留、物理连续、永不迁移、内存压力下必然成功或管理员改变系统配置后的行为；普通 allocation fast path 不遍历所有页查询物理位置；用户态查段最坏仍可线性扫描。

NUMA source 不做隐式自动 node selection、热迁移、负载采样、thread pinning 或失败后偷偷换节点。若 wrapper 使用 `BestEffort`，`Inspect` 必须暴露退化计数。Strict policy setup failure 返回固定大小 `NumaInitError`，并保留 source；VM commit/activation 等 acquisition backend failure 继续通过固定 domain/code 的 `SourceError::Backend` 返回。unsupported policy 在 source 构造时由 Strict 拒绝，或由 BestEffort 明确降级到 Default。

`HomeHint` 返回的节点编号只能表达首选片，不是 NUMA 放置策略或归还凭证。严格局部性要求独立来源、正确 first touch 和真实驻留验证；必要时禁用跨片探测。不能仅凭分片测试声称 VM 预留可跨线程，或声称真实 NUMA 加速。

### 12.3 与 VM 的关系

`NumaVmSource::try_new` 按值返回 `NumaSetup::Configured` 或 `Rejected`，错误内仍有 owner，不为大 handle 装箱。配置时以精确页计数确认全 R，不把掩码验证和内核调用算成常数。策略拒绝后即使 Strict 也先尝试清理，Strict 仍拒绝交付。不得在 Poisoned 状态仅改 Default 标志。旧映射确认解除后如 reserve 失败，`VacantAfterReset` 不保留旧地址，允许重试预留或直接关闭；成功时重算真实相位、重建索引和 cursor 后才允许使用。NUMA 原样转发不确定状态、修复、逻辑页视图与有界维护。

`NumaVmSource` 通过 `allocx-vm` 的 placed acquisition capability 配置 placement，并实现或包装 `allocx-source` 的 `ExtentSource`。`allocx-vm` 只接收 VM 层平台无关 request，不依赖 `allocx-numa`；`allocx-numa` 负责验证 node set 并转换 policy。策略影响新 commit/activation 的页，不会自动迁移已经提交或已有活 block 的页面。decommit/discard 后重新 activation 才可重新应用策略。

如果平台不能保证指定策略与 VM API 的组合语义，`allocx-numa` 不导出该严格组合；调用方可显式选择 `BestEffort` 或普通 `VmSource`。物理页、HugeTLB、large page、DMA、锁页和 page migration 不属于本 RFC 的隐含能力。

## 13. 安全、auto traits 与资源限制

### 13.1 Unsafe 边界

新增 unsafe 仅限于：`RawMutex` 的 tagged-pointer LIFO waiter 压入/摘除、`FifoRawMutex` intrusive queue 的 pinned 指针链接、head/tail 更新与直接 handoff、固定栈 waiter 的发布/摘链与 OS event 地址转换、`unlock` 配对、VM address/extent FFI、`ThreadCache` header 指针回退、TLS raw pointer 与退出 callback、`ThreadCache` 静态槽发布与代次互斥，以及必要的 `Send` / `Sync` 实现。每个 unsafe 边界都须具备局部 SAFETY 说明和 RFC 0001 的 Core invariant 对照。锁审查须分别证明 tagged-pointer provenance 与 FIFO gate/head/tail 线性化顺序，并证明节点在摘链和 wake 最后访问前不会移动、销毁或异步取消。

`ThreadCache` header 所有字段只能从 `ThreadCache` 对应 class 的上游块推导。release 必须先由原始 request 选择 class，再读取 header；不得通过搜索地址区间恢复 owner。header 或 slot 状态损坏时隔离该块，不得用 unchecked pointer 继续释放或把不确定 owner 交给 `A`。

### 13.2 Auto traits

- `Mutex<A>`、`FairMutex<A>`、`AllocMutex<A>`、`FairAllocMutex<A>`：`A: Send` 时可 `Send + Sync`；不得要求 `A: Sync`。
- `MutexGuard<A>`：不实现 `Send`；只有 `A: Sync` 时才实现 `Sync`；其借用 lifetime 不超过 `Mutex`。
- `ThreadCache` 要求 `A: Release + Sync + 'static`。静态槽仅经带代次的唯一控制权访问内部 `Cell`；原始块不含待析构的客户值。`RetiredWork` 可交给维护线程但不允许复制。
- `LocalKey<T, A>`：`T: Send + 'static`；只有平台 key 可安全并发读写不同 TLS context 槽位、descriptor 生命周期静态且 callback 状态受保护时才实现 `Sync`。`T` 不要求 `Sync`，因为同一 context 的访问由 `in_use` 状态串行化。
- `VmSource` 和普通 `VmReservation` 默认 `!Sync`；如后续实现共享访问，须同步 page state 与 mapping lifetime。
- Numa policy 的纯配置 DTO 可 Send/Sync；不据此推导底层 source 可并发访问。

任何 allocator wrapper 的线程安全都只覆盖 allocator metadata；不扩大 collection、用户对象或返回 payload 的 `Send` / `Sync`。

### 13.3 资源上界和失败原子性

TLS key 数量、每登记 class slots、固定注册表、可选实例保留总额、VM reservation、page metadata、NUMA node mask 均有显式容量。metadata 不可用时在返回 pointer 之前选择可证明的 direct path 或返回固定分配错误；release 和 TLS destructor 不得因容量问题丢失块。

N、S 和不可变 class 给出几何上界。额外预算限制完整保留请求，并计未用信用和退还中额度。异常终止可能搁置登记与收费；用户活块不妨碍正常换代，迟到归还不读取旧表。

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

验证 key 初始化并发与原生写失败、退出标记安装失败、递归、普通 key 的借用隔离、静态登记故障、退出清理与重复退休。Linux/Android 检验 pthread 回调，Windows 检验父子 fiber 绑定同一 key、迁移和删除后父绑定不变。

缓存跟踪基址、精确请求和归还次数；覆盖预算为零、不整倍数、S 为零、静态表满、先 class 后实例的暂停、返还上游前不退账、空票、补货部分失败和展开、换代、resize、损坏隔离与托管工作票的领取、丢弃及忘记。

Loom 复用双账与带代次控制原语，覆盖并发预留、压力发布与解除、Busy 不得接管、交接与退出互斥、两个回收者和过时代次。Miri 严格来源检查前缀、表与守卫；均不能替代真实平台析构验证。

### 14.4 VM / NUMA 验证

VM 测试覆盖 page-size 校验、地址/长度溢出、reservation 重叠、commit 部分失败、extent 唯一 lease、release_extent 后仍可访问已提交页、decommit 仅处理无 lease 页、decommit 失败的未变/已确认/未定范围及修复、close 时活 extent 拒绝、OS release failure 不使活 pointer 悬垂、overcommit 限制说明以及 no-alloc link。

NUMA 测试验证 node mask、Default acquisition/report、Strict failure、BestEffort 降级及 source recovery；backend support matrix 逐 target 声明 Default、LocalAtFault、Preferred、Bind、Interleave 能力。Linux x86_64 当前通过 `move_pages` 在真实硬件观测 placement；双节点 QEMU guest 已验证 Default placement query 和跨节点 remote-read。真实多节点硬件上的 Bind/Interleave 与 remote placement 性能仍待测量。只有实际平台 query 可用时才将 placement benchmark 作为事实；模拟器结果不得声称硬件局部性。

### 14.5 Benchmarks

| 范围 | 必须记录 |
| --- | --- |
| `RawMutex` / `FifoRawMutex` / `Mutex` | LIFO 与 FIFO 原始锁在无竞争/不同竞争度下的吞吐、CPU 时间、p50/p99/p99.9/max acquire 延迟、wait/wake 调用数、active-call demand 与实际 waiter 队列深度；FIFO handoff 按队首、队尾和 late arrival 分开报告；历史数据见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)），另见历史基准（记录已移除；见[现行规范](../benchmarks/README.md)） |
| `ThreadCache` | TLS lookup、hit/miss、上游调用、实存与收费、闲置保留、epoch、同步与托管退出 |
| 跨 context 归还 | 生产/消费比例、p50/p99、上游压力，见历史基准（记录已移除；见[现行规范](../benchmarks/README.md)） |
| `VM` | 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）：查段工作、元数据、批长、首次触写、回收、二次触写、隔离与修复 |
| `NUMA` | 节点 placement、first-touch 与 remote access 吞吐，记录 CPU affinity 与系统配置；当前 Linux x86_64 单节点结果见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)），无 remote-node 数据 |
| `Stats` | 无统计与 `Stats` wrapper 的请求成本、inspect buffer 大小和截断成本；当前本机结果见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)） |

结果记录编译器、版本、目标 OS/kernel、CPU、线程绑核、page size、随机种子、class 表、owner/queue 容量及上游 allocator。不得在没有实测时承诺优于 `SpinLock`、全局 allocator 或平台默认分配器。

## 15. 实施顺序与验收

实施按以下顺序推进；后续阶段不得绕过前一阶段的生命周期审查：

1. [x] `allocx-lock`：冻结 target raw-lock contract 与共享 ABI backend；`RawMutex` 保持 LIFO，另提供 FIFO `FifoRawMutex`；完成 wait/wake 交错模型验证和 `no-alloc` link 检查。
2. [x] `allocx-sync` `Mutex` 与 FIFO `FairMutex`：实现 RAII guard、`A: Send` auto-trait 边界；0.3 由专用分配器锁转发 Core 能力。
3. [x] `allocx-tls`：实现静态 `LocalKey`、fallible initialization、reentrancy sentinel 和目标 destructor integration。
4. [x] `ThreadCache` 注册表一次租用、精确类布局、同代复用、异代直还与同步退休。
5. [x] 可选硬账、批量与协作回收、显式托管交接。旧队列审查仅见[历史记录](../safety/remote-free-review.md)，不适用于现实现。
6. [x] `Stats` 接入：记录 `ThreadCache` counters、`Inspect` buffer 截断与饱和；不修改 Core schema。
7. [x] `VM` source：caller-owned page metadata、reservation/commit/decommit、extent lease 和部分进展报告；Linux x86_64 运行及 no-alloc link 测试通过，Android aarch64 与 Windows x86_64 编译通过。
8. [x] `NUMA`：明确支持的 VM policy backend、strict/best-effort 结果、可见降级、Linux x86_64 真实硬件测量及双节点 QEMU remote-read 验证；原生多节点硬件测量仍待补。

M4 进入可验收状态的条件：

- [x] `allocx-lock` 与 `allocx-sync` 分层，`Mutex`、`FairMutex` 与两种 raw lock 在不支持 target 不导出，默认 feature 不变。
- [x] `Mutex`/guard 满足 `A: Send` 边界；所有 Core wrapper 在锁内完整转发，`Release` 阻塞完成、无 `WouldBlock`、无分配且不 unwind。
- [ ] Linux/Android 和 Windows 的每个列入 target matrix 的 raw lock backend 通过真实 wait/wake 集成与 lost-wakeup 验证。
- [ ] TLS key、per-thread state allocator、reentrancy、static key lifetime、失败恢复及 OS exit destructor 契约实现并通过真实平台集成。
- [x] `ThreadCache` class、登记与本地表固定有界，原生绑定不可用不改变客户主请求的上游错误，`Release` 不创建 TLS state。
- [ ] 在各平台原生验证静态绑定退出、FLS 迁移、删除其他 fiber 的回调及父绑定保持。
- [x] 双重预留与退款顺序、同代控制、忙槽隔离、旧标签与限量工作票通过模型和原生用例。
- [x] 按精确请求恢复 class；注册表、预算或本地表满时不重复释放。
- [x] 显式几何上界与可选字节上界独立，`Inspect` 与 `Stats` 分开描述实存、收费和客户活块。
- [x] `Stats` 保持 fixed-size、no-allocation，类别失败与饱和语义符合 RFC 0000/Core；`ThreadCache` 未测准的字段报告 `None`。
- [x] VM 只向 allocator 暴露可访问的 committed extent；release_extent 无 OS decommit；显式 reclaim 报告部分进展；活 lease 不会被 Drop/unmap 变成悬垂指针。Android/Windows 运行集成、各目标 no-alloc link 与独立 unsafe review 仍待完成。
- [x] NUMA Strict/BestEffort 和 Default/Local/Preferred/Bind/Interleave 均有明确 backend support；降级可观察，不宣称 CPU affinity 或永久驻留。双节点 QEMU remote-read 已记录，原生多节点硬件测量仍未完成。
- [ ] 所有 M4 crate 通过无 `std`/`no-alloc` link、依赖闭包审计、target support checks、unsafe review、并发模型测试及实测平台 integration。
- [x] 发布的性能 baseline 包含竞争、保留量、跨 context 直还、VM reclaim、NUMA placement 和 Stats/Inspect 开销，且不把优化选项加入默认 feature。

当前状态：设计草案。实现、测试、OS capability 审计与 unsafe review 完成前，不得将 M4 标记为 Implemented。

## 16. 取舍与未决事项

### 16.1 取舍

- 直接归还不再等待远端 producer 或分配动态 owner descriptor，但跨线程迁移频繁时可能显著增加上游调用。
- 固定注册表用预置空间和硬容量换取元数据上界。额度申请与共享统计有同步代价，批次信用可能滞留；默认单票、不预取。
- TLS key 是进程期资源，避免跨线程枚举状态和删除 key race；代价是 OS key 稀缺，不支持短命大量 `LocalKey`。
- 只能在安全点协作清理或托管已经明确交接的登记，不能清空任意 idle thread。
- `VM` extent release 不做 decommit，保持 Core `Release` 无失败语义；物理回收变为显式可能部分失败的维护操作。
- `NUMA BestEffort` 必须报告降级，`Strict` 对策略安装失败返回错误；OS 接受策略不等于保证永久物理位置。

### 16.2 仍需平台审议

1. `RawMutex` 与 `FifoRawMutex` 的首批 target 与共享 wait/wake ABI 已按 §5.2 冻结；其他体系结构、Android 具体 API level 和无 libc target 是否加入仍需平台审议。编译时 atomic capability gate 不能代替各 target 的无隐藏锁、无分配与实际 OS 集成审计。
2. 已按 §5.4 决定不可恢复错误终止整个进程。新增目标必须另行审查终止原语、ABI 和宿主约束；不能只依据相同架构或模拟器结果开放。
3. 页表布局和部分提交已在 §11 固定。显式大页来源和具有独立所有权协议的稀疏租约仍须单独审议；普通租约不开放子区间 decommit。
4. OS overcommit 和 NUMA policy 的用户可见承诺须按目标文档校准；不支持严格 placement 的 target 不得以名称相近的 API 暗示支持。
5. 未来若引入受审计宿主凭证，必须证明实例、代次、绑定及回调的最终撤销、同步可见性和完整静止状态；仅有线程退出证据不足。

## 附录：实验计量与分层观察（`inspect-ext`）

**锁。** `allocx-lock/diagnostic-events` 的 `ProfiledRawMutex` 与 `ProfiledFifoRawMutex` 和普通锁复用同一算法；不将计数器指针加入 waiter，不重用全局 benchmark counters。`allocx-sync` 的 `ProfiledMutex`、`ProfiledFairMutex`、`ProfiledAllocMutex`、`ProfiledFairAllocMutex` 的 `view()` 只读锁计数，不获取 payload 锁。完整分配器树则以不计业务的路径持锁。LIFO 初见 LOCKED 或 FIFO 快路径失败每个完成调用记一次竞争，try 单独计。入队次数可高于竞争调用；park/wake 按实际 wait/wake 分支，Recheck 可多次等待，先通知未 armed 不调 wake。FIFO gate 与 park=2 的 spin hint 分开。解锁方发布 park=3 后只读本地增量和锁，不再读 waiter。fatal 不回调导出；禁止异步取消的边界不变。

**共享事件。** 按字段做至多四次 CAS，确证溢出置粘性位，仍未成功的增量令该字段永久降为 `LowerBound`。非阻塞诊断不是业务同步协议，写者活动时读数是 `Independent`，只能在静止窗口联合核对。没有在线清零。计量器不影响准入、唤醒、返回值或析构次序。

**ThreadCache。** 默认泛型尾参 `E = NoClassEvents`。显式 `ThreadCacheStorage<A,C,S,P,ClassEvents<C>>` 将每类七个事件放在静态 handle 内，`metadata_bytes::<N>()` 包含其实存。`class_misses` 已含没有可用 context 的 `class_context_bypass` 和之后失败的申请；静止时客户命中率为 `hits/(hits+misses)`。未匹配、预填充和损坏隔离不算客户查找。直还原因按无当前上下文、原分配绕过、异代、同代拒绝依次互斥判定，不复活 remote-free，不扫描别人的 TLS。`class_cached_bytes` 含标准化前缀，不含正在归还的块；`returning_bytes` 是现有 retained 的子量。`class_charged_bytes`、`class_rejected` 未设置预算时不可用；每类收费可含空票。旧 TLS 和 class 计数也是独立读，不能相加推断同一时刻的余额。

**VM。** `longest_rentable_pages[alignment_bytes]` 根据真实基址相位在 R/C 上连续计数，L/Q 截断；不是承诺后续提交成功。Runs 已建列读根；Flat、Bitmap 或缺列的每种对齐预扣 N 页，否则整组拒绝。映射失效不报告历史最长段。`commit_bounds` 表达已确认值和可能上界，不把隔离页算进精确已提交量。`vm-diagnostics` 的 commit/decommit/repair、失败和宽度桶按后端批次，不按页数；隔离/修复另按页数。宽度桶为 1、2–16、17–256、257+。逻辑归还不算 decommit。

**NUMA。** v1 策略编码 Default/LocalAtFault/Preferred/Bind/Interleave = 0/1/2/3/4，结果 Accepted/Degraded = 0/1，退化原因 UnsupportedBackend/BackendRejected = 1/2。`degraded_acquisitions` 与旧 `placement_degraded` 同义，只数退化配置上的成功租约，二者不相加。独立的 `PlacementSamples` 接收显式观测，至多 32 个严格递增 node ID，记录重复观测，不保留地址，不在 capture 查询 OS。选中节点次数 + 其他节点 + Unsupported + Unavailable + 其他错误 = attempted；按成功观察计算分布，零成功不产生比例。请求、配置结果与物理观察不可互推。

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
