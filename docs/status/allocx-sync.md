# allocx-sync：保护可替换载荷，或保护不可替换的分配端点

生产包，`no_std`，可直接依赖，默认特性为空，清单未禁止发布，未据此验证发布归档。路径相对 `allocx_sync::`，门面 `allocx::sync` 由 `sync` 开启、`blocking-mutex` 追加阻塞路径。实现条件与原始锁不相同，见[锁契约](../spec/locking.md)。

- **8** 指 8 位原子（也是直接依赖 `allocx-core` 的条件），**ptr** 指指针原子。**P** 表示 `parking-mutex` 引入可选 `allocx-lock` 且满足[原始锁的 K 目标](allocx-lock.md)；下述可用组合均有 8 位原子。不推定自定义 K 且无 8 位原子的目标可用。
- **X** 为 `inspect-ext`。它弱转发 `allocx-lock?/diagnostic-events`，不会自己启用阻塞锁。门面的同名特性也只弱转发到本包。
- **G** = `Mutex`、`FairMutex`，**B** = `AllocMutex`、`FairAllocMutex`。各对第一个使用后进通知，第二个先进授予。**GX**、**BX** 分别为 `ProfiledMutex`、`ProfiledFairMutex` 和 `ProfiledAllocMutex`、`ProfiledFairAllocMutex`。缩写仅为表中行组；每行包括同组两种类型。

