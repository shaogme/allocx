# allocx-lock：原始阻塞锁

生产包，`no_std`，可直接依赖，受支持目标依赖 allocx-sys 的 parking/process 原语，默认特性为空，清单未禁止发布，不代表已发布或归档已验证。路径均相对 `allocx_lock::`。[调用与交接契约](../spec/locking.md)适用于普通和按实例计数的原语。

**K**：小端、64 位指针、空 `target_abi`、`ptr` 和 32 位原子，同时满足以下一种：Linux x86_64 / aarch64（GNU 或 musl）、Android aarch64（空 env）、Windows PC x86_64（MSVC 或 GNU，运行要求 Windows 8 / Server 2012 起）。**D** 为 `diagnostic-events`，**I** 为 `bench-instrumentation`，互不蕴含。`P` 指 `ProfiledRawMutex` 与 `ProfiledFifoRawMutex`，并非新的类型别名。

## 操作与配置

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| L01 | `RawMutex::{new,default}` | K | const new 或 Default，空闲、无载荷 | present | exported | unspecified | root,lifo,gatedSrc | LOCK-RAW | SAFE-LOCK |
| L02 | `RawMutex::lock` | K | unsafe；获取后须配对释放，竞争时可多次入栈，完成通知后重新抢锁 | present | exported | unspecified | lifo,lwait,mstack,gatedSrc,gatedNative,gatedIds,gatedLoom,gatedMiri | LOCK-LIFO,LOCK-WAITER | SAFE-LOCK |
| L03 | `RawMutex::try_lock` | K | unsafe；已占用、队列门忙或一次 CAS 失败即 false，不入队、不授予访问 | present | exported | unspecified | lifo,gatedSrc,gatedNative | LOCK-RAW,LOCK-LIFO | SAFE-LOCK |
| L04 | `RawMutex::unlock` | K | unsafe；仅持有者一次。移出栈顶、开放竞争，再通知；最后一次访问后不再读节点 | present | exported | unspecified | lifo,lwait,os,gatedSrc,gatedNative,gatedMiri,gatedMusl,gatedArm,gatedWine | LOCK-LIFO,LOCK-WAITER | SAFE-LOCK |
| L05 | `FifoRawMutex::{new,default}` | K | const new 或 Default，初始队列为空 | present | exported | unspecified | root,fifo | LOCK-RAW | SAFE-LOCK |
| L06 | `FifoRawMutex::lock` | K | unsafe；竞争者按链接发布顺序获授，未入队无顺序保证 | present | exported | unspecified | fifo,lwait,mfifo,nfifo | LOCK-FIFO,LOCK-WAITER | SAFE-LOCK |
| L07 | `FifoRawMutex::try_lock` | K | unsafe；仅空闲且队列门未持有时一次 CAS 可成功，不能越过交接 | present | exported | unspecified | fifo,mfifo | LOCK-FIFO | SAFE-LOCK |
| L08 | `FifoRawMutex::unlock` | K | unsafe；持有者配对一次。空队开放，否则保留锁位直接授予队首，门内核对首尾 | present | exported | unspecified | fifo,lwait,mfifo | LOCK-FIFO,LOCK-WAITER,LOCK-FATAL | SAFE-LOCK |
| L09 | `try_install_fatal_policy`、`AlreadyInstalled` | K | 静态引用；当前链接实例一次成功，不等待、不重置，重复安装返回 Err | present | exported | unspecified | root,policy,policytest | LOCK-POLICY | SAFE-LOCK |
| L10 | `FatalPolicy::{Abort,RecordThenAbort}`、Default | K | 默认 Abort；后者至多尝试一次留证，均终止整个进程，不会恢复等待 | present | exported | unspecified | policy,os,backend,fault | LOCK-FATAL,LOCK-POLICY | SAFE-LOCK |
| L11 | `FatalPolicy::ExitGroup` | K，Linux 或 Android | `NonZeroU8` 自定状态，可选静态槽；不走 SIGABRT | present | exported | unspecified | policy,arm | LOCK-FATAL | SAFE-LOCK |
| L12 | `FatalPolicy::ExitGroup` | K，Windows | 此变体不可用，原生 fast fail 不接受 POSIX 状态 | present | not-exported | n/a | policy,windows,mingw | LOCK-FATAL | SAFE-LOCK |
| L13 | `FatalSlot::{new,default,load}` | K | 只读到已发布完整记录的副本；无公开写入、等待或重置。None 不证明未故障 | present | exported | unspecified | slot,policytest | LOCK-POLICY | SAFE-LOCK |
| L14 | `FatalInfo`、`FatalLock`、`FatalPlatform`、`FatalOperation`、`FatalResult` | K | 平台、版本、操作、锁与原始结果，不含客户数据或指针；标签非穷举，不是稳定 ABI | present | exported | unspecified | info,slot | LOCK-FATAL,LOCK-POLICY | SAFE-LOCK |
| L15 | `P::{new,default,unmetered}` | K+D | 独立实例；unmetered 只借出同一原语，不另建锁 | present | exported | experimental | prof,ptest | LOCK-RAW,LOCK-MEASURE | SAFE-LOCK |
| L16 | `P::lock` | K+D | unsafe；分别重用后进通知、先进授予协议；两者都有队列门自旋提示 | present | exported | experimental | prof,ptest | LOCK-LIFO,LOCK-FIFO,LOCK-MEASURE | SAFE-LOCK |
| L17 | `P::try_lock` | K+D | unsafe；仅成功才解锁；尝试与尝试失败独立计数 | present | exported | experimental | prof,ptest | LOCK-RAW,LOCK-MEASURE | SAFE-LOCK |
| L18 | `P::unlock` | K+D | unsafe；原持有者释放，只合并已取得的事件，不能重读已结束的等待者 | present | exported | experimental | prof,lwait | LOCK-WAITER,LOCK-MEASURE | SAFE-LOCK |
| L19 | `P::snapshot`、`LockSnapshot`、`LockCount` | K+D | 每字段独立读取；Exact 含 MAX，LowerBound 表示漏增，Saturated 表示已溢出 | present | exported | experimental | counts,mcounts,ptest | LOCK-MEASURE | SAFE-LOCK |
| L20 | 两种普通原语的 `benchmark_counters`、`BenchmarkCounters` | K+I | 链接实例共享的等待、唤醒、队深及峰值，无单锁隔离 | present | exported | unspecified | global,lifo,fifo | LOCK-MEASURE | SAFE-LOCK |
| L21 | 两种普通原语的 `reset_benchmark_counters` | K+I | 逐字段清零，不是事务，需调用者安排静止窗口 | present | exported | unspecified | global | LOCK-MEASURE | SAFE-LOCK |
| L22 | 原语、策略和计数导出 | 非 K | crate 根被 cfg 移除，构建空根不等于能导入锁 | present | not-exported | n/a | root,thumb | LOCK-RAW | SAFE-LOCK |
| L23 | 取消、超时放弃、死亡接管 | K | 没有撤销排队和接管协议，不能强拆节点 | absent | not-exported | n/a | lifo,fifo,lwait | LOCK-WAITER | n/a |
| L24 | `P` 与快照 | K 无 D | 不因基准计数而出现 | present | not-exported | n/a | root | LOCK-MEASURE | SAFE-LOCK |
| L25 | `BenchmarkCounters` 与两种关联操作 | K 无 I | 不因实例事件而出现 | present | not-exported | n/a | root,global | LOCK-MEASURE | SAFE-LOCK |

