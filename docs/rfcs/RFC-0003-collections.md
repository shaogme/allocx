# RFC 0003: Collections — Owned Containers, Strings, and Shared Pointers

- **Feature Name:** `allocx_owned_collections`
- **Status:** Implemented
- **RFC:** 0003
- **Created:** 2026-12-01
- **Updated:** 2026-12-08
- **MSRV:** Rust `1.100.1` (stable)
- **Edition:** `2024`
- **Depends on:** [RFC 0000: allocx](RFC-0000-allocx.md), [RFC 0001: Core](RFC-0001-core.md), [RFC 0002: Bootstrap](RFC-0002-bootstrap.md)
- **Scope:** M2 owned collections, strings, copy-on-write values, and single-/multi-threaded reference counting

> 本 RFC 是独立第三方 Rust 项目的规范，不是 Rust 官方 RFC，也不是已发布的稳定 API 文档。文中的 `MUST`、`MUST NOT`、`SHOULD`、`SHOULD NOT` 和 `MAY` 分别表示强制、禁止、建议、反建议和可选。当前实现与验收记录见 §16.3；`Implemented` 表示本工作区已通过本文验收，不代表 API 已发布或稳定。

## 目录

- [1. 摘要与决策](#1-摘要与决策)
- [2. 背景、目标与非目标](#2-背景目标与非目标)
- [3. Crate 边界与 feature](#3-crate-边界与-feature)
- [4. 共享所有权与错误规则](#4-共享所有权与错误规则)
- [5. `Box`](#5-box)
- [6. `BTreeMap` 与 `BTreeSet`](#6-btreemap-与-btreeset)
- [7. `String`](#7-string)
- [8. `VecDeque`](#8-vecdeque)
- [9. `LinkedList`](#9-linkedlist)
- [10. `BinaryHeap`](#10-binaryheap)
- [11. `Cow`](#11-cow)
- [12. `Rc`、`Arc` 与 `Weak`](#12-rc-arc-与-weak)
- [13. Panic、析构与失败原子性](#13-panic析构与失败原子性)
- [14. 安全边界与自动 trait](#14-安全边界与自动-trait)
- [15. 验证与性能要求](#15-验证与性能要求)
- [16. 实施顺序与验收条件](#16-实施顺序与验收条件)
- [17. 取舍与已决事项](#17-取舍与已决事项)
- [18. 参考](#18-参考)

## 1. 摘要与决策

本 RFC 将 `allocx` 的 `M2` 从“集合占位规划”落实为自有容器规范。项目将实现不依赖 Rust `alloc` 的 `BTreeMap`、`BTreeSet`、`Box`、`String`、`VecDeque`、`LinkedList`、`BinaryHeap`、`Cow`、`Rc`、`Arc`，以及 `Rc` 和 `Arc` 各自的 `Weak`。

核心决策如下：

1. 所有需要动态存储的拥有型容器都使用自己的表示和算法，并只依赖 `allocx-core::Release` 能力取得与归还字节块。不得把标准库或 Rust `alloc` 中的同名容器包装成 `allocx` 类型。
2. 没有默认 allocator 类型、全局堆、隐式 fallback 或 `std`/`alloc` 生产依赖。构造时显式传入 allocator handle；集合按值持有该 handle，借用 `arena` 时常用 `A = &Arena<_>`。
3. 预期会耗尽内存或溢出的操作提供 fallible API。资源失败不得丢失输入值，也不得改变已提交的容器内容。名字含 `try_` 的方法不得因 allocator 资源失败而 panic。
4. `allocx-btree` 的 `BTreeMap`/`BTreeSet` 沿用 RFC 0000 的经典 B-tree、固定最小度 `t = 8`、精确节点所有权及“plan → reserve → commit”插入方案；独立 `allocx-bplus` crate 则提供 §6.5 的 opt-in B+ 树类型。两种结构的类型名、节点表示和 facade feature 分开，后者不替换 `allocx::btree`。
5. `String` 由 `allocx` 自有 `Vec<u8, A>` 支撑，并始终维持 `UTF-8`；`VecDeque` 由循环连续区间支撑；`LinkedList` 每节点由同一 allocator 域单独分配；`BinaryHeap` 由 `allocx` 自有 `Vec` 支撑。
6. `Cow` 只在写入时尝试拥有化；它支持 `str` 和 `[T]`，将 allocator 作为外部借用，使拥有化生成的 `String`/`Vec` 持有同一有效 allocator handle，不要求克隆 allocator。
7. `Rc` 使用非原子计数且始终为单线程类型；`Arc` 使用目标提供的指针宽度原子计数。两者控制块均保存唯一 allocator owner，强计数归零时析构 payload，强弱计数都归零时精确释放控制块。
8. `Rc`/`Arc`/`Weak` 的引用计数增加可以溢出，默认提供 `try_clone`、`try_downgrade` 和 `try_upgrade` 等可失败 API；标准 `Clone` 与可能 panic 的便利入口只可由 `panic-api` 开启。
9. 深拷贝默认使用显式目标 allocator 的 `try_clone_in`；拥有型集合另可在 `A: Clone` 时提供 fallible `try_clone`，克隆 allocator handle 后执行深拷贝。`Rc`、`Arc` 和对应 `Weak` 的浅拷贝只增加现有控制块计数，作为例外可由 `panic-api` 提供 `Clone`。
10. `VecDeque` 允许任意容量，不要求最低容量或 2 的幂，按 `Vec` 的 fallible 增长规则扩容；逻辑索引映射必须避免 `head + index` 溢出，扩容通过最多两个 `ResizeRange` 映射环形布局。
11. `String` v1 不实现 `fmt::Write`，也不提供 `try_write_fmt`；这避免把格式化回调错误与分配错误压进同一错误通道。
12. `LinkedList` 的跨链表转接由 [RFC 0008](RFC-0008-allocation-domain.md) 定义，仅限持有可验证同域句柄的列表。
13. `Arc` 仅在 `target_has_atomic = "ptr"` 时提供；更窄原子宽度不构成部分支持。其 Send/Sync 边界要求 `T: Send + Sync`、`A: Send`，因为唯一 allocator handle 只会在最后释放路径被一个线程访问。
14. `panic-api` 为 `Rc`、`Arc`、`Weak` 提供 `Clone`、无错误 `downgrade` 与 `upgrade` 便利入口；计数溢出时 panic。默认 API 仍只提供可失败的计数操作，且 `Cow` 不实现 `Clone`。
15. B-tree v1 的最小度固定为 `t = 8`，不提供同一类型的可配置 fanout；任何后续 fanout 方案须有基准依据并由新 RFC 定义。

## 2. 背景、目标与非目标

### 2.1 背景

RFC 0000 定义了分配器组合框架和 B-tree 算法；RFC 0002 初版定义了 `allocx-raw`，并实现 `Vec<T, A>`、`source`、`buffer`、`arena` 与 facade。后续 Core raw contract 修订将 `BlockGuard`、`InitGuard` 和 `RawBuffer` 纳入 `allocx-core`，因此 M2 集合只需依赖 Core 与其他实际使用的集合 crate。`M2` 需要建立其余拥有型抽象，使应用可在固定缓冲区、`arena`、slab、buddy 或外部 allocator 上使用熟悉的数据结构，而不把这些策略耦合进容器。

在本 RFC 中，**allocator handle** 是一个实现 `allocx-core::Release` 的值，既可以是真实 allocator，也可以是对 allocator 的借用或包装。**分配域**是能识别并释放其所发出 block 的那个 allocator 实例。相同类型、相同地址、`Clone`、配置相等或相同后端都不能单独证明两个 handle 属于同一分配域。

### 2.2 目标

- 覆盖本 RFC 列出的全部类型及其相关 `Weak` 类型，不将任一类型留作“以后考虑”的占位。
- 所有生产 crate 默认 `no_std`、无 Rust `alloc`/`std` 依赖，且可独立依赖和选择性 re-export。
- 明确每种表示的数据不变量、分配次数、输入所有权、正常错误保证、析构顺序、迭代器边界和线程约束。
- 让 allocator 只需要 `allocx-core::Allocate + allocx-core::Release` 能力；`Release` 提供 range-based 默认 resize，优化实现可覆盖完整操作。
- 针对用户 `Ord`、`Clone`、`Drop`、比较或格式化回调的 unwind，保证不造成未定义行为、重复析构、双重释放或结构损坏。
- 让所有可预见的容量、分配和引用计数溢出错误通过固定大小错误类型表达。

### 2.3 非目标

- 哈希集合 `HashMap`、`HashSet` 见 [RFC 0007](RFC-0007-hash-collections.md)。本 RFC 不定义固定容量 inline 容器、`Vec`、allocator backend、全局默认堆或标准 allocator API 适配器。
- 不要求布局、ABI、节点格式、迭代器类型或边界行为与 Rust 标准库完全相同；只在明确列出的稳定语义上对齐。
- 迭代协议的适用范围见 §4.4。不要求所有集合提供 `Deref`、索引、entry API、`drain`、`splice`、持有型迭代器、serde、格式化宏或所有标准库便利 trait。`Vec`/`String` 的 slice/string 解引用和 Vec/String 的可选 serde 支持是本 RFC 明列的例外；非连续集合不因此获得切片视图。独立 `allocx-bplus` crate 的额外集合 API 按 §6.5 单独规定。
- 不保证用户回调不 panic，不保证 `panic = "abort"` 后继续运行，也不保证操作系统在 overcommit/OOM 下同步提供可恢复错误。
- 不允许安全 API 暴露裸 parts 导入/导出、通过整数地址猜测分配归属、跨分配域零拷贝拼接或隐式选择 allocator。

## 3. Crate 边界与 feature

### 3.1 Package 职责

| Crate | 公共类型 | 生产依赖 | 主要职责 |
| --- | --- | --- | --- |
| `allocx-btree` | `BTreeMap<K,V,A>`、`BTreeSet<K,A>` | `allocx-core` | 经典 B-tree 节点、搜索、更新、范围及迭代 |
| `allocx-box` | `Box<T,A>` | `allocx-core` | 单值独占拥有、`ZST` 路径及拥有权转移 |
| `allocx-string` | `String<A>` | `allocx-core`、`allocx-vec`；可选 serde feature 依赖无默认 feature 的 serde | UTF-8 字节存储与 fallible 字符串操作 |
| `allocx-deque` | `VecDeque<T,A>`、`LinkedList<T,A>` | `allocx-core` | 环形缓冲区和双向节点链表 |
| `allocx-binary-heap` | `BinaryHeap<T,A>` | `allocx-core`、`allocx-vec` | 自有 `Vec` 上的最大二叉堆 |
| `allocx-cow` | `Cow<'a,B,A>`、`ToOwnedIn<A>` | `allocx-core`、`allocx-vec`、`allocx-string` | `str` 与 `[T]` 的借用及 fallible 拥有化 |
| `allocx-rc` | `Rc<T,A>`、`Weak<T,A>` | `allocx-core` | 单线程共享拥有与弱引用 |
| `allocx-arc` | `Arc<T,A>`、`Weak<T,A>` | `allocx-core` | 原子共享拥有与弱引用 |

每个 package 只暴露 crate 根入口；实现子模块默认私有。`BlockGuard`、`InitGuard` 和 `RawBuffer` 是 `allocx-core` 根导出的正式公共 API，具有完整 unsafe contract；不再存在集合对 `allocx-raw` 的依赖，也不由 facade 再导出这些 helpers。集合 crate 不得依赖 facade、`arena`、`buffer`、`source` 或具体 backend。

`allocx-deque` 同时承载 `VecDeque` 和 `LinkedList`，因为它们共享双端序列接口与迭代器契约；两个实现仍须分离到职责明确的私有模块。其余 crate 边界使应用只启用所用数据结构，并避免让共享指针依赖所有集合。

### 3.2 Facade features

`allocx` facade 为每个 package 提供独立可选 feature：`btree`、`bplus`、`box`、`string`、`deque`、`binary-heap`、`cow`、`rc` 和 `arc`。每个 feature 只启用对应依赖并 re-export crate；`cow` 可启用 `vec` 和 `string` 作为内部所需依赖，但不因此重新导出未被用户选择的模块。`bootstrap` 仍仅表示 RFC 0002 的 `M1` 功能。

所有生产 package `default = []`。`panic-api` 为可选附加 feature，采用 facade 弱转发（含 `allocx-string?/panic-api`，String 自身不向 Vec 传递该 feature），只改变便利 API 的可见性，不改变任何类型布局、安全契约或错误语义。`allocx-vec` 和 `allocx-string` 的可选 `serde` feature 关闭 serde 默认 features；facade `serde` 只弱转发给已选择的 vec/string crate，不单独启用集合。无原子目标上，`allocx-arc` 的公共类型必须由 `target_has_atomic = "ptr"` 条件隔离；不能在不支持指针宽度原子的目标上伪造 `Arc`。

#### Feature 与目标兼容矩阵

| Facade features / 目标能力 | 依赖和 re-export | 可用 API |
| --- | --- | --- |
| 默认 features，任意支持的 `no_std` 目标 | 仅 facade 必需的 `allocx-core`；不启用集合依赖 | 导出 `core` 和显式适配器 `ViaClone`、`PanicClone`，后者默认不实现 `Clone` |
| `source` | 直接启用 `allocx-source` | 导出 `source` 模块 |
| `buffer` / `arena` | 直接启用对应 package，并传递启用 `source` 与 `allocx-source` | 只导出所选模块和其显式 feature 前置模块 |
| `vec` | 直接启用 `allocx-vec` | 导出 `vec` |
| `btree` / `bplus` / `box` | 直接启用对应 package，仅传递启用 `allocx-core` | 导出所选模块 |
| `string` / `binary-heap` | 直接启用对应 package，并传递启用 `allocx-vec` | 导出所选模块；`vec` 模块只有显式选 `vec` 才导出 |
| `deque` | 直接启用 `allocx-deque`，仅传递启用 `allocx-core` | 导出 `deque` |
| `cow`，未选择 `vec`/`string` | 直接启用 `allocx-cow`，并传递启用 `allocx-vec` 与 `allocx-string` | 只导出 `cow` 模块 |
| `rc` | 直接启用 `allocx-rc` | 导出 `rc` |
| `arc` 且 `target_has_atomic = "ptr"` | 直接启用 `allocx-arc` | 导出原子 `arc` 模块 |
| `bootstrap` | 等价启用 `buffer`、`arena`、`vec`，并传递启用 `source` 和 `allocx-source` | 仍只代表 RFC 0002 的 M1 功能 |
| `panic-api` 与集合 features | 对已选且提供 panic convenience 的可选依赖做弱转发；不单独启用集合依赖 | 提供 `PanicClone<T: TryClone>` 的 `Clone` 实现，并增加 `Vec::{push, insert}`、`VecDeque::{push_front, push_back}`、`BinaryHeap::push`、经典树与 B+ Map 的 `Index`/`VacantEntry::insert`/`Entry::or_insert*`/`Entry::or_default`、§4.4 各集合的 `Extend`/`FromIterator`，以及 `Rc`/`Arc`/`Weak` 的 `Clone`、`downgrade`、`upgrade` 便利入口 |
| `serde` 与 `vec`/`string` | 对已选的 `allocx-vec` / `allocx-string` 做弱转发；serde 依赖关闭默认 features | Vec 序列与 String 字符串的 `Serialize`；通过显式 allocator seed 反序列化，不为容器提供普通 `Deserialize` |
| `arc` 且目标不满足 `target_has_atomic = "ptr"` | Cargo 的目标依赖被排除，facade 的 cfg 导出不生效；其余所选集合照常构建 | `arc` feature 名称可用于统一 feature 配置，但不会提供 `arc` 模块或类型 |

所有集合（`Arc` 除外）适用于本 RFC 的 `no_std` 目标，不要求原子指令。只有指针宽度原子目标支持 `Arc`；更窄原子宽度不构成支持。Facade 的 `default = []` 在有无指针原子的目标上均不启用集合。`allocx-arc` 的测试专用 `allocx-testkit`/`loom` 依赖也只用于指针原子目标；无指针原子目标可构建空的 crate 外壳并验证 facade 不导出 `arc`。

### 3.3 依赖和源码约束

所有新 crate 继承工作区 MSRV、edition、license 和 lint。生产依赖只可使用 `core` 与获批的 `allocx` crate；Vec/String 可在显式开启的 serde feature 下依赖关闭默认 features 的 serde。不得依赖 `alloc`、`std`、第三方集合、系统全局堆或 FFI 容器。集合可使用 `core::alloc::Layout`，不可实现 `core::alloc::Allocator`。

源码使用 `foo.rs` 与 `foo/child.rs` 布局；禁用 `mod.rs`。外部模块默认私有，不以 `super::*` 读取父模块私有状态。类型先于使用、所有 imports 位于作用域顶部，函数和闭包参数不超过五个，三元以上 tuple 改为命名结构体。实现不得引入 `allow`/`expect` lint bypass。

## 4. 共享所有权与错误规则

### 4.1 allocator handle

所有需要 allocator 的类型都以 `A: Release` 参数化，且按值保存 `A`，或由其内部 owner 按值保存。`Release` 蕴含 `Allocate`。基础集合不要求 `A: Clone + Default + Send + Sync + 'static`，除非具体操作或明确的 auto-trait 实现需要。用 `&A` 构造集合时，Core 的引用转发保持同一 allocator 实例与分配域。

空容器构造、读取、删除、遍历、清空（不计用户析构）、`pop`、`into_inner` 和释放现存块不隐式请求新空间。空容器可以保存 allocator handle，但没有活 allocation。连续集合增长通过 Core `Release::try_resize` 迁移调用方声明的已初始化 byte ranges；默认 helper 先申请新 block、复制映射、再释放旧 block，allocator override 可以优化同一完整操作，不改变集合 bounds 或失败语义。

### 4.2 错误必须保留所有权

任何会消费用户输入值并可能失败的构造或插入 API，都必须在错误值中返还所有尚未提交的输入值。allocator handle 按值传入的构造 API 可以在错误时一并返回 handle，也可以消费并 drop handle；每个 API 必须在类型签名和文档中明确选择。已有 `Vec` 的容量构造/`try_clone_in` 行为以 RFC 0002 为准。新建的 `Box`、`Rc` 和 `Arc` 明确返回未使用的 value 与 allocator。错误结构使用具名字段与 accessor，不要求调用方从错误文本解析原因。`ReserveError` 用于容量溢出与 Core 分配错误；输入位置、UTF-8 验证或引用计数溢出使用专门错误类型。

跨包复用 Core 的 `BuildError<T,A>`；`error()` 返回 `ReserveError`，`into_parts()` 返回具名 `BuildParts<T,A> { error, value, allocator }`。错误类型不保存堆分配的消息。返回输入的操作在 `Err` 前不得更改容器内容；如果 allocator 自身记录了失败次数或保留了 cache，这不视作容器状态变更。

通用 push 错误形状为 `PushError<T>`，包含 `ReserveError` 和未插入 value；索引插入错误形状为 `InsertError<T>`，用 `OutOfBounds { index, len }` 或 `Reserve(ReserveError)` 说明失败。`BTreeMap` 插入错误返还 key/value，`BTreeSet` 错误返还 key。`BoxAllocError` 和 `SharedAllocError` 同时携带未使用的 value 与 allocator；`CowBuildError` 携带 `ReserveError` 和未使用的 allocator handle。`StringEditError` 区分字符边界/索引错误和容量错误。具体字段保持私有并提供固定 accessor。

下表固定各专用错误携带的值及正常返回保证。错误结构不得借助分配保存消息；除列出的输入外，构造失败时按值传入的普通 allocator handle 可以被消费并 drop。`try_clone_in` 的目标 allocator 也可被消费并 drop，源集合保持不变。

| 错误类型 | 携带内容 | 适用操作 |
| --- | --- | --- |
| `PushError<T>` | `ReserveError`、未插入的 `T` | 序列、字符串与堆的 `try_push*` |
| `InsertError<T>` | `OutOfBounds { index, len }` 或 `ReserveError`、未插入的 `T` | 按索引插入 |
| `TreeInsertError<K, V>` | `ReserveError`、未插入的 key/value | `BTreeMap::try_insert` |
| `SetInsertError<K>` | `ReserveError`、未插入的 key | `BTreeSet::try_insert` |
| `BoxAllocError<T, A>`、`SharedAllocError<T, A>` | `ReserveError`、未使用的 value 和 allocator | Box、Rc、Arc 构造 |
| `CowBuildError<A>` | `ReserveError`、未使用的 allocator handle | Cow 拥有化 |
| `StringIndexError` | `OutOfBounds { index, len }` 或 `NotCharBoundary { index }` | String 的 byte-index 操作 |
| `StringEditError` | `Index(StringIndexError)` 或 `Reserve(ReserveError)` | String 的插入/编辑 |
| `StringFromUtf8Error<A>` | 原始 `Vec<u8, A>`、`core::str::Utf8Error` | `String::try_from_utf8` |
| `TryFromIterError<T, A, I>` | `ReserveError`、部分 Vec、可选失败项、剩余 iterator | `Vec::try_from_iter_in` |
| `StringPushError` | `ReserveError`、未追加字符 | `String::try_push`、`String::try_extend` |
| `StringFromIterError<A, I>` | `ReserveError`、部分 String、可选失败字符、剩余 iterator | `String::try_from_iter_in` |
| `RefCountError` | `StrongCountOverflow` 或 `WeakCountOverflow` | Rc/Arc/Weak 的 fallible 计数操作 |

错误类型字段私有；公开固定 accessor 和拥有值的取回方法。`StringIndexError` 使用字节索引；`index == len` 对 `remove` 无效、对 `truncate` 有效，超出 `len` 始终为 `OutOfBounds`。`StringFromUtf8Error` 可取回原 Vec，并暴露 `valid_up_to` 与 `error_len`；不复制或丢弃非法字节。`try_with_capacity_in`、deque/heap 的同类容量构造和 `try_clone_in` 在错误中不返还 allocator，且不得残留活 block。

### 4.3 泛型用户代码

所有可能调用 `Ord`、`Clone`、`Borrow`、`Drop` 或用户 trait 实现的地方都视为潜在 unwind 点。比较或克隆尽可能先于结构提交运行；需要逐步初始化时必须使用 guard。结构提交段不得再执行 allocator 请求或用户回调。用户类型的非法 `Ord` 可产生逻辑上错误的排序结果，但不得造成越界、无界遍历、重复释放或 UB。

`try_clone_in` 始终由调用方显式提供目标 allocator `B`，不要求 `A: Clone`。`Vec`、`String`、`Box`、`VecDeque`、`LinkedList`、`BinaryHeap`、`BTreeMap`、`BTreeSet`、`BPlusTreeMap` 和 `BPlusTreeSet` 还提供 `try_clone`：只有在元素满足对应 `Clone` bound 且 `A: Clone` 时可用；它先克隆 allocator handle，再把新 handle 交给 `try_clone_in`。这只要求克隆所得 handle 能释放它自己分配的 block，不假定它与源 handle 同域。clone 失败时源集合保持不变，部分初始化的目标由 guard 清理；目标 allocator handle 可被消费并 drop。默认不实现可能因资源错误 panic 的深拷贝 `Clone` trait。共享指针的 `try_clone` 是浅拷贝计数操作，不受此规则影响。

### 4.4 0.2 操作与恢复协议

按《allocx：以 Core 为中心统一可失败操作与能力 trait》把安全契约放在 `allocx_core`（门面 `allocx::core`），实现留在各类型所属的 crate。按操作选择 bound，不因支持一种能力假定另一种。复制的固有方法和 panic 适配器经 UFCS 进入同一算法；公共 `const fn allocator` 仍可用于常量上下文。

| 能力 | 实现及约束 |
| --- | --- |
| `AllocatorAware`、`TryCloneIn` | §4.3 的十个拥有型容器公开句柄；复制另需元素、键和值各自满足 `Clone`，不额外要求 `Ord`。目标可为短借用或 `&dyn Release` |
| `TryClone` | 上述十个容器在 `A: Clone` 下返回 `ReserveError`；Rc/Arc 和两种 Weak 返回同一个 `RefCountError`，不克隆输入或重新分配 |
| `NewIn`、`TryWithCapacityIn`、`TryReserve` | 九个有空态的容器可无分配构造。Vec、String、VecDeque 和 BinaryHeap 支持容量构造；前三种支持预留。String 的容量单位是字节 |
| `TryPush<T>`、`TryPushFront<T>`、`TryPushBack<T>`、`TryInsertAt<T>` | 单项接受适用于 Vec、String（char）、BinaryHeap（`T: Ord`）；双端适用于 VecDeque、LinkedList。`try_insert_at` 仅按 Vec、VecDeque 的元素下标插入；字符边界和树键另有专用接口 |
| `TryExtend<T>`、`TryFromIterIn` | Vec、String、VecDeque、LinkedList、BinaryHeap 及两树 Map/Set 都支持借用迭代器追加和可恢复构造。哈希构造的 builder 约束见下表与 RFC 0007 |
| `TryNewIn<T,A>`、`TryDowngrade`、`TryUpgrade` | Box、Rc、Arc 失败返还 value 和原句柄；两种强弱句柄以关联类型互相约束，失效为 `Ok(None)`，不能与计数溢出合并。解包失败仍返还原 owner |
| `TryFromBorrowedIn<B,A>` | str 和切片的拥有者用借用句柄构造，失败返还原句柄。自定义映射见 §11 |

~~~rust
use allocx_core::{Release, ReserveError, TryClone, TryCloneIn};

fn duplicate<T: TryClone>(x: &T) -> Result<T, T::Error> {
    <T as TryClone>::try_clone(x)
}

fn rebind<T: TryCloneIn, B: Release>(x: &T, b: B) -> Result<T::Cloned<B>, ReserveError> {
    <T as TryCloneIn>::try_clone_in(x, b)
}
~~~

`TryClone` 不要求 `Clone`。孤儿规则禁止为任意 `T: TryClone` 实现标准 `Clone`；反向 blanket 又会与启用 `panic-api` 的共享句柄冲突。需要显式策略时用门面 `PanicClone::new(x)`（仅该 feature 提供标准克隆），或用 `ViaClone::new(x)` 把已有 `Clone` 暴露成 `TryClone<Error = Infallible>`。适配器不实现 Deref，不替原类型实现任何 trait。用户元素或句柄的 `Clone` 仍可能 panic。

嵌套可失败元素使用 `Vec::try_clone_with_in(target, copy)`，由回调显式选择内层分配域。外层预留失败返回 `CloneBuildError::Reserve`，不调用回调；回调返回错误时报告 `Element { index, cause }`，释放目标已初始化前缀。堆和树不能套用任意改变排序的回调。

**从 0.1 迁移**：同形错误采用同一 Core 类型，旧路径只作重导出或类型别名。下游若曾为两个旧类型分别实现同一 trait，应合为一个实现或使用本地包装。

| 旧入口或字段 | 0.2 行为 |
| --- | --- |
| 各包的 `PushError`、`InsertErrorKind`、`InsertError`、`RefCountError` | 统一到 Core 同名类型；`InsertErrorKind` 为非穷尽枚举 |
| `String::try_push(char)` 的 `ReserveError` | 改为 `PushError<char>`，即 `StringPushError`。用 `into_value()` 或 `into_character()` 回收字符；明确放弃字符时才用 `.map_err(\|e\| e.error())` |
| `BoxAllocError/Parts`、`SharedAllocError/Parts`、`CowBuildError` | 分别对应 `BuildError/BuildParts` 和 `BuildInError`；普通容量构造和显式域复制仍可消费目标句柄 |
| Vec/String 的 `failed_value`、`failed_character` 字段与同名 accessor | `CollectParts.failed: Option<Item>`、`CollectError::failed() -> &Option<Item>`；初次预留失败为 `None`，未调用 `next` |
| Map/Set 的 `map`、`set` 和 `key`/`value` | `partial` 和 `failed`；失败项必为 `(K,V)` 或 `K`，不包 Option。前缀保留第一个等价键，Map 用最后提交的值 |

`TryFromIterIn::Error<I>` 实现 `RecoverBuild`。泛型调用方用 `into_parts()` 取出 `error`、`partial`、`failed` 和 `remaining`，可把 `failed` 转成 `Option<Item>` 并接回尾部，不能重放已提交的前缀。在 serde visitor 内仅将原因映射到反序列化器错误，不改变原生恢复协议。

#### 迭代构造与追加

下表的每类容器都提供 `try_from_iter_in(input, allocator)` 和 `try_extend(&mut input)`。前者实现 `TryFromIterIn`，后者实现 `TryExtend<Item>`，均不依赖 `panic-api`。所有句柄须支持 `Release`，借用句柄可以不是 `Default`。

| 容器 | 输入 Item 与写入约束 | `CollectError` 的失败项 | `IntoIterator` |
| --- | --- | --- | --- |
| `Vec` / `String` | `T` / `char` | `Option<Item>`：预留失败为 `None`，消费后失败为 `Some(item)` | Vec 支持共享、可变和按值；String 不提供 |
| `VecDeque` / `LinkedList` | `T` | `T` | 共享、可变和按值 |
| `BinaryHeap` | `T: Ord` | `T` | 共享和按值，不公开可变元素 |
| B-tree 和 B+ Map / Set | `(K,V)` / `K`，`K: Ord` | `Item` | 共享和按值，Map 另支持可变值 |
| HashMap / HashSet | `(K,V)` / `K`，`K: Hash + Eq`、`S: BuildHasher`；省略 builder 的构造另需 `S: Default` | `Item` | 同上 |

构造只调用一次 `into_iter()`，错误保留原迭代器（类型 `I::IntoIter`），部分集合持有原句柄。仅 Vec 和 String 按 `size_hint().0` 预留，String 视字符个数下界为最少字节数。其余构造不预留整批。对所有容器，追加均不整批预留，遇到首个 `None` 即结束；每项只尝试一次，失败以 `PushError<Item>` 返还原因和失败项，迭代器停在失败项之后。已提交的元素和替换不回滚，用户回调 panic 不转换成资源错误。有序装载不属于这个流式契约。

重试使用 `let first: Option<C::Item> = parts.failed.into();`，随后仅对 `first.into_iter().chain(parts.remaining)` 重试追加；调用者保留该迭代器以便再次恢复。`Item = Option<U>` 的失败项 `None` 转换为 `Some(None)`，不要 `flatten`。隐式句柄构造用 `<C as TryFromIterIn>::try_from_iter(input)`，须 `C::Allocator: Default`。如调用方的扩展 trait 同名，可用 `TryExtend::try_extend(&mut dest, &mut it)` 或 UFCS 选择构造入口。

仅 `panic-api` 提供对应的 `FromIterator<Item>` 和 `Extend<Item>`：前者调用默认句柄构造，后者在已有实例上追加，**不要求 allocator 或 builder 支持 Default**。资源错误转为 panic，不向调用者交还失败项；不额外要求输入或迭代器实现 Clone、Debug。

## 5. `Box`

### 5.1 表示和构造

`allocx-box` 提供独占拥有的 sized `Box<T,A>`。它不是 `std::boxed::Box` 的别名，布局与 ABI 不兼容。内部可用 `RawBuffer<T,A>` 管理一个 slot；字段私有，无默认类型参数或全局 allocator。

~~~rust
pub struct Box<T, A: Release> { /* 私有 raw owner */ }

impl<T, A: Release> Box<T, A> {
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, BoxAllocError<T, A>>;
    pub fn allocator(&self) -> &A;
    pub fn get(&self) -> &T;
    pub fn get_mut(&mut self) -> &mut T;
    pub fn into_inner(self) -> T;
    pub fn try_clone(&self) -> Result<Self, ReserveError>
        where T: Clone, A: Clone;
    pub fn try_clone_in<B: Release>(&self, allocator: B)
        -> Result<Box<T, B>, ReserveError> where T: Clone;
}
~~~

非 `ZST` 需要一个大小为 `Layout::new::<T>()` 的 block。`ZST` 不请求 byte allocation，但仍作为一个逻辑值拥有且析构一次。构造失败返还输入 `T` 和原 allocator handle。`into_inner` 先把值从 slot 移出，再释放非 `ZST` block；不调用 `T` 的析构。普通 `Drop` 先析构 `T`，再由 raw owner 精确 release 一次。

### 5.2 API 范围

v1 可提供安全 `Deref<Target=T>` 和 `DerefMut`；解引用本身不 panic。`Index`、DST/trait object、unsizing coercion、`CoerceUnsized`、裸指针转移和标准 `Box` 互操作不属于本 RFC。`try_clone_in(&self, allocator)` 在 `T: Clone` 时可用；`try_clone` 还要求 `A: Clone`，并把 allocator handle 的副本用于新的 payload 深拷贝。克隆 unwind 必须释放目标临时资源且保持源值不变；`Box` 不实现默认 `Clone`。

## 6. `BTreeMap` 与 `BTreeSet`

### 6.1 算法依据

`allocx-btree` 保持经典内存 B-tree 实现；不得以 B+ tree、`Vec` 线性映射、标准 `BTreeMap`、第三方实现或 FFI 替代。独立的 `allocx-bplus` crate 按 §6.5 提供单独命名的 B+ map/set 类型。B+ crate 的性能验收独立于功能验收；未通过性能门槛时仍可作为 opt-in crate 存在，但必须公开失败/未决 workload，不能迁移现有 `allocx::btree` facade。若将来决定迁移默认入口或删除经典实现，须另行评审兼容性并记录破坏性变更。

每个节点用精确 `Layout` 单独分配，同一 `A` 域持有所有节点。内部节点和叶节点的 key/value slot 仅在 `len` 覆盖范围内初始化。生产 v1 最小度固定为 `t=8`：非根节点 7–15 个键，最多 16 个 child；benchmark-only 候选可测 `t=4/6/8/12`，但不引入可配置 fanout 公共 API。不存在公开节点 ABI、父指针、节点内 allocator clone、动态元数据堆或在栈上复制整个大节点。

点查找在每个节点执行二分精确搜索，命中时立即返回，未命中时返回 lower-bound child index；15 键节点最多调用 4 次 `Ord::cmp`。范围游标的边界定位继续使用 lower-bound/upper-bound。删除在搜索阶段完成所有比较，之后按需借位或合并；若节点未 underflow，则直接结束修复，不再额外检查 root collapse。

### 6.2 Map API 与拥有型结果

~~~rust
pub enum InsertOutcome<K, V> {
    Inserted,
    Replaced { unused_key: K, old_value: V },
}

impl<K, V, A: Release> BTreeMap<K, V, A> {
    pub fn new_in(allocator: A) -> Self;
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn allocator(&self) -> &A;
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
        where K: Borrow<Q>;
    pub fn get_key_value<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
        where K: Borrow<Q>;
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
        where K: Borrow<Q>;
    pub fn try_insert(&mut self, key: K, value: V)
        -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>> where K: Ord;
    pub fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
        where K: Borrow<Q>;
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
        where K: Borrow<Q>;
    pub fn first_key_value(&self) -> Option<(&K, &V)>;
    pub fn last_key_value(&self) -> Option<(&K, &V)>;
    pub fn pop_first(&mut self) -> Option<(K, V)>;
    pub fn pop_last(&mut self) -> Option<(K, V)>;
    pub fn iter(&self) -> Iter<'_, K, V>;
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V>;
    pub fn try_range<Q, R>(&self, bounds: R) -> Result<Range<'_, K, V>, RangeError>
        where K: Borrow<Q>, Q: Ord + ?Sized, R: RangeBounds<Q>;
    pub fn try_clone(&self) -> Result<Self, ReserveError>
        where K: Clone, V: Clone, A: Clone;
    pub fn try_clone_in<B: Release>(&self, allocator: B)
        -> Result<BTreeMap<K, V, B>, ReserveError>
        where K: Clone, V: Clone;
    pub fn clear(&mut self);
}
~~~

重复键时保留树内原 key，替换 value，并以 `Replaced` 返还新 key 和旧 value。新插入所需的所有 split sibling 先预留；容量/分配错误返还 key/value，树的 `root`、`len`、`height`、节点链接和既有内容保持不变。比较 panic 发生于修改前。删除不申请内存；借位和合并完成后才把移出的 payload 返回或析构。`Borrow<Q>` 的排序须与 `K` 一致，否则结果属于逻辑错误。

`try_range` 校验反向边界及双排除的相等边界，错误返回 `RangeError::InvalidBounds`。普通与范围迭代器使用固定高度游标，不分配；`IterMut` 只产生 `(&K, &mut V)`，不允许 key 可变引用。

`try_clone_in` 保留源树形状，逐节点复制已初始化的键和值，时间复杂度为 O(n)，不调用 `Ord`。`try_clone` 克隆 allocator handle 后委托给该路径。部分初始化 guard 独立记录有效键值对和已连接子节点；分配失败或 `Clone` unwind 时清理目标部分，源树保持不变。

`BTreeMap::try_extend` 以已有分配域逐项插入，失败时保留替换与插入成功的前缀，返回 `PushError<(K,V)>`，迭代器停在被拒绝项之后。新建集合的恢复协议见 §6.3.1。

### 6.3 Set API

`BTreeSet` 复用同一 crate 的 map 节点算法，以 map value `()` 表示，不额外申请 value block，也不复制或泄漏 key。`set` 的插入必须显式返还重复输入 key：

~~~rust
pub enum SetInsertOutcome<K> {
    Inserted,
    AlreadyPresent(K),
}

impl<K: Ord, A: Release> BTreeSet<K, A> {
    pub fn new_in(allocator: A) -> Self;
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn allocator(&self) -> &A;
    pub fn try_insert(&mut self, value: K) -> Result<SetInsertOutcome<K>, SetInsertError<K>>;
    pub fn get<Q: Ord + ?Sized>(&self, value: &Q) -> Option<&K> where K: Borrow<Q>;
    pub fn contains<Q: Ord + ?Sized>(&self, value: &Q) -> bool where K: Borrow<Q>;
    pub fn take<Q: Ord + ?Sized>(&mut self, value: &Q) -> Option<K> where K: Borrow<Q>;
    pub fn remove<Q: Ord + ?Sized>(&mut self, value: &Q) -> bool where K: Borrow<Q>;
    pub fn first(&self) -> Option<&K>;
    pub fn last(&self) -> Option<&K>;
    pub fn pop_first(&mut self) -> Option<K>;
    pub fn pop_last(&mut self) -> Option<K>;
    pub fn iter(&self) -> SetIter<'_, K>;
    pub fn try_range<Q, R>(&self, bounds: R) -> Result<SetRange<'_, K>, RangeError>
        where K: Borrow<Q>, Q: Ord + ?Sized, R: RangeBounds<Q>;
    pub fn try_clone(&self) -> Result<Self, ReserveError>
        where K: Clone, A: Clone;
    pub fn try_clone_in<B: Release>(&self, allocator: B)
        -> Result<BTreeSet<K, B>, ReserveError> where K: Clone;
    pub fn clear(&mut self);
}
~~~

`first`/`last` 和 `pop_first`/`pop_last` 不调用 `Ord`；`try_range` 沿用 map 的边界验证和 `RangeError` 语义，迭代器只返回 `&K`。`try_clone` 克隆 allocator handle 后执行 Map 的树复制路径。`remove` 若析构已移出的 key 时发生 panic，树的结构已修复且 key 不再归 `set` 所有。Map 与 Set 均不提供可变键。有序批建、拆分与合并独立于逐项收集。最初 v1 暂缓的 Entry、可变范围与持有型迭代器按下节扩展。

### 6.3.1 经典树公开接口扩展

经典树保持独立实现和原有 allocator 边界。以下能力以两树相同的调用语义为目标，不共享节点表示、公开类型或运行时依赖。上面示意签名中的 `Ord` 应按方法理解：构造、遍历、首尾、复制和清理不额外限制键顺序；借用查找与范围只要求 `K: Borrow<Q>, Q: Ord + ?Sized`。

- **一次搜索的 Entry**：Map 增加 `contains_key` 和 `try_entry`。后者以独占借用保存路径及容量检查结果，容量错误由 `TryEntryError::into_key` 返还键。命中保留原键并丢弃未用输入；`OccupiedEntry` 替换、移除不再比较。空位取回键或放弃不申请节点；`VacantEntry::try_insert` 先预留全部节点，失败通过 `TreeInsertError` 返还键值且树不变。成功时即使新键经过多次中位晋升也必须指向最终值槽。仅消费句柄的 `into_mut` 或插入成功可返回原树借用期的可变值。
- **可恢复收集**：两种集合的 `try_from_iter_in(items, allocator)` 经 `try_extend` 逐项调用 `try_insert`，重复键保留第一个键、Map 采用最后的值；`try_from_iter` 仅在 `A: Default` 时创建句柄。失败用 `MapTryFromIterError` 或 `SetTryFromIterError` 的 `into_parts` 取回错误、已成功处理的集合、失败项和其后的剩余迭代器，不回滚前缀。
- **迭代**：支持 `&Map`、`&mut Map`、`&Set` 和两种集合按值的 `IntoIterator`。持有型双端迭代逐个弹出端点，提前结束时释放剩余树。Map 增加 `keys`、`values`、`values_mut`、`try_range_mut`；共享视图可复制游标，不要求元素 Clone。可变视图不可克隆，前后交错时同一逻辑槽仅交付一次。范围双端、融合但不保证精确长度：同一叶内或首尾相遇时计算精确提示，否则保守估计，不套用 B+ 的叶链接算法。共享游标的 Send/Sync 均要求有效载荷 Sync，可变游标的 Send 和 Sync 分别要求有效载荷 Send、Sync；不移动 allocator。
- **过滤与代数**：`retain` 保留真值，`extract_if` 惰性移出真值。升序逐项访问；回调 panic 时当前项仍在，先前删除和已写入的值不回滚；提前丢弃不处理尾部。Set 以只读有序归并实现 `union`、`intersection`、`difference`、`symmetric_difference`、`is_subset`、`is_disjoint`，允许不同 allocator 类型，并与交相等时取左侧实例。
- **标准 trait 与门面**：提供 `Default`（`A: Default`）、`Debug`、`PartialEq/Eq`、`PartialOrd/Ord`、`Hash`，比较和哈希按有序内容而非树形或 allocator。仅默认关闭的 `panic-api` 启用 Map 的 `Index<&Q>`、`VacantEntry::insert`、`Entry::or_insert`、`or_insert_with`、`or_default` 及 Map/Set 的 `Extend`、`FromIterator`（均需 `K: Ord`，只有 `FromIterator` 另需 `A: Default`）。缺键索引或分配失败可 panic，Extend 可留下成功前缀；显式 allocator 使用者优先选择可失败接口。门面采用 `allocx-btree?/panic-api`，不单独启用树。
- **诊断**：`diagnostics` 保留全局 `BTreeMutationCounts`；新增两种集合的单树 `diagnostic_structure()`，`BTreeStructure.entries` 等于叶与内节点有效项之和。空树及单叶高度为零。

### 6.4 清理

`clear` 先将容器置为空，再将旧 root 交给固定深度 DFS guard；析构不调用 `Ord`、不申请内存。若 key 和 value 都不需要析构，guard 直接释放叶节点，不逐项扫描 payload；否则只对需要析构的类型逐项调用析构。用户 key/value 析构 panic 时，不在 unwind 过程中继续调用其他用户析构；未处理 payload 可泄漏，但每个节点 block 不得 double-free，所有仍可能访问的活 slot 不得在释放后被读写。

### 6.5 Independent B+ tree crate

`allocx-bplus` 包含 `BPlusTreeMap<K,V,A>` 和 `BPlusTreeSet<K,A>`。package 独立加入 workspace，生产依赖只有 `allocx-core`；`allocx-testkit` 仅为 dev dependency。生产代码默认 `no_std`、不依赖 Rust `alloc`/`std`/全局 allocator，也不依赖 `allocx-btree`。facade 的 `bplus` feature 默认关闭并只 re-export crate；既有 `btree` feature 保持指向经典实现。

当前实现选择内部最大 child 数 `F=63`：叶最多 64 项，非根叶至少 32 项；内部节点最多 63 个 child、非根至少 32 个。64 位平台的内部节点布局为 1024 字节；F=64 的同一布局为 1040 字节，会越过 1024 字节幂次规格。叶节点把排序 key 存于连续的 `keys[0..len]`，把 value 存在独立 payload 槽，并以 `payload_slots[0..len]` 将逻辑 key 索引映射到物理 payload 槽；搜索直接比较 key 区，未命中不读取映射或 payload。叶的 64 个 payload 槽均可使用；满叶分裂先移动已有 key/value，再放入待插入条目，结果为 32/33，不需哨兵或额外 overflow slot。此前未插桩的 8192 项候选运行显示 F=64 的中位数在 77 项里有 71 项低于 F=16、68 项低于 F=32；本轮 F=63 的 85 项筛选与实现前结果相比，B+ / std 中位数比率有 49 项下降、36 项上升，平均变化 +0.08%，通过/失败/未决分类保持 43/40/2。该运行中 Map clear 的比率区间改善，但 Set 顺序删除回退；数据集小于 LLC，因此完整性能 gate 仍待大数据集运行。所有 map entries 只在叶；内部节点保存右 child 子树最左叶 key 区首地址的非拥有 `BoundaryRef`，路由使用 upper-bound 规则。叶 key 区基址在叶生命周期内固定，移动首 key 不会改变引用地址；释放叶前仍先从 owning tree 和父节点摘除引用。叶保存双向非拥有链接用于迭代。owning graph 仅由 root 和 internal child slots 组成，所有节点都按精确 Layout request 在同一 `Release` 域分配和归还；ZST payload 仍按逻辑次数移动和 drop。`NodePtr` 用单机器字地址并借最低位标记节点类型；内部 child slots 以 `Option<NodePtr>` 显式记录空闲和已拥有状态。该表示依赖内部节点至少 2 字节对齐，不是公共 ABI。BoundaryRef 不拥有键或叶，也不延长其生命周期；释放叶前先移除引用，clone 目标必须重建引用，不能复制源树 raw pointer。

本轮结构 profile 覆盖 16/32/64 叶容量与 internal children 的组合；生产 internal fanout 仍为 F=63。此前 SoA/AoS 候选筛选针对的是旧的槽位间接搜索路径，是历史测量而非当前实现的开关或性能证据。叶容量固定为 64、internal fanout 固定为 63；源码不保留布局或 fanout 候选 cfg。此前两轮缓存内 85 项候选筛选的摘要保留在本段；该历史筛选与经典 B-tree 的对照不再作为当前 benchmark 口径。连续 key 布局的实施与验证记录见 [B+ tree crate plan](../plans/bplus-tree-crate.md)。small 工作集结果按 [B+ 性能运行记录](../plans/bplus-tree-crate.md#5-b-性能运行记录) 记录，只作快速筛选，不代表通过超 LLC 正式性能 gate。crate 仍保持 opt-in。

API 对齐 §6.2–§6.4 的所有权语义：`new_in`、借用查找、fallible `try_insert`、移除/首尾操作、双端迭代、只读 `try_range`、fallible clone 与 `clear`；Set 复用 Map 的 `()` value。Map 重复 key 保留树内 key，并返还未使用 key 和旧 value；分配错误返还输入且结构不变。插入在修改前完成全部 Ord 调用和精确 sibling/root 预留，commit 不比较、不分配、不析构。删除先完成比较、再移除叶 payload 并进行借位/合并/root collapse，不分配。`RangeError::InvalidBounds`、`Borrow<Q>` 排序一致性和析构 panic 语义沿用本 RFC 已定义的集合契约。

Map/Set 普通迭代器为双端、`ExactSizeIterator`、`FusedIterator`；范围迭代器为双端、`FusedIterator`，不承诺精确长度。Map `IterMut` 仅返回 `(&K,&mut V)`。`try_clone_in` 保留树形状且不调用 Ord；使用最大高度界定的显式栈遍历，部分目标结构由 guard 清理。Drop/clear 只沿 owning child graph 遍历，用户析构 panic 时可泄漏尚未处理 payload，但不得 double-drop 或 double-free。raw pointer auto traits 与经典 B-tree 保持同等 bounds：Map `Send` 要求 `K: Send, V: Send, A: Release + Send`，`Sync` 要求 `K: Sync, V: Sync, A: Release + Sync`；Set 移除 V 条件，正负 bounds 均需验证。

Map 另提供 `keys`、`values`、`values_mut` 和可变范围 `try_range_mut`；可变迭代器只产生 `(&K, &mut V)`。Map 与 Set 均提供消费型双端 `IntoIterator`，以端点删除逐步消费条目，提前结束时析构剩余树。Map/Set 的只读迭代器与范围在 `K: Sync, V: Sync` 时实现 `Send + Sync`；可变迭代器与可变范围的 `Send` bound 为 `K: Send, V: Send`，`Sync` bound 为 `K: Sync, V: Sync`。Set 投影迭代器及 Map 的 key/value 投影沿用基础迭代器的 bounds。

`Range`/`RangeMut` 在两端位于同一叶时报告精确 `size_hint`；端点叶相邻时也可报告精确长度，跨越更多叶时下界至少包含前端叶剩余项和后端叶起始至端点项，上界为 `None`。SetRange 必须转发底层 Range 的 `size_hint`，并提供 `count` 与由后端游标取得的 `last`。

### B+ Map/Set API 扩展

`BPlusTreeMap` 增加 `contains_key` 和 `try_entry`。`try_entry` 只搜索一次并缓存路径；vacant key 的 `VacantEntry::try_insert` 沿该路径检查容量、预留 split/root 节点并提交，不再执行第二次搜索。预留失败返回 `TreeInsertError` 和原 key/value，树不变；容量溢出由 `TryEntryError` 返回原 key。`OccupiedEntry` 提供 key/value 访问、替换和移除。`VacantEntry::insert`、`Entry::or_insert*`、Map `Index`、标准 `Extend`/`FromIterator` 是资源失败时可能 panic 的便利 API，仅由独立的 `panic-api` feature 暴露；默认构建使用 fallible API。闭包式默认值仅在 entry vacant 时调用。

`allocx-bplus` 的 `panic-api` 默认关闭。默认公共 API 对可预见的容量和 allocator 失败使用 `Result`/`Option`，不得显式调用 `panic!`、`unwrap` 或 `expect`；集合自身因资源失败而 panic 的便利入口只能在该 feature 下编译。用户提供的 `Ord`、`Clone`、`Drop`、迭代器和 entry 默认值回调仍可能 unwind，不属于此保证。

Map/Set 在 `A: Default` 时实现 `Default`。开启 `panic-api` 后，`K: Ord` 即可用 `Extend`，`FromIterator` 另需 `A: Default`；Map 另提供 `Index<&Q>`。两种构造与追加共用 `try_extend` 的逐项提交循环，重复键保留原键，Map 采用最后成功的值。两种集合均实现 `Debug`、`PartialEq`、`Eq`、`PartialOrd`、`Ord` 和 `Hash`，并支持借用迭代。标准 `Extend`/`FromIterator` 没有错误返回通道，节点分配失败时会 panic；显式 allocator 调用方应使用 `try_from_iter_in`，或在 `A: Default` 时使用 `try_from_iter`。若构建失败，错误保留成功构建的前缀集合、失败项和剩余输入迭代器，供调用方恢复。

Map 和 Set 提供无额外缓冲区的 `retain` 与惰性 `extract_if`。Set 另提供按排序迭代器合并实现的 `union`、`intersection`、`difference`、`symmetric_difference`、`is_subset` 和 `is_disjoint`；代数迭代器不分配并按升序产生结果。过滤回调 panic 时，已完成的删除维持树结构，当前未提交的条目仍在树内；`extract_if` 提前 drop 时保留尚未访问的条目。

Map `Iter`/`Range` 与 Set `SetIter`/`SetRange` 可克隆游标，且不要求 `K` 或 `V` 实现 `Clone`；`IterMut` 不可克隆。整树迭代器和范围迭代器的 `nth`/`nth_back` 按叶容量跳跃，并将另一端游标作为硬边界；范围跳跃越界后必须保持融合为空。整树迭代器的 `count` 使用剩余条目数，双端交错仍不得重复产出。

当前实现使用连续 key 区和独立 payload 槽目录；SoA/AoS 与 fanout 的旧候选 cfg 均已删除。small 工作集 benchmark 仅作快速筛选，不构成性能验收；工作集模式和运行记录见 [B+ tree crate plan](../plans/bplus-tree-crate.md#5-b-性能运行记录)，统一入口见 [tree benchmark runner](../../scripts/bench-tree.py)。Fanout、separator 搜索和节点分配策略不能由局部候选结果推断跨平台优势。完整结构约束、插入/删除事务、统计口径和 1.05 gate 见 RFC 0000 §11.11 与 [B+ tree crate plan](../plans/bplus-tree-crate.md)。全部 workload 的逐项 `B+ / std` 95% 配对 bootstrap 上界都不高于 1.05，且安全、输入返还和空间成本验收通过之前，不允许把该 crate 接入现有 `btree` facade。

## 7. `String`

### 7.1 表示与不变量

`String<A>` 由 `allocx-vec::Vec<u8, A>` 支撑。其长度、容量和 allocator 由 `Vec` 管理；所有可见字节始终是有效 `UTF-8`。空字符串无 allocation。`String` 不复制 `Vec` 的算法，也不把标准 `String` 或 `format!` 作为后端。

容量变化经 Vec 的 RawBuffer 入口调用 `Release::try_resize`；已初始化 UTF-8 字节以一个从 offset 0 到 offset 0 的 range 迁移。默认 helper 不改变 UTF-8 字节，resize 失败时 String 的 pointer、capacity、长度及内容保持不变。

~~~rust
impl<A: Release> String<A> {
    pub fn new_in(allocator: A) -> Self;
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError>;
    pub fn len(&self) -> usize;
    pub fn capacity(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn allocator(&self) -> &A;
    pub fn as_str(&self) -> &str;
    pub fn try_from_str_in(text: &str, allocator: A) -> Result<Self, ReserveError>;
    pub fn try_from_iter_in<I>(input: I, allocator: A)
        -> Result<Self, StringFromIterError<A, I::IntoIter>>
        where I: IntoIterator<Item = char>;
    pub fn try_extend<I: Iterator<Item = char>>(&mut self, input: &mut I)
        -> Result<(), StringPushError>;
    pub fn try_clone(&self) -> Result<Self, ReserveError> where A: Clone;
    pub fn try_clone_in<B: Release>(&self, allocator: B)
        -> Result<String<B>, ReserveError>;
    pub fn try_from_utf8(bytes: Vec<u8, A>)
        -> Result<Self, StringFromUtf8Error<A>>;
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError>;
    pub fn try_push_str(&mut self, text: &str) -> Result<(), ReserveError>;
    pub fn try_push(&mut self, ch: char) -> Result<(), StringPushError>;
    pub fn pop(&mut self) -> Option<char>;
    pub fn remove(&mut self, byte_index: usize) -> Result<char, StringIndexError>;
    pub fn try_insert_str(&mut self, byte_index: usize, text: &str)
        -> Result<(), StringEditError>;
    pub fn truncate(&mut self, byte_index: usize) -> Result<(), StringIndexError>;
    pub fn clear(&mut self);
}
~~~

`try_push_str` 先一次性 reserve 全部追加字节，再用 Vec 的 Copy slice API 复制并一次提交长度；资源错误时内容和 `UTF-8` 不变量不变。`try_insert_str` 先验证字节索引和字符边界，再一次 reserve，将后缀整体右移一次、复制插入字节并提交长度。`remove` 先验证边界并读取完整字符，再整体左移后缀一次并截短；尾部编辑不搬移后缀。空追加和空插入不改变内容。提交阶段不再分配，容量错误时已提交内容保持不变。`try_from_str_in` 使用显式 allocator 复制字符串。`try_extend` 只接受 `char`，失败时目标仍是有效 UTF-8，返还完整字符，未消费尾部留给调用方。`try_from_iter_in` 另把部分字符串和迭代器一起交还，首次预留失败时未读取输入。遍历显式选 `.chars()` 或 `.bytes()`，不实现 `IntoIterator`。`try_clone` 克隆 allocator handle 后执行深拷贝。所有以 `byte index` 修改字符串的 `API` 都验证范围和字符边界，错误返回位置，不 panic。`try_from_utf8` 成功时无复制转移底层 `Vec`；失败时返回原 `Vec` 和 `core::str::Utf8Error`，不丢弃字节。`String::from_utf8_lossy` 因替换非法序列可能增长，不属于 v1。

### 7.2 展示与格式化

`String` 提供无分配的 `Deref<Target = str>`、`DerefMut`、`AsRef<str>`、`Borrow<str>` 和 `BorrowMut<str>`。可变解引用只提供安全 `str` 操作，不暴露字节缓冲或更改长度。`str` 索引仍可能因越界或非字符边界而 panic；应用可在自己的 crate 中启用 `clippy::indexing_slicing = "deny"`。默认不提供 `remove` 越界 panic、`From<&str>` 等可能隐式依赖全局堆的接口。

启用可选 `serde` feature 时，`Serialize` 按字符串输出。`StringDeserializeSeed<A>` 消费显式 allocator handle 并通过 visitor 构造 String；分配失败映射为 serde 错误，且不为 `String<A>` 实现需要隐式 allocator 的普通 `Deserialize`。

`fmt::Write` 的错误通道无法区分格式化失败和 allocator 耗尽，因此 v1 不为 `String` 实现该 trait，也不提供 `try_write_fmt` 或格式化宏。未来如要提供 fallible formatting，须由单独 RFC 定义 formatter 错误与 `ReserveError` 的区分、部分写入保证及临时存储策略。`Display` 等只读格式化实现若不分配，可独立提供。

## 8. `VecDeque`

### 8.1 存储模型

`VecDeque` 使用自有 raw block 保存环形序列，不通过 `std::collections::VecDeque`。非 `ZST` 且 `capacity > 0` 时 `head < capacity` 且 `len <= capacity`；`capacity == 0` 时 `head == 0` 且 `len == 0`。逻辑索引 `i` 对应环绕区间中的第 `i` 个槽，已初始化槽恰为从 `head` 开始的 `len` 个位置。`ZST` 不申请 block，`head` 固定为零、`capacity` 为 `usize::MAX`，并用 `len` 跟踪逻辑实例数。

容量不要求为 2 的幂，也不设最低容量；`try_with_capacity_in(n, ...)` 的成功容量至少为 `n`，实际增长策略可沿用 `Vec` 的几何增长或精确增长。所有逻辑长度运算与数组布局都先检查溢出。环形索引不得直接以可能溢出的 `head + index` 取模；可先比较 `index` 与 `capacity - head`，再用 checked、已证明有界的加减得到槽位。

### 8.2 API 与增长

~~~rust
impl<T, A: Release> VecDeque<T, A> {
    pub fn new_in(allocator: A) -> Self;
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError>;
    pub fn len(&self) -> usize;
    pub fn capacity(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError>;
    pub fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>>;
    pub fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>>;
    pub fn pop_front(&mut self) -> Option<T>;
    pub fn pop_back(&mut self) -> Option<T>;
    pub fn get(&self, index: usize) -> Option<&T>;
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T>;
    pub fn try_insert(&mut self, index: usize, value: T) -> Result<(), InsertError<T>>;
    pub fn remove(&mut self, index: usize) -> Option<T>;
    pub fn make_contiguous(&mut self) -> &mut [T];
    pub fn iter(&self) -> Iter<'_, T>;
    pub fn iter_mut(&mut self) -> IterMut<'_, T>;
    pub fn try_clone_in<B: Release>(&self, allocator: B)
        -> Result<VecDeque<T, B>, ReserveError> where T: Clone;
    pub fn try_clone(&self) -> Result<Self, ReserveError>
        where T: Clone, A: Clone;
    pub fn clear(&mut self);
}
~~~

`try_clone_in` 先克隆到目标 allocator；`try_clone` 克隆 allocator handle 后委托给该方法。源队列保持不变。容量已有空槽时，前后端 push 在检查长度溢出后直接写入；容量不足时沿原增长路径处理。扩容调用 Core `Release::try_resize`，将逻辑环的至多两段源区间映射到新 block 的连续初始化前缀。默认 helper 先申请新 block，再按 ranges 复制，最后释放旧 block；成功后 `head = 0` 并提交新 `capacity`。失败时 `head`、`len`、`cap`、request、逻辑元素次序和输入 value 不变。VecDeque v1 不公开双段切片视图；物理分段由 `head` 和长度决定。range 的 byte offset 与长度、head/长度及元素大小乘法均使用 checked arithmetic；未初始化槽不加入映射。ZST 不生成 ranges，也不调用 allocator；容量不变仍为 no-op，不线性化。`try_insert` 的索引有效性检查先于分配；若需移动两侧元素，重叠区间用正确的 copy 语义处理。`make_contiguous` 不分配，可在 `&mut self` 下原地旋转/移动有效元素；其算法不得创建重叠可变引用。

标准索引、`drain`、`splice`、`rotate`、零拷贝双段视图、`append` 和 `split_off` 初版延后。借用迭代器双向混用时以剩余元素数防止重复产出。

队列使用 `try_push_back` 按逻辑顺序逐项追加，不因迭代而线性化。标准借用迭代复用 `iter/iter_mut`。`IntoIter<T,A>` 持有整个队列，由 `pop_front/pop_back` 取出元素；未消费槽及 backing block 由队列析构处理，耗尽时不必立即释放。

## 9. `LinkedList`

### 9.1 节点和 allocator 域

`LinkedList` 使用自有双向非侵入链表。每个节点为一个精确布局的分配，只包含私有 `prev`、`next` 和一个已初始化的 `T`。链表对象保存唯一 allocator handle、由 `Layout::new::<Node<T>>()` 得出的精确 `AllocRequest`、`head`、`tail` 和 `len`；空链表无 sentinel allocation。所有节点必须属于该链表保存的同一分配域。链表级 request 增加固定容器元数据，避免每个节点保存可由 `T` 唯一重建的 request；例如 `LinkedList<u64>` 的节点 request 为 24 字节。

即使 `A` 类型一致或相等，也不得据此跨域转接节点。0.3 按 [RFC 0008](RFC-0008-allocation-domain.md) 引入外层分配域锚点，不增加每节点 owner tag。

### 9.2 API 和失败保证

~~~rust
impl<T, A: Release> LinkedList<T, A> {
    pub fn new_in(allocator: A) -> Self;
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn allocator(&self) -> &A;
    pub fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>>;
    pub fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>>;
    pub fn pop_front(&mut self) -> Option<T>;
    pub fn pop_back(&mut self) -> Option<T>;
    pub fn front(&self) -> Option<&T>;
    pub fn front_mut(&mut self) -> Option<&mut T>;
    pub fn back(&self) -> Option<&T>;
    pub fn back_mut(&mut self) -> Option<&mut T>;
    pub fn iter(&self) -> Iter<'_, T>;
    pub fn iter_mut(&mut self) -> IterMut<'_, T>;
    pub fn try_clone_in<B: Release>(&self, allocator: B)
        -> Result<LinkedList<T, B>, ReserveError> where T: Clone;
    pub fn try_clone(&self) -> Result<Self, ReserveError>
        where T: Clone, A: Clone;
    pub fn clear(&mut self);
}
~~~

`try_push_front`/`try_push_back` 使用链表缓存的精确 request 分配并完整初始化新节点，再修改现有 `head`/`tail` 链接和 `len`；错误返还输入 `T`，原列表不变。`pop_front`/`pop_back` 先解除唯一拥有边并更新首尾和 `len`，再读出 `T` 并以同一 request `release` 节点。借用迭代器从两端推进，以剩余数防止重复。

标准借用迭代复用 `iter/iter_mut`。`LinkedListIntoIter<T,A>` 持有原表，每次取值先摘链并释放对应节点。普通 `try_extend` 总是逐项 `try_push_back`，即使输入恰好来自另一链表也不直接接管节点。

两类双端序列的按值迭代器均不另行分配，支持双端、精确长度和融合迭代。提前结束或消费者 unwind 时，若元素析构不 panic，原容器使用原句柄和请求清理所有剩余项；已交付项归调用方。若元素析构本身 panic，未处理项可能泄漏，但不得重析构或使用已释放存储。

`try_clone` 克隆 allocator handle 后执行逐节点深拷贝；分配失败或元素 `Clone` unwind 时，源列表不变且目标已构造节点被清理。

当两表的 allocator 都实现 `DomainMember` 时，`try_append(src)`、`try_splice(at, src)` 和 `try_splice_range(at, src, start..end)` 分别转接整表至末尾、整表至指定间隙和半开区间至指定间隙。先检查目标、源，合法空区间无需同根；其余检查长度、精确请求和同域。任何 `TransferError` 均保留两表原状。整表追加 O(1)，其他操作只需从最近端定位各边界，提交均为 O(1)。不提供随机访问、节点裸指针或事后改绑分配器。

### 9.3 复杂度与代价

双端 `push`/`pop` 为 `O(1)` 次链操作和每次 `push` 一次 allocator 请求；迭代 `O(n)`，索引查找不提供。节点分配与指针元数据使其局部性和开销不如连续容器；实现文档和基准不得宣称其优于 `VecDeque` 的常见队列工作负载。

## 10. `BinaryHeap`

`BinaryHeap` 是最大二叉堆，以 `allocx-vec::Vec<T, A>` 保存完全二叉树布局，不依赖标准 `BinaryHeap`。父索引为 `(i - 1) / 2`，子节点为 `2 * i + 1` 和 `2 * i + 2`，所有乘加和边界判定使用 checked 运算或已证明不溢出的等价比较。

~~~rust
impl<T: Ord, A: Release> BinaryHeap<T, A> {
    pub fn new_in(allocator: A) -> Self;
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError>;
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn capacity(&self) -> usize;
    pub fn allocator(&self) -> &A;
    pub fn peek(&self) -> Option<&T>;
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>>;
    pub fn pop(&mut self) -> Option<T>;
    pub fn into_sorted_vec(self) -> Vec<T, A>;
    pub fn iter(&self) -> Iter<'_, T>;
    pub fn try_clone_in<B: Release>(&self, allocator: B)
        -> Result<BinaryHeap<T, B>, ReserveError> where T: Clone;
    pub fn try_clone(&self) -> Result<Self, ReserveError>
        where T: Clone, A: Clone;
    pub fn clear(&mut self);
}
~~~

`try_push` 先 `reserve`，再基于 value 与父节点比较计算最终上浮路径，比较阶段不修改堆；随后无分配地移位并提交 value。`pop` 先只读地沿较大子节点走到叶层，再由叶层向上比较末项以确定最终深度；随后无分配地移位并提交根值转移。固定栈路径记录比较结果，所有 `Ord` 调用都在任何元素移动之前完成。比较 panic 不得留下部分移动或未初始化 slot；`try_push` 中已成功完成的 reserve 可以使容量增长，但元素、长度和堆序保持不变。若实现无法在固定栈路径中预先完成比较，应改用有守卫的恢复方案并给出可证明的不变量。

`try_clone` 克隆 allocator handle 后复制底层 Vec；该复制保留堆的内部顺序，不调用 `Ord`。

从迭代器构造和追加都逐项 `try_push`，为成功前缀维持堆序；向大小 n 的堆追加 m 项最坏比较次数为 O(m log(n+m+1))。不先填满底层 Vec 再一次建堆，不为普通迭代提供任意可写的元素引用。

`peek_mut`、`retain`、`append`、迭代中排序、min-heap 包装及 bulk heapify 初版延后。迭代器不承诺有序；`into_sorted_vec` 为 `O(n log n)`，可复用原 `Vec` allocation，不因转换隐式改换 allocator。

## 11. `Cow`

### 11.1 类型范围

`allocx-cow` 提供自有 copy-on-write `enum`，并支持 `B = str` 与 `B = [T]`。其 allocator 通过借用传入，避免克隆或自引用 allocator：借用态同时借用源数据和 `A`；拥有化后，内部 `String<&'a A>` 或 `Vec<T, &'a A>` 持有同一 allocator 引用。

~~~rust
pub trait ToOwnedIn<A: Release> {
    type Owned: TryFromBorrowedIn<Self, A>;

    fn try_to_owned_in(&self, allocator: A) -> Result<Self::Owned, CowBuildError<A>> {
        <Self::Owned as TryFromBorrowedIn<Self, A>>::try_from_borrowed_in(self, allocator)
    }
}

pub enum Cow<'a, B: ?Sized, A: Release + ?Sized>
where
    B: ToOwnedIn<&'a A>,
{
    Borrowed { value: &'a B, allocator: &'a A },
    Owned(<B as ToOwnedIn<&'a A>>::Owned),
}
~~~

`ToOwnedIn` 在 Cow 包内选择拥有类型；构造逻辑由拥有者实现 Core 的 `TryFromBorrowedIn`。自定义映射请把构造迁至本地拥有类型（必要时加新类型包装），并实现 `Borrow` 和 `BorrowMut`。

`ToOwnedIn` 的 `str` 实现生成 `String<&A>`；`[T]` 实现要求 `T: Clone` 并生成 `Vec<T,&A>`。切片拥有化先分配目标容量，再以初始化 guard clone。若分配返回错误，`Cow` 仍是原借用态；若用户 `Clone` panic，目标 guard 清理已成功 clone 的前缀，原 `Cow` 仍然有效。

### 11.2 API

~~~rust
impl<'a, B: ?Sized, A: Release + ?Sized> Cow<'a, B, A>
where
    B: ToOwnedIn<&'a A>,
{
    pub fn borrowed(value: &'a B, allocator: &'a A) -> Self;
    pub fn owned(value: <B as ToOwnedIn<&'a A>>::Owned) -> Self;
    pub fn is_borrowed(&self) -> bool;
    pub fn is_owned(&self) -> bool;
    pub fn as_ref(&self) -> &B;
    pub fn try_to_mut(&mut self)
        -> Result<&mut <B as ToOwnedIn<&'a A>>::Owned, CowBuildError<&'a A>>;
}
~~~

`try_to_mut` 仅借用态首次分配/clone；成功后替换为 owned，后续调用不分配。若返回错误，borrowed value、`Cow` 判别态及 allocator 仍保持原样。`Deref<Target = B>` 可提供只读视图；默认不实现 `DerefMut`，因为该 trait 无法报告拥有化分配错误。调用者通过 `try_to_mut` 取得 owned `String`/`Vec` 后修改。

`Cow` 本身不拥有 allocator 生命周期；它借用外部 allocator，调用方须保证该 allocator 活过 `Cow` 和 owned 内部容器。v1 不实现 `Clone`，避免为 owned 分支隐式选择 allocator；也不提供基于任意 `ToOwned` 的全泛型 `Cow`，不自动支持 B-tree、`Box` 或链表的拥有化。

## 12. `Rc`、`Arc` 与 `Weak`

### 12.1 两种共享指针

`Rc<T, A>` 与 `Arc<T, A>` 都是 `allocx` 自有、单个 payload、单个 allocator block 的共享拥有指针。二者指向不同 crate 的类型；`Weak<T, A>` 也分别位于 `allocx-rc` 和 `allocx-arc`，不得混用。两者不包装标准库实现。`Rc` 和 `Arc` 在 strong owner 存活期间实现安全 `Deref<Target = T>`；`Weak` 不实现 `Deref`，payload 只有成功升级后才可借用。

每个成功构造请求一个足以容纳私有 control block、allocator handle 和 `T` 的精确布局。控制块包含 strong count、weak count、`ManuallyDrop<A>` 和 `MaybeUninit<T>`。唯一 allocator handle 跟随控制块活到最后一个显式 `Weak` 消失；`Weak` 不持有 `T` 的活引用。

初始 strong count 为 1，weak count 为 1（表示隐式 weak sentinel）。每个 `downgrade` 增一个显式 weak。强 count 到零时，`T` 恰好析构一次，随后释放隐式 weak；显式 `Weak` 可以继续存在，但升级返回 `None`。最后 weak 计数到零时，从控制块取出 allocator handle，精确 `release` 控制块 block，再正常结束该 handle 的生命周期。控制块析构不再访问已释放的内存。

### 12.2 fallible API 与计数溢出

~~~rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefCountError {
    StrongCountOverflow,
    WeakCountOverflow,
}

impl<T, A: Release> Rc<T, A> {
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, SharedAllocError<T, A>>;
    pub fn try_clone(&self) -> Result<Self, RefCountError>;
    pub fn try_downgrade(&self) -> Result<Weak<T, A>, RefCountError>;
    pub fn strong_count(this: &Self) -> usize;
    pub fn weak_count(this: &Self) -> usize;
    pub fn try_unwrap(this: Self) -> Result<T, Self>;
}

impl<T, A: Release> Weak<T, A> {
    pub fn try_clone(&self) -> Result<Self, RefCountError>;
    pub fn try_upgrade(&self) -> Result<Option<Rc<T, A>>, RefCountError>;
}
~~~

`Arc` 具有同样形状，返回值分别为 `Arc` 与 `Weak<T, A>`。共享构造的错误返还 value 和 allocator；计数增加使用 checked CAS/checked arithmetic，达到 `usize::MAX` 时不回绕、不丢 handle，原计数不变。`try_upgrade` 的 `Ok(None)` 表示 strong 已到零，`Err(StrongCountOverflow)` 表示对象仍有强 owner 但无法增加计数。

公开 `weak_count` 返回显式 `Weak` handle 数，不包含 control block 保持 `T` 活着时使用的隐式 sentinel；`T` 已析构后仍存活的 `Weak` 数就是 control block 的 weak counter。`strong_count` 和 `weak_count` 是观测快照，不保证在其他线程并发增减时构成同一时刻的组合状态。

`try_unwrap` 在且仅在可原子地将唯一 strong owner 变为零时取走 `T`。对 `Arc`，成功 CAS 使用 `Acquire` 次序以同步此前 owner 的 release；失败使用 `Relaxed`。已有 `Weak` 可以继续存在，但之后不能 `upgrade`；它们仍负责最终释放控制块。失败时原共享指针原样返还。

`panic-api` 为 `Rc`、`Arc`、各自的 `Weak` 实现 `Clone`，并增加 `downgrade` 与 `Weak::upgrade` 便利方法。它们在计数溢出时 panic，不能饱和、回绕或把溢出误报为对象已销毁；`upgrade` 只有在 strong count 已归零时返回 `None`。共享指针的 `Clone` 只复制 owner handle 并增加同一控制块的计数，不克隆 allocator 或 payload。默认构建只暴露 fallible 计数 API。

### 12.3 弱引用失效和释放顺序

`Weak::upgrade` 不得在 strong count 已为零后重新创建 owner。最后一个 strong 执行线程负责析构 `T` 和减少隐式 weak；最后一个显式 weak 释放控制块。错误 memory ordering、先释放控制块再销毁 `T`、或通过 raw pointer 检查后再无原子地增加 strong 都违反契约。

`Weak` 的空构造和 dangling 空值优化不属于 v1；`Weak` 只能由成功 `try_downgrade` 产生。`get_mut` 和 `make_mut` 初版不提供，因为它们需要可靠地阻止并发 `Weak` 升级，并定义克隆分离语义。`Rc`/`Arc` 不暴露 raw parts 或通过 pointer address 判断归属。

### 12.4 Rc 与 Arc 的线程约束

`Rc` 计数使用 `Cell<usize>` 或等效非原子存储；`Rc` 和其 `Weak` 必须为 `!Send + !Sync`。任何安全路径都不得跨线程访问同一计数。

`Arc` 只在 `target_has_atomic = "ptr"` 时公开，控制计数使用 `AtomicUsize`；不为只有更窄原子的目标提供另一种公开计数宽度。strong/weak 增量使用 checked compare-exchange，成功与失败次序均为 `Relaxed`；`upgrade` 的成功 CAS 使用 `Acquire`，失败使用 `Relaxed`。strong/weak 减少使用 `Release`；观察到最后一个 owner 后执行 `Acquire` fence，再析构 `T` 或释放控制块。每个操作及 panic 清理路径仍须在 unsafe review 中逐项论证。

`Arc<T, A>` 和 `Weak<T, A>` 的 `Send + Sync` 只在 `T: Send + Sync` 且 `A: Release + Send` 时实现。allocator handle 只由最后 weak owner 访问；原子计数保证该访问唯一，因此不要求 `A: Sync`。不满足这些 bounds 时保留非线程安全性质。所有 unsafe auto-trait impl 均须按 `allocx-core` 不变量解释 payload、计数、allocator 与析构线程的合法性。

| 类型 | `Send` 条件 | `Sync` 条件 |
| --- | --- | --- |
| `Vec<T,A>`、`VecDeque<T,A>`、`LinkedList<T,A>`、`BinaryHeap<T,A>`、`Box<T,A>` | `T: Send, A: Release + Send` | `T: Sync, A: Release + Sync` |
| `String<A>` | `A: Release + Send` | `A: Release + Sync` |
| `BTreeMap<K,V,A>` | `K: Send, V: Send, A: Release + Send` | `K: Sync, V: Sync, A: Release + Sync` |
| `BTreeSet<K,A>` | `K: Send, A: Release + Send` | `K: Sync, A: Release + Sync` |
| `Cow<'a,B,A>` | `B: Sync`、`A: Sync` 且 owned associated type 为 `Send` | `B: Sync`、`A: Sync` 且 owned associated type 为 `Sync` |
| `Rc<T,A>`、`Weak<T,A>`（`allocx-rc`） | 永不实现 | 永不实现 |
| `Arc<T,A>`、`Weak<T,A>`（`allocx-arc`） | `T: Send + Sync, A: Release + Send` | `T: Send + Sync, A: Release + Send` |

`Vec`、`VecDeque`、`String` 和 `BinaryHeap` 通过 `RawBuffer`/`Vec` 持有的 raw pointer 不得意外压窄上述 bounds；相应 unsafe impl 只恢复与 payload 及 allocator handle 等价的线程边界。

## 13. Panic、析构与失败原子性

### 13.1 正常错误路径

- allocator 返回 `Err`、布局/长度溢出、无效索引或引用计数到顶时，不允许改变已提交元素、节点链接、长度或 owner 数量。`Release::try_resize` 的任意错误都是最终错误，不按 `UnsupportedLayout` 或聚合 error 重试。
- 默认 resize helper 在提交前持有新 block；旧 block 只在所有初始化值迁移后释放。容器只在成功返回后提交 pointer、capacity、request 或 `head`，这些更新之间不得再有可失败操作或用户回调。
- `Release` 不分配且不 unwind，遵守 RFC 0001 `allocx-core` 契约。集合先释放其所有活 block，再结束 allocator handle 的生命周期；allocator handle 自身的 `Drop` 属于用户代码，允许 unwind，但不得导致集合再次访问已释放 block 或重复析构 payload。
- `VecDeque`/`String`/`BinaryHeap` 复用 `Vec` 的容量与初始化 guard；B-tree、链表、`Box` 和共享指针使用各自 node/control-block guard。

### 13.2 用户析构 panic

容器在调用用户 `Drop` 前，必须先从自身所有权图中移除或标记对应 payload，使 unwind 不会重试该析构。容器 `Drop` 中若一个 payload 析构 panic，不得在 unwind 路径继续调用其它用户析构；未处理 payload 可以逻辑泄漏。其 byte block 可被释放或泄漏，选择何种策略须保证不再访问已释放 payload、无 `double-free`、且不把未初始化结构当成完整值析构。

单项 `pop`、`remove_entry`、`into_inner` 等先将 payload 所有权转交调用方；此后容器不得析构该值。容器的 `clear` 若元素析构 panic，必须保持容器有效；`VecDeque`、`LinkedList` 和 `BinaryHeap` 可保留尚未开始析构的元素供后续使用或 `drop`，`BTreeMap`/`BTreeSet` 在其专用 DFS 清理期间已 detach `root`，未处理 payload 可泄漏。`String` 的 payload 为 `u8`，不调用用户析构。

`Rc`/`Arc` 的 strong count 到零后先将 `T` 标记为不再可升级，再调用 `T::drop`。局部 cleanup guard 必须在正常返回或 unwind 时都恰好减少一次隐式 weak；若没有显式 `Weak`，同一 guard 最终释放 control block。`T` 的析构 panic 不得让任何 `Weak` 重新升级，也不得使 cleanup guard 重复释放。

### 13.3 用户比较、Clone 与格式化 panic

Map、Set、Heap 在结构修改前做完会调用 `Ord` 的搜索或路径计算。`Cow`/`try_clone_in` 在目标初始化期间使用 guard；源保持不变。String v1 不提供会在容器内调用 formatter 的写入 API，因此不产生格式化 panic 的部分写入状态。

以上只要求在 `panic=unwind` 下安全和内部状态有效；不强制回滚已经调用的用户代码副作用。`panic=abort`、进程终止、双重 panic 不承诺继续清理。

## 14. 安全边界与自动 trait

### 14.1 Unsafe 实现

所有新 crate `#![deny(unsafe_op_in_unsafe_fn)]`；不得使用 lint 例外。每个 unsafe block 就地解释 pointer provenance、边界、alignment、初始化状态、唯一所有权边以及适用的 `C1–C11` `allocx-core` invariant。

未初始化槽仅通过 `MaybeUninit<T>` 或等价 raw slot 操作访问；提交逻辑长度前先写入完整值；读取/析构前先撤销对应逻辑 owner。resize ranges 必须用 checked arithmetic 覆盖完整对象表示（包括 padding），源范围和目标范围各自不重叠；不得把 padding 当作已初始化字节读取。helper 的新旧 allocation 必须分离，快速 override 同址时须证明同时映射不会覆盖尚未读取的源字节，否则转用 helper。不从整数地址伪造指针；不通过共享引用写入非 `UnsafeCell` 字段。迭代器的双端游标必须证明不会重复产出同一 slot。

B-tree 固定深度路径与销毁栈须基于可证明的高度上界，检查每次 `push`/`pop`。链表释放前拆除拥有链接。`Rc`/`Arc` 控制块不得在最后 owner 释放后继续读取 allocator、count 或 `T` 字段。所有 raw-pointer 读写都需覆盖 `ZST`、超对齐类型和用户析构 unwind。

### 14.2 Send/Sync 规则

`Vec`、`Box`、`String`、`BTreeMap`/`BTreeSet`、`VecDeque`、`LinkedList`、`BinaryHeap` 和 `Cow` 的 `Send`/`Sync` 语义由其 payload 与 allocator handle 的 auto-trait 能力自然决定；若表示因 raw pointer 导致 auto trait 无法推导，显式 unsafe impl 必须与类型语义等价，不得放宽 bounds。

`Rc`/`Rc::Weak` 强制 `!Send + !Sync`。`Arc`/`Arc::Weak` 只按 §12.4 bounds 跨线程。allocator handle 能被移动而仍释放其活 block 是 `allocx-core` 契约；若 handle 绑定线程，则类型应自然编码 `!Send`/`!Sync`，不可等到 `Drop` 时 panic。

## 15. 验证与性能要求

### 15.1 共通检查

- 每个 package 无默认 feature、单独可编译、可通过 `no_std` bare-metal 链接路径验证，生产依赖闭包无 `alloc`、`std` 和全局 allocator 符号。
- 采用固定缓冲区/`arena`、故障注入 allocator 和至少一种可逐块回收 allocator；验证 exact request、对齐、释放域、移动 owner、默认与 override resize、映射范围检查、资源失败与活块回收。
- 覆盖 `ZST`（含 `Drop`）、超对齐类型、布局/容量溢出、初始 `OOM`、扩容 `OOM`、用户 `Drop`/`Clone`/`Ord` panic、迭代早停、忘记 owner 和析构顺序。
- 使用 `Miri` 检查 unsafe 所有权/迭代路径；在可用目标上验证 `ASan`/`UBSan`；生产 crate 不引用标准集合作为 oracle。
- `panic-api` on/off 和 facade 单 feature/组合 feature 都须覆盖；`Arc` 在有/无指针原子目标上验证条件导出。

### 15.2 按类型验证

| 类型 | 必测性质 |
| --- | --- |
| `Box` | `ZST`/`Drop`、构造错误返还 value+allocator、`into_inner` 恰好一次释放、超对齐 |
| `BTreeMap`/`BTreeSet` | RFC 0000 §16.3 的差分与结构测试、所有 `split`/`rotate`/`merge`/`root-collapse`、排序与范围、失败前后结构一致、用户比较 panic、双端交错和 `Drop` panic |
| `String` | 所有 `Unicode` 边界、非法 `UTF-8` 错误返还、追加/插入/截断失败、`UTF-8` 不变量和格式化错误分类 |
| `VecDeque` | `head`/`tail` 环绕、两段 range 映射、未环绕/环绕/满/空及任意容量、前后端增长、两端交错迭代、索引边界、`ZST` 与 `OOM` 后 pointer/head/request/元素顺序完整性 |
| `LinkedList` | 空/单节点/多节点首尾变化、反向链接一致、逐节点分配/释放、失败返还、双端迭代和 `Drop` panic |
| `BinaryHeap` | 上浮/下沉、重复值、父子序约束、比较 panic 原子性、扩容 `OOM`、`into_sorted_vec` 次序 |
| `Cow` | 借用不分配、首写仅拥有化一次、`String`/`Vec` allocator borrow 生命周期、分配失败不改变借用态、`Clone` panic guard |
| `Rc`/`Arc`/`Weak` | 强弱计数转换、强计数归零后 `upgrade` 失败、`Weak` 延长控制块寿命、`try_unwrap`、计数上界注入、恰好一次 `T`/allocator `Drop` |

`Arc` 需 stress test 多线程 `clone`/`drop`/`downgrade`/`upgrade` 竞争，并以 `loom` 或等效模型验证最后 strong 与 `Weak` upgrade 的竞争。无法在真实平台构造最大 `usize` 计数时，计数算法需以窄计数模型或可注入上限测试。

### 15.3 性能报告

必须与同 allocator 条件下的标准集合分别比较算法成本与 allocator 成本。增长 workloads 分别报告 allocx Release 默认 helper、具备 resize override 的 allocator、std 同能力 allocate/copy/deallocate 和 std native realloc；只将同能力路径用于 1.05 门槛，并报告 range 数、搬移估算和容量序列。至少报告 `BTreeMap`/`BTreeSet` 查找/插入/删除和 node count、`String`/`VecDeque` 增长搬移字节、链表每元素元数据与分配次数、`BinaryHeap` 比较次数、`Rc`/`Arc` `clone`/`drop` 的单线程/多线程开销。报告运行目标，不把测量结果表述成 `ABI` 或跨平台保证。

可重复的 benchmark harness 位于 [`crates/allocx/benches/collections.rs`](../../crates/allocx/benches/collections.rs)，当前单机样本、容量序列与测量限制记录在 [collections benchmark baseline](../benchmarks/collections-baseline.md)。当前保存的全规模日志由 `taskset -c 0 cargo bench -p allocx --bench collections --all-features` 生成，并启用了 B-tree diagnostics；其中 harness 的配对状态仅作诊断记录。正式 1.05 门槛计时不得启用 diagnostics，须使用同能力 allocator 路径。该报告是开发基线，不构成跨平台性能或与标准集合等价的承诺。

B+ layout 的查找数据还须按 workload 报告硬件计数：命中 key 覆盖完整树范围，miss key 分布在树内间隙；Map 的 `contains_key`、`get` 和读取 value 内容分别计时。`cycles`、`instructions`、L1 data-cache load misses、LLC load misses 和 branch misses 不得跨整组 workload 汇总，计数窗口须排除建树成本。PMU 未提供的事件应明确标为 `unsupported`。B-tree 与 B+ 常规 Map/Set/API 和 key/value layout workload 由[统一 tree benchmark runner](../../scripts/bench-tree.py)通过同一入口运行；两者各使用 69 项 standard 和 70 项 layout workload，并分别与 std 比较。完整 full/all 运行逐项使用 paired 95% bootstrap 区间：上界 `≤ 1.05` 为 pass，下界 `> 1.05` 为 fail，其余为 unresolved；只有全部 139 项 pass 才通过性能 gate，aggregate 平均值不得掩盖单项结果。工作集规则和 B-tree 记录见 [B-tree crate 实施方案](../plans/btree-crate.md)，B+ 记录见 [B+ tree crate plan](../plans/bplus-tree-crate.md#5-b-性能运行记录)。small 结果的 gate 固定为 `not-applicable`，full 预检要求 std 与所选 allocx 树每类树的 live requested bytes 均达到目标 LLC 的 4 倍，正式计时关闭 diagnostics 并逐 workload 报告配对区间。

## 16. 实施顺序与验收条件

### 16.1 推荐顺序

1. 通过 `allocx-core` 的 `BlockGuard`、`InitGuard`、`RawBuffer` 契约管理 block 和初始化，并实现 `Box`。
2. 从 RFC 0000 B-tree 详细算法实现 `allocx-btree`，通过结构不变量、故障注入和 `Miri` 后再建立 `BTreeSet` facade。
3. 基于 `Vec` 实现 `String`、`BinaryHeap` 和 `VecDeque`；三者分别验证 `UTF-8`、堆路径提交及环形迁移。
4. 实现 `LinkedList` 的精确节点 owner、双端迭代和析构 guard。
5. 实现 `ToOwnedIn` 与 `Cow`，对 `str` 和 slice 提供支持。
6. 独立实现 `Rc` 和 `Arc`；先通过单线程模型确认 control-block 生命周期，再验证 `Arc` 的原子竞争和目标支持。
7. 汇总 facade feature graph、无堆链接、文档、性能基线和安全审查。

这些步骤是依赖与验证顺序，不代表时间承诺。各 package 只有在对应验收完成后才可标为 implemented；当前完成情况与评审结果记录在 §16.3。

### 16.2 RFC 0003 验收

- [x] 八个计划 package（`btree`、`box`、`string`、`deque`、`binary-heap`、`cow`、`rc`、`arc`）分别实现本 RFC 的全部主类型；`Rc`/`Arc` 均包含同域 `Weak`。
- [x] 所有类型有显式 allocator 所有权，生产路径无默认全局 allocator、`std`/`alloc` 依赖或具体 backend 依赖。
- [x] 每种 fallible 构造/增长/插入在 `Err` 时保留未提交的用户输入值，并维持容器不变量；引用计数不回绕。
- [x] Vec/String 提供 slice/string 解引用；拥有型集合在 `A: Clone` 时可 fallible 同 handle 深拷贝，Vec/String 迭代构造在 reserve 和增长失败时保留 partial 与未消费输入。
- [x] serde 默认关闭；Vec/String 只实现无分配 Serialize 和显式 allocator 的 DeserializeSeed，serde feature 不启用其 `std`/`alloc` features。
- [x] B-tree 符合 RFC 0000 §11 所有节点、插入、删除、遍历、范围和析构要求；失败插入结构不变。
- [x] `Box`、`String`、`VecDeque`、`LinkedList`、`BinaryHeap`、`Cow` 的表示和错误保证通过 §15.2 所列测试。
- [x] `Rc`/`Arc` 的强弱计数、allocator 生命周期、payload 析构和 block `release` 各恰好一次；`Arc` 竞争通过 Loom 模型检查及 stress test。
- [x] `ZST`、超对齐、用户 `Drop`/`Clone`/`Ord` panic、`no-alloc` 链接、`MSRV`、`panic-api` 和无原子目标均有检查记录。
- [x] 所有 unsafe block 有就地安全理由；`Send`/`Sync` bounds、目标 feature、文档和兼容矩阵经独立审查。自动检查与本地验证结果见 §16.3。
- [x] 基准公开每类结构的分配次数、空间开销和代表性操作成本；不声称未经测量的性能等价。

以上复选状态对应当前工作区在 §16.3 记录的结果；所有验收条件和独立审查均已完成，RFC 状态为 Implemented。

### 16.3 验收记录

验收日期：2026-12-01。常规命令使用 `rustc`/`cargo` `1.100.1`，按 §15 和 §16.2 检查工作区实现。正常测试、静态检查、裸机 feature gate、无全局堆链接、严格文档检查和性能基线均通过。独立 unsafe/API 审查完成且未发现阻塞验收的问题。

| 验收范围 | 结果 |
| --- | --- |
| 默认与全 feature workspace 测试 | `cargo test --workspace` 和 `cargo test --workspace --all-features` 均通过；包含 `panic-api` on/off、allocator 故障注入、B-tree 差分/结构检查、Loom 模型与 Arc 并发 stress。 |
| 格式、lint 与 feature 构建 | `cargo fmt --all -- --check`、`cargo clippy --all-targets --all-features --workspace -- -D warnings`、`cargo check --workspace --no-default-features` 通过；facade 单 feature 与组合 feature 检查通过。 |
| `Send`/`Sync` bounds | 新增 facade auto-trait 编译断言；`cargo test -p allocx --all-features` 的 8 项正向 bounds 检查通过，并确认 `Arc`/`Weak` 不要求 allocator `Sync`。 |
| Unsafe 审查 | 独立复核覆盖 M2 集合与 Core raw ownership/分配契约相关 unsafe block/impl；就地 `SAFETY:` 理由均存在且与 provenance、布局、初始化、所有权/释放、unwind 或原子计数条件一致，未发现阻塞问题。 |
| 依赖、无堆链接与编译失败用例 | `sh scripts/check-dependencies.sh`、`sh scripts/check-no-alloc-link.sh`、`sh scripts/check-compile-fail.sh` 均通过；bare-metal 链接示例覆盖 `Box`、`Cow` 与其他集合。 |
| 无指针原子目标 | 使用 nightly `-Z build-std=core` 检查 `thumbv6m-none-eabi` 上的 `allocx-arc` 和 `allocx` facade `arc` feature，均通过。 |
| Miri | `allocx-testkit` 全部 13 项通过；B-tree 全部 20 项通过，更新后的根分裂故障注入用例也单独通过；`Vec`、`Box`、`String`、`VecDeque`、`LinkedList`、`BinaryHeap`、`Cow`、`Rc` 和 `Arc` 用例通过。对预期 panic 测试使用 `-Zmiri-ignore-leaks`；Arc 的 Loom 测试在 Miri 下因 Loom 依赖调用不支持的 `getrlimit` 而跳过，该模型测试在普通 workspace 测试中通过。 |
| Sanitizer | nightly x86_64 的全 workspace AddressSanitizer 测试通过，设置 `ASAN_OPTIONS=detect_leaks=0`；测试覆盖用户析构 panic，按本项目契约可能泄漏尚未处理的 payload，故未将 LeakSanitizer 的预期泄漏作为内存安全失败。当前 Rust nightly 不支持 `-Zsanitizer=undefined`，UBSan 无法在此工具链运行。 |
| 文档与性能 | `RUSTDOCFLAGS='-D missing_docs' cargo doc --workspace --no-deps` 和 benchmark harness 检查通过；严格文档完整性检查已加入 CI。当前保留的 2026-12-04 用户运行包含 168 项配对 workload 和完整 profile，属于 diagnostics 插桩记录，不作为正式 1.05 门槛结论；样本和限制见 [collections benchmark baseline](../benchmarks/collections-baseline.md)。 |
| Cargo Cop | `cargo cop --all-targets --all-features --workspace` 返回码为 0，0 errors、0 diagnostics；输出 `status partial`，因配置抑制 22 条分析器覆盖警告（opaque macro input 与 `cfg(miri)` 判定），不是规则诊断。 |
| 2026-12-05 B+ API 扩展 | 新增 `contains_key`、Entry、fallible bulk build、标准集合 trait、过滤和 Set 代数 API；新增 API 测试、默认/全 feature workspace 测试、Clippy、fmt、no-default-features、missing-docs、依赖/compile-fail/no-alloc-link 检查和定向 Miri 均通过。`cargo cop --all-targets --all-features --workspace` 返回 0，0 errors、0 diagnostics；117 条覆盖警告由配置抑制。本轮未运行性能基准，完整 B+ 性能 gate 仍未完成且 crate 保持 opt-in。 |
| 独立审查 | 复核确认 Core `RawBuffer` 与集合类型 bounds、`Arc` target gating、feature/transitive-dependency 矩阵及公共 rustdoc 一致；unsafe 审查未发现缺失或不可信的就地理由。唯一非阻塞观察是 auto-trait 测试未覆盖每种负向 bound 的 compile-fail 情形，源码限制与独立审查结论一致。 |

## 17. 取舍与已决事项

### 17.1 取舍

- 每个集合 crate 都要重复承担一部分 raw-pointer、错误和版本协调成本，但这保持了依赖轻量、功能可选及集合与 backend 解耦。
- 显式 allocator 和 fallible API 比默认全局堆更繁琐；这让缓冲区预算、arena 生命周期和失败回滚由调用方可见地控制。
- `LinkedList` 仅支持有证明的同域转接；未锚定的句柄仍不可直接零拷贝拼接。
- v1 `VecDeque` 接受任意容量，使内部环绕索引需用不会溢出的映射；不为可能较少的 slack 强制 power-of-two 容量。
- `Arc` 的原子目标与 Send/Sync 边界偏保守：仅接受 pointer-width atomics，并要求 allocator handle 可跨线程移动，但不要求共享访问 allocator。
- `Cow` 的借用 allocator 生命周期比标准 `Cow` 多一个显式约束，但避免要求 allocator `Clone`，也不构造自引用对象。

### 17.2 已决事项与明确延期

本 RFC 范围内的 API 与表示选择已在正文定案，没有阻止 M2 实施的未决事项。上述决策的实施约束如下：

| 主题 | M2 v1 决定 | 后续变更条件 |
| --- | --- | --- |
| String 格式化写入 | 不实现 `fmt::Write`、`try_write_fmt` 或格式化宏 | 单独 RFC 明确错误区分、部分写入和 staging 行为 |
| VecDeque 容量 | 任意容量，不强制 2 的幂 | 只能基于性能/空间基准变更；不得改变错误原子性 |
| LinkedList 跨链表操作 | [RFC 0008](RFC-0008-allocation-domain.md) 已定义并实现同域转接 | 异域逐项重建与失败语义另议 |
| B-tree 批量 API | 两树已有 Entry、可变范围与持有型迭代器 | 有序建树、拆分与合并独立定义，不改变逐项恢复协议 |
| Arc 原子目标 | 仅 `target_has_atomic = "ptr"` | 扩展目标前须验证原子计数、工具链 cfg 和并发模型 |
| 共享指针 Clone | `panic-api` 提供 `Clone`、`downgrade`、`upgrade`；溢出 panic | 不得改变默认 fallible API 或计数不回绕保证 |
| B-tree fanout | v1 固定 `t = 8` | 调整须基于目标基准并由独立 RFC 决定新策略/API |

范围之外的功能延期不构成未决事项：`try_write_fmt`、跨链表拼接、B-tree 批量 API、窄原子目标的 `Arc`、不同 B-tree fanout 均不属于本 RFC 的 v1 承诺。

## 18. 参考

- [RFC 0000: allocx — Composable Memory Allocation Framework](RFC-0000-allocx.md)，尤其 §5、§9、§11、§15 和 §16。
- [RFC 0001: Core — Workspace, Allocation Contracts, Safety, and Testkit](RFC-0001-core.md)。
- [RFC 0002: Bootstrap — Raw、Source、Buffer、Arena、Vec 与 Facade](RFC-0002-bootstrap.md)。
- [Core allocation contracts](../safety/core-allocation-contracts.md)。
- [Unsafe review checklist](../safety/unsafe-review-checklist.md)。