## 操作与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `SpinLock / ProfiledSpinLock / AllocMutex / FairAllocMutex: Allocate + Release` | 依各锁门控；A: Send + Release | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：锁只包一次操作；能替换端点的公开 guard 不提供授权。 | present | exported | experimental | GRANT,GRANT-MIRI | LOCK-ENDPOINT | SAFE-SYNC |
| S00 | `SpinLock::new` | 8 | const 私有自旋端点；A: Send 才可转移和共享，无 OS 停驻及公开 guard | present | exported | unspecified | root,spin,spinTest | LOCK-ENDPOINT | SAFE-SYNC |
| SX00 | `ProfiledSpinLock::new`、`spin_diag` | 8+ptr+X | 显式计获取、竞争与自旋提示；不提供无锁载荷视图 | present | exported | experimental | root,spinX,spinTestX,xcheck | LOCK-ENDPOINT,LOCK-MEASURE | SAFE-SYNC |
| G01 | `G::new`、Send/Sync | P | const 通用锁；A: Send 时锁可跨线程移动或共享 | present | exported | unspecified | mutex | LOCK-GUARD | SAFE-SYNC |
| G02 | `G::lock` | P | 阻塞，成功返回两种锁共用的 guard 类型，不中毒 | present | exported | unspecified | mutex,mutexTest | LOCK-GUARD,LOCK-LIFO,LOCK-FIFO | SAFE-SYNC |
| G03 | `G::try_lock` | P | 失败 None，不改载荷，不授予 guard | present | exported | unspecified | mutex,mutexTest | LOCK-GUARD | SAFE-SYNC |
| G04 | `G::get_mut`、`into_inner` | P | 分别要求独占借用或消费锁；不从共享引用取走载荷 | present | exported | unspecified | mutex | LOCK-GUARD | SAFE-SYNC |
| GX01 | `GX::new`、Send/Sync | P+X | 同 G 的转移条件，事件初始为空 | present | exported | experimental | profile | LOCK-GUARD,LOCK-MEASURE | SAFE-SYNC |
| GX02 | `GX::lock` | P+X | 按对应原语阻塞获取，返回同一 MutexGuard 类型 | present | exported | experimental | profile,mutexTestX | LOCK-GUARD,LOCK-MEASURE | SAFE-SYNC |
| GX03 | `GX::try_lock` | P+X | 失败 None，独立累计尝试失败 | present | exported | experimental | profile,mutexTestX | LOCK-GUARD,LOCK-MEASURE | SAFE-SYNC |
| GX04 | `GX::get_mut`、`into_inner` | P+X | 独占访问或取出，不要求从共享路径取锁 | present | exported | experimental | profile | LOCK-GUARD | SAFE-SYNC |
| G05 | `MutexGuard` 的 Deref、DerefMut、Drop | P | 允许替换 A；guard 非 Send，仅 A: Sync 时 Sync；正常析构解锁，忘记不保证进展 | present | exported | unspecified | guard,mutexTest | LOCK-GUARD | SAFE-SYNC |
| B00 | `B::new` | P | const 私有持有对应 G，不借用外部锁；A: Send 时可跨线程 | present | exported | unspecified | adapt,mutex,arm,win,gnu | LOCK-ENDPOINT | SAFE-SYNC |
| BX00 | `BX::new` | P+X | const 私有持有 GX；A: Send 时可跨线程 | present | exported | experimental | adapt,profile | LOCK-ENDPOINT | SAFE-SYNC |
| S1 | `SpinLock::try_allocate` | 8，A: Allocate+Send | 锁内调用；成功交块，失败保留内层错误 | present | exported | unspecified | spin,spinTest,core | LOCK-ENDPOINT,C4 | SAFE-SYNC |
| S2 | `SpinLock::release` | 8，A: Release+Send | unsafe；持有有效块的调用者配对原请求，等锁完成，不返忙 | present | exported | unspecified | spin,spinTest,core | LOCK-ENDPOINT,C5,C6 | SAFE-SYNC |
| S3 | `SpinLock::try_resize` | 8，A: Release+Send | unsafe；完整内层调用一次持锁，失败不变更旧块 | present | exported | unspecified | spin,spinTest,core | LOCK-RESIZE,C8 | SAFE-SYNC |
| S4 | `SpinLock::try_resize_in_place` | 8，A: InPlaceResize+Send | unsafe；锁内转发，不将原地语义降为复制迁移 | present | exported | unspecified | spin,spinTest,core | LOCK-RESIZE,C8 | SAFE-SYNC |
| S5 | `SpinLock::try_trim` | 8，A: Trim+Send | 独占借用直达后端，不另计取锁，保留失败时已完成的进度 | present | exported | unspecified | spin,spinTest,core | LOCK-MAINTAIN,C9 | SAFE-SYNC |
| S6 | `SpinLock::inspect` | 8，A: Inspect+Send | 持锁写受保护子树，缓冲不足可截断；不要求 Release | present | exported | unspecified | spin,spinTest,core | LOCK-MAINTAIN,C10 | SAFE-SYNC |
| SX1 | `ProfiledSpinLock::try_allocate` | 8+ptr+X，A: Allocate+Send | 锁内调用；成功交块，失败保留内层错误 | present | exported | experimental | spinX,spinTestX,core | LOCK-ENDPOINT,C4 | SAFE-SYNC |
| SX2 | `ProfiledSpinLock::release` | 8+ptr+X，A: Release+Send | unsafe；持有有效块的调用者配对原请求，等锁完成，不返忙 | present | exported | experimental | spinX,spinTestX,core | LOCK-ENDPOINT,C5,C6 | SAFE-SYNC |
| SX3 | `ProfiledSpinLock::try_resize` | 8+ptr+X，A: Release+Send | unsafe；完整内层调用一次持锁，失败不变更旧块 | present | exported | experimental | spinX,spinTestX,core | LOCK-RESIZE,C8 | SAFE-SYNC |
| SX4 | `ProfiledSpinLock::try_resize_in_place` | 8+ptr+X，A: InPlaceResize+Send | unsafe；锁内转发，不将原地语义降为复制迁移 | present | exported | experimental | spinX,spinTestX,core | LOCK-RESIZE,C8 | SAFE-SYNC |
| SX5 | `ProfiledSpinLock::try_trim` | 8+ptr+X，A: Trim+Send | 独占借用直达后端，不另计取锁，保留失败时已完成的进度 | present | exported | experimental | spinX,spinTestX,core | LOCK-MAINTAIN,C9 | SAFE-SYNC |
| SX6 | `ProfiledSpinLock::inspect` | 8+ptr+X，A: Inspect+Send | 持锁写受保护子树，缓冲不足可截断；不要求 Release；走不累计业务事件的路径 | present | exported | experimental | spinX,spinTestX,core | LOCK-MAINTAIN,C10 | SAFE-SYNC |
| B1 | `B::try_allocate` | P，A: Allocate+Send | 锁内调用；成功交块，失败保留内层错误 | present | exported | unspecified | adapt,mutexTest,core | LOCK-ENDPOINT,C4 | SAFE-SYNC |
| B2 | `B::release` | P，A: Release+Send | unsafe；持有有效块的调用者配对原请求，等锁完成，不返忙 | present | exported | unspecified | adapt,mutexTest,core | LOCK-ENDPOINT,C5,C6 | SAFE-SYNC |
| B3 | `B::try_resize` | P，A: Release+Send | unsafe；完整内层调用一次持锁，失败不变更旧块 | present | exported | unspecified | adapt,mutexTest,core | LOCK-RESIZE,C8 | SAFE-SYNC |
| B4 | `B::try_resize_in_place` | P，A: InPlaceResize+Send | unsafe；锁内转发，不将原地语义降为复制迁移 | present | exported | unspecified | adapt,mutexTest,core | LOCK-RESIZE,C8 | SAFE-SYNC |
| B5 | `B::try_trim` | P，A: Trim+Send | 独占借用直达后端，不另计取锁，保留失败时已完成的进度 | present | exported | unspecified | adapt,mutexTest,core | LOCK-MAINTAIN,C9 | SAFE-SYNC |
| B6 | `B::inspect` | P，A: Inspect+Send | 持锁写受保护子树，缓冲不足可截断；不要求 Release | present | exported | unspecified | adapt,mutexTest,core | LOCK-MAINTAIN,C10 | SAFE-SYNC |
| BX1 | `BX::try_allocate` | P+X，A: Allocate+Send | 锁内调用；成功交块，失败保留内层错误 | present | exported | experimental | adapt,profile,mutexTestX,core | LOCK-ENDPOINT,C4 | SAFE-SYNC |
| BX2 | `BX::release` | P+X，A: Release+Send | unsafe；持有有效块的调用者配对原请求，等锁完成，不返忙 | present | exported | experimental | adapt,profile,mutexTestX,core | LOCK-ENDPOINT,C5,C6 | SAFE-SYNC |
| BX3 | `BX::try_resize` | P+X，A: Release+Send | unsafe；完整内层调用一次持锁，失败不变更旧块 | present | exported | experimental | adapt,profile,mutexTestX,core | LOCK-RESIZE,C8 | SAFE-SYNC |
| BX4 | `BX::try_resize_in_place` | P+X，A: InPlaceResize+Send | unsafe；锁内转发，不将原地语义降为复制迁移 | present | exported | experimental | adapt,profile,mutexTestX,core | LOCK-RESIZE,C8 | SAFE-SYNC |
| BX5 | `BX::try_trim` | P+X，A: Trim+Send | 独占借用直达后端，不另计取锁，保留失败时已完成的进度 | present | exported | experimental | adapt,profile,mutexTestX,core | LOCK-MAINTAIN,C9 | SAFE-SYNC |
| BX6 | `BX::inspect` | P+X，A: Inspect+Send | 持锁写受保护子树，缓冲不足可截断；不要求 Release；走不累计业务事件的路径 | present | exported | experimental | adapt,profile,mutexTestX,core | LOCK-MAINTAIN,C10 | SAFE-SYNC |
| E01 | `Zeroed::{try_allocate_zeroed,try_allocate_zeroed_goal}` | 以上具备 Allocate 的端点 | Core blanket；申请成功后清零，非全程持锁，不是 T 的有效性证明 | present | exported | unspecified | core | LOCK-ENDPOINT,C7 | SAFE-SYNC |
| E02 | `replace_via_copy` | 以上具备 Release 的端点 | 只允许实现端点时选用；外部客户不可绕过锁端点的 try_resize。已不再是 Release 方法 | present | exported | unspecified | core,adapt,spin,spinX | LOCK-RESIZE,C8 | SAFE-SYNC |
| E03 | `&W`、`&mut W` 的能力转发 | W 已具相应能力 | Allocate、Release、原地调整和 Inspect 经引用转发；Trim 仅经可变引用，不提升权限 | present | exported | unspecified | core,inspect | LOCK-ENDPOINT,LOCK-MAINTAIN | SAFE-SYNC |
| E04 | `GX::view`、`BX::view`、`LockView` 的 From / Inspect | P+X | 也可从两种 Profiled 原始锁的引用构造；仅看事件，不取载荷锁，不要求 A: Inspect | present | exported | experimental | view,profile,mutexTestX | LOCK-MEASURE | SAFE-SYNC |
| E05 | `lock_diag` | P+X | 9 项停车锁指标；两种停车锁都实际记录队列门自旋提示 | present | exported | experimental | view,gatedMetrics | LOCK-MEASURE | SAFE-SYNC |
| E06 | `try_install_fatal_policy`、`AlreadyInstalled`、`FatalPolicy`、`FatalSlot`、`FatalInfo` 和四类标签 | P | 再导出同一注册表；平台差异见原始锁；不作用于自旋 | present | exported | unspecified | root,fatal,gatedLayout | LOCK-FATAL,LOCK-POLICY | SAFE-SYNC |
| N01 | `G` 的 Allocate / Release | P | 通用锁可替换载荷，不再充当分配端点 | removed | not-exported | n/a | mutex,adapt,domain | LOCK-ENDPOINT | n/a |
| N02 | `GX` 的 Allocate / Release | P+X | 按实例计数不能补足端点连续性 | absent | not-exported | n/a | profile | LOCK-ENDPOINT | n/a |
| N03 | 专用阻塞或自旋端点的公开可替换 guard | 各自构造条件 | 内部访问私有，不能经共享别名换掉后端 | absent | not-exported | n/a | adapt,profile,spin,spinX,domain | LOCK-ENDPOINT | n/a |
| N04 | 停车锁及其策略 | 无 parking-mutex | 即使 X 开启也不引入原始锁 | present | not-exported | n/a | root,xcheck | LOCK-RAW | SAFE-SYNC |
| N05 | `allocx_sync` | parking-mutex 且非 K | 整包显式拒绝，不是只禁用部分类型 | present | compile-error | n/a | root,reject | LOCK-RAW | SAFE-SYNC |
| N06 | 自旋类型 | 无 8 且无 parking-mutex | 根能通过检查但不提供自旋类型 | present | not-exported | n/a | root,thumb | LOCK-ENDPOINT | SAFE-SYNC |
| N07 | `ProfiledSpinLock`、`spin_diag` | 8 且（无 ptr 或未开 X） | 只具备普通自旋锁不等于具备诊断入口 | present | not-exported | n/a | root,spinX | LOCK-MEASURE | SAFE-SYNC |
| N08 | `GX`、`BX`、`LockView`、`lock_diag` | P 无 X | 原始锁事件单独打开也不会生成高层类型 | present | not-exported | n/a | root,profile | LOCK-MEASURE | SAFE-SYNC |