## 怎样解释等待与失败

事件 0 尚未准备，1 可等待，2 表示通知方仍可访问，3 才是通知方以 Release 发布的末次访问。等待方须以 Acquire 见 3。通知方交换到 2 时，旧值 0 跳过唤醒，旧值 1 调用一次唤醒。Linux / Android 私有 futex 等待只有 0、−EINTR、−EAGAIN 回到复查，唤醒仅 0 或 1 正常；不可恢复时默认 `exit_group(70)`。Windows `WaitOnAddress` 非零才可重查，FALSE 立即取最后错误，错误值为零也不表示成功。`WakeByAddressSingle` 无返回值，不能靠上次错误判断失败。见 [后端](../../crates/allocx-lock/src/raw_mutex_backend.rs) 及下表平台证据。

当前 LIFO 候选用两字，整数 CAS 不携带栈指针；指针、门、通知和所有权的
论证见 [SAFE-LOCK](../safety/synchronization.md#SAFE-LOCK)。与旧版一字布局不同，门忙
可立即导致尝试失败，但摘顶后仍开放插队，FIFO 队列的授予方式未变。
历史来源边界及候选签收责任见[未决](../governance/open-issues.md)；模型不等于来源证明。
下表旧 arm、windows、mingw 是包编译，不含目标系统实际退出，Windows 返回值替身也不是原生。
`safety=n/a` 表示本表不独立签收证明。

Android 的真实终止检查由[宿主驱动](../../scripts/runners/android.md)为三个新进程分别验证
70/70/91；Linux、Windows 原生保留自启动用例。宿主超时、断连、缺失客体回执或清理失败
不是语义通过；交叉编译和 Linux 上的模拟 ADB 故障注入也不能代替设备执行。

## 证据

旧证据的源码定位以 `344263e` 为准；gated 系列以各行的提交为准。候选 `0b31a08` 的本包实现未变，以下实跑使用 Rust 1.100.1；四包联合命令按本页列出的用例归类，不把模型当成系统调用验证。交叉编译未链接或原生运行。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| root | `crates/allocx-lock/src/lib.rs:14-85` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| lifo | `crates/allocx-lock/src/raw_mutex.rs:77-295` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| fifo | `crates/allocx-lock/src/fifo_raw_mutex.rs:81-311` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| lwait | `crates/allocx-lock/src/parking.rs:148-200` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| os | `crates/allocx-lock/src/parking.rs:72-112` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| backend | `crates/allocx-lock/src/raw_mutex_backend.rs:243-431` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| policy | `crates/allocx-lock/src/fatal.rs:251-376` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| slot | `crates/allocx-lock/src/fatal.rs:181-249` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| info | `crates/allocx-lock/src/fatal.rs:20-145` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| prof | `crates/allocx-lock/src/raw_mutex.rs:300-369, crates/allocx-lock/src/fifo_raw_mutex.rs:318-387` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| counts | `crates/allocx-lock/src/profile.rs:12-169` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| global | `crates/allocx-lock/src/raw_mutex_backend.rs:115-165` | source-only | 按本表配置 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| mstack | `crates/allocx-lock/src/raw_mutex.rs:410-486` | model | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| mfifo | `crates/allocx-lock/src/fifo_raw_mutex.rs:434-560` | model | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| nfifo | `crates/allocx-lock/src/fifo_raw_mutex.rs:858` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| fault | `crates/allocx-lock/src/parking.rs:504` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| policytest | `crates/allocx-lock/src/fatal.rs:380-450` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| ptest | `crates/allocx-lock/src/lib.rs:90` | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| mcounts | `crates/allocx-lock/src/profile.rs:175` | model | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| thumb | `crates/allocx-lock/src/lib.rs:14` | compile | thumbv6m-none-eabi | `cargo check -j 3 --locked --offline -p allocx-cache -p allocx-sync -p allocx-lock --target thumbv6m-none-eabi` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| arm | `crates/allocx-lock/src/raw_mutex_backend.rs:305` | compile | aarch64-unknown-linux-gnu | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target aarch64-unknown-linux-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| windows | `crates/allocx-lock/src/raw_mutex_backend.rs:404` | compile | x86_64-pc-windows-msvc | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target x86_64-pc-windows-msvc` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| mingw | `crates/allocx-lock/src/raw_mutex_backend.rs:404` | compile | x86_64-pc-windows-gnu | `cargo check -j 3 --locked --offline -p allocx-lock -p allocx-sync -p allocx-tls -p allocx-cache --all-features --target x86_64-pc-windows-gnu` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| gatedSrc | `crates/allocx-lock/src/raw_mutex.rs:53-271` | source-only | 按本表配置 | n/a | d9cdaedb12e726345642594993c62d2d708f92e5 | unknown |
| gatedNative | `crates/allocx-lock/src/raw_mutex.rs:426-536` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-lock -p allocx-sync --all-features` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |
| gatedIds | `crates/allocx-lock/src/raw_mutex/model.rs:213-249` | model | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-lock --all-features --lib explores_gated_queue_slot_generations` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |
| gatedLoom | `crates/allocx-lock/src/raw_mutex.rs:710-763` | model | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-lock --all-features --lib loom_gated_lifo_two_waiters_see_payload_updates` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |
| gatedMiri | `crates/allocx-lock/src/raw_mutex.rs:426-518` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-lock --all-features --lib gated_lifo_ -- --skip loom` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |
| gatedMusl | `crates/allocx-lock/src/raw_mutex.rs` | native | x86_64-unknown-linux-musl | `cargo test --locked -p allocx-lock --all-features --target x86_64-unknown-linux-musl --lib raw_mutex::tests::raw_mutex_serializes_contending_threads_and_try_lock` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |
| gatedArm | `crates/allocx-lock/src/raw_mutex.rs:426-536` | emulated | aarch64-unknown-linux-gnu | `QEMU: cargo test --locked -p allocx-lock --all-features --target aarch64-unknown-linux-gnu --lib -- --skip loom --skip parking::fatal_terminates_entire_process` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |
| gatedWine | `crates/allocx-lock/src/raw_mutex.rs:426-536` | emulated | x86_64-pc-windows-gnu | `Wine: cargo test --locked -p allocx-lock --all-features --target x86_64-pc-windows-gnu --lib -- --skip loom --skip parking::fatal_terminates_entire_process` | d9cdaedb12e726345642594993c62d2d708f92e5 | pass |

本页安全列如列出 `SAFE-LOCK`，指[组件论证与缺口](../safety/synchronization.md#SAFE-LOCK)，不是单项安全签收。