`safety=n/a` 表示状态表不代替安全论证。`*mutex.lock() = replacement` 在通用锁上是允许的，所以它并非跨调用保持端点的证据。能做 `Trim` 的 `SpinLock<A>` 也不能把该能力授给 `&SpinLock<A>`。guard 在展开时正常析构的测试不说明遗忘、重入或强制取消后一定解锁；LIFO 现用门控等待栈，维护者须核对 [SAFE-LOCK](../safety/synchronization.md#SAFE-LOCK) 的活期；外层 RAII 不会修复旧表示的跨代来源。下表 arm、win、gnu 只是各目标上的包级编译。domain 先编译正例再核对每个拒绝原因，其中包括通用锁缺失分配能力，以及专用阻塞端点不导出可替换 guard。

## 证据

源码定位以 `344263e` 为准。候选 `0b31a08` 的本包实现未变，以下实跑使用 Rust 1.100.1；四包联合命令按本页列出的用例归类，不把模型当成系统调用验证。交叉编译未链接或原生运行。`compile-fail / pass` 表示观察到预期拒绝，不是该配置可用。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| root | `crates/allocx-sync/src/lib.rs:13-132, crates/allocx-sync/Cargo.toml:13-26` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| spin | `crates/allocx-sync/src/spin.rs:18-137` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| spinX | `crates/allocx-sync/src/spin.rs:139-264` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| mutex | `crates/allocx-sync/src/mutex.rs:118-202` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| guard | `crates/allocx-sync/src/mutex.rs:54-116` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| adapt | `crates/allocx-sync/src/mutex.rs:204-313` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| profile | `crates/allocx-sync/src/mutex.rs:415-509` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| view | `crates/allocx-sync/src/mutex.rs:314-414` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| core | `crates/allocx-core/src/contracts.rs:38-345` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| inspect | `crates/allocx-core/src/inspect.rs:543-554` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| spinTest | `crates/allocx-sync/tests/spin.rs:162-230` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| spinTestX | `crates/allocx-sync/tests/spin.rs:247` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| mutexTest | `crates/allocx-sync/tests/mutex.rs:148-234` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| mutexTestX | `crates/allocx-sync/tests/mutex.rs:273-365` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| fatal | `crates/allocx-sync/tests/fatal_policy.rs:11` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| xcheck | `crates/allocx-sync/src/lib.rs:101` | compile | x86_64-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-sync --features inspect-ext` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| thumb | `crates/allocx-sync/src/lib.rs:13` | compile | thumbv6m-none-eabi | `cargo check -j 3 --locked --offline -p allocx-cache -p allocx-sync -p allocx-lock --target thumbv6m-none-eabi` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| reject | `crates/allocx-sync/src/lib.rs:132` | compile-fail | i686-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-sync --features parking-mutex --target i686-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| arm | `crates/allocx-sync/src/mutex.rs:277` | compile | aarch64-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target aarch64-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| win | `crates/allocx-sync/src/mutex.rs:277` | compile | x86_64-pc-windows-msvc | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target x86_64-pc-windows-msvc` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| gnu | `crates/allocx-sync/src/mutex.rs:277` | compile | x86_64-pc-windows-gnu | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target x86_64-pc-windows-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| domain | `scripts/check-domain-contract.sh:9-44` | compile-fail | x86_64-unknown-linux-gnu | `CARGO_NET_OFFLINE=true sh scripts/check-domain-contract.sh` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| gatedLayout | `crates/allocx-sync/tests/fatal_policy.rs:10-31` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-lock -p allocx-sync --all-features` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |
| gatedMetrics | `crates/allocx-sync/tests/mutex.rs:284-347` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-lock -p allocx-sync --all-features` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |

本页安全列如列出 `SAFE-SYNC`，指[组件论证与缺口](../safety/synchronization.md#SAFE-SYNC)，不是单项安全签收。
