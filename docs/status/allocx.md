# allocx：门面、目标与消费端

[工作区契约](../spec/workspace.md) · [门面清单](../../crates/allocx/Cargo.toml) · [导出与适配器](../../crates/allocx/src/lib.rs)

生产库，`#![no_std]`、`#![forbid(unsafe_code)]`。可以直接依赖门面或单独的组件。
在 `344263e`，工作区采用 resolver 3，包继承 0.3.0、edition 2024、rust-version 1.100.1、
MIT OR Apache-2.0。33 个成员中 32 个为默认成员，`allocx-bench` 不在默认成员内；
`allocx-bench`、`allocx-testkit` 均禁止发布。门面未禁止发布，排除 `/benches/**`；
这里没有验证门面独立打包或 registry 发布。

**最小选择**：默认可经 `allocx::core` 用底层契约。要用单独的 `String` 只选 `string`；
要有门面临时向量选 `arena,vec`。需要线程缓存再选 `thread-cache`，而不是仅选 `tls`。
是否能编译还要检查[目标表](#target-matrix)。下面的 `cfg` 都是门面 feature，
不假设调用者的依赖图还会通过别处启用叶包功能。叶类型的方法、错误、所有权、
自动 trait 与 unsafe 前提由对应包决定；`safety=n/a` 表示没有由此重导出或安全组合
新增的独立 unsafe 入口，不是免除底层约束。

## 根与依赖边界

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| macro-codec | `try_vec!, try_format!, vec!, format!；serde` | 相应叶包；panic 宏另需 panic-api | 门面重导出宏；Serde 仅弱转发到已开启的十七个叶包，包括显式身份快照。 | present | exported | unspecified | ADAPTER | WS-FACADE | SAFE-FACADE |
| GRANT01 | `allocx::core::{AllocGoal,LiveBlock,OwnedBlock} / allocx::vec::{Vec,ReservePolicy,ExactOnly}` | Core 默认；容器需 vec | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：重导出唯一向量与按次授权策略，保留完整现役票与原端点；其他容器分别选择默认授权。 | present | exported | experimental | PREFIX,PREFIX-MIRI | WS-FACADE | SAFE-FACADE |
| base | `allocx::core` | 默认 `default=[]` | 唯一必需的正常依赖是 allocx-core；没有为调用者选堆或来源 | present | exported | unspecified | manifest,lib,build,link | WS-PRODUCTION | SAFE-FACADE |
| collection-capabilities | `allocx::core::{TryMapIn,MapBuildError,TryDefaultIn,TryDefault}` | Core 默认 | 无新增 feature 或根导出；映射、默认值及 SlotMap 恢复由所选叶包的同一个 Core identity 承载。 | present | exported | unspecified | CAPABI,CAPLINK | WS-FACADE,CORE-RECOVERY | SAFE-FACADE |
| dev | `allocx-bench、allocx-testkit` | dev-dependencies | 仅测试或基准，不能从门面取得；路径构建不代表归档可用 | present | not-exported | n/a | manifest,deps | WS-PACKAGE | SAFE-FACADE |
| raw | `allocx::core::{RawBuffer,BlockGuard}` | 默认 | Core 整包别名，原始存储工具可达；不是门面定义的新 owner | present | exported | unspecified | lib,H | WS-FACADE | SAFE-FACADE |
| typed | `allocx::core::typed::{Prefix,Tail,Remainder}` | 默认 | 仅经 Core 到达；不再提供独立的 InitGuard | present | exported | experimental | lib,typed-src | WS-FACADE,CORE-OWNERSHIP | SAFE-FACADE |
| flat | `allocx::{raw,RawBuffer,TryClone}` | 门面根 | 不平铺。TryClone 在 panic-api 下是私有导入，公共 trait 走 core::TryClone | absent | not-exported | n/a | lib,Hn | WS-FACADE | n/a |
| via | `allocx::ViaClone、allocx::core::ViaClone` | 默认；实现 TryClone 需 T: Clone | 同一类型。new 移入、get 借用、into_inner 取回；转换的错误为 Infallible，不捕获用户 panic | present | exported | unspecified | via,H,tests | WS-FACADE | SAFE-FACADE |
| panic-value | `allocx::PanicClone<T>` | 默认 | new 移入、get 借用、into_inner 消耗取回，无隐式复制 | present | exported | unspecified | lib,H,tests | WS-FACADE | SAFE-FACADE |
| panic-clone | `PanicClone<T>: Clone` | panic-api、T: TryClone、T::Error: DescribePanic | 只调用一次 TryClone；复制固定大小的失败原因，销毁恢复值，再报告 panic | present | exported | unspecified | lib,tests | WS-FACADE | SAFE-FACADE |
| no-clone | `PanicClone<T>: Clone` | 未开 panic-api 或缺 TryClone / 错误投影 | 没有该实现；未给所有可失败复制的类型自动添加 Clone | present | not-exported | unspecified | lib | WS-FACADE | SAFE-FACADE |
| default-off | `下表可选模块` | 默认 | 每个根模块独立导入均失败。index、observe、lock 即使被间接选入也没有独立门面模块 | present | not-exported | unspecified | manifest,lib,Hn | WS-FEATURES | SAFE-FACADE |

## 直接组件

下表一行对应一个可选依赖；路径省略 `allocx::`，每行在 H 上单开并导入模块。
除表中说明的强边外，不能把叶包的依赖也当作门面名字。直接选包不改变默认后端或建立实例。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| mod.interop | `interop` | `interop` | 仅重导出 Core-only 的互操作包；不注册全局分配器。 | present | exported | experimental | manifest,lib | WS-FEATURES | SAFE-INTEROP |
| mod.source | `source` | `source` | Extent、ExtentSource；租约不等于客户块 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.vm | `vm` | `vm` | 同时选 source；模块可见不保证有 VmSource | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.numa | `numa` | `numa`、V | 同时选 vm→source；策略可请求不代表放置成功 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.buffer | `buffer` | `buffer` | 同时选 source；BufferSource 提供来源 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.arena | `arena` | `arena` | 同时选 source；临时向量另需 vec | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.buddy | `buddy` | `buddy` | 同时选 source；不默认选择常驻上游 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.slab | `slab` | `slab` | Indexed；单开不选根 source | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.classes | `classes` | `classes` | SizeClasses；配置不解除后端安全条件 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.quota | `quota` | `quota` | Quota 在请求边界计费，不代表系统峰值 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.sync | `sync` | `sync` | SpinLock 另看目标；不默认选阻塞锁 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.tls | `tls` | `tls`、T | LocalKey、StaticBindingKey；与线程缓存条件不同 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.shard | `shard` | `sharded-allocator` | 缺省窗口分片，Windows 是窗口类型，不是 OS 条件 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.route | `route` | `route` | 按布局或失败回退；不建立全局路由 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.stats | `stats` | `stats` | Stats；不隐式改成原子统计 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.cache | `cache` | `cache` | Cache 不需要 TLS | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.vec | `vec` | `vec` | Vec；不自动选 arena | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.string | `string` | `string` | String；内部依赖 Vec 不导出根 vec | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.graph | `graph` | `graph` | 实验性有向/无向多重图；两张世代表和可重用 scratch 均选显式端点，不打开同级 slotmap、vec 或 bitvec。 | present | exported | experimental | manifest,lib | WS-FEATURES | SAFE-GRAPH |
| mod.rangemap | `rangemap` | `rangemap` | 实验性半开区间 Map / Set，内部使用 B+，不会顺带打开门面的 btree。 | present | exported | experimental | manifest,lib | WS-FEATURES | SAFE-RANGEMAP |
| mod.bitvec | `bitvec` | `bitvec` | 稠密位序列，显式 feature；内部 Vec 不使门面 vec 可见 | present | exported | experimental | manifest,lib | WS-FEATURES | SAFE-BITVEC |
| mod.slotmap | `slotmap` | `slotmap` | 表内相对的直接 SlotMap；内部 Vec 不使门面 vec 可见 | present | exported | experimental | manifest,lib | WS-FEATURES | SAFE-SLOTMAP |
| mod.deque | `deque` | `deque` | VecDeque 与 LinkedList；同域操作条件不变 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.binary_heap | `binary_heap` | `binary-heap` | BinaryHeap；内部依赖 Vec 不导出根 vec | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.boxed | `boxed` | `box` | Box；无根 Box 或 r#box 模块 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.btree | `btree` | `btree` | BTreeMap、BTreeSet；BPlus 默认，Classic 显式选择 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.hasher | `hasher / hasher-simd / hasher-os-seed / hasher-ahash` | 显式 hasher | 单独导出 builder 与字节/批量入口；不打开或修改 HashMap | present | exported | experimental | manifest,lib | WS-FEATURES | SAFE-FACADE |
| mod.hash | `hash` | `hash` | HashMap、HashSet；默认 Swiss，不代选种子 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.indexmap | `indexmap / indexmap-simd` | `indexmap` | 有序 Map/Set、借入投影、预备式 Entry 和显式清墓碑；rank 与键分开，SIMD 不隐式打开门面的 hash 模块。 | present | exported | experimental | manifest,lib | WS-FEATURES | SAFE-FACADE |
| mod.regex | regex | feature = "regex" | 选择显式域编译与匹配的叶包，不导出同级 Vec 或分配器 | present | exported | experimental | REGEX | WS-FEATURES | SAFE-REGEX |
| mod.cow | `cow` | `cow` | 不因内部依赖而导出根 vec 或 string | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.rc | `rc` | `rc` | Rc 与 Weak；不要求 ptr 原子 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |
| mod.arc | `arc` | `arc`、ptr 原子 | Arc 与 Weak；依赖与导出均受限 | present | exported | unspecified | manifest,lib,H | WS-FEATURES | SAFE-FACADE |

## 组合与增强

斜线右边是叶包 feature，左边省略 `allocx-`。下列 15 键会主动选包；
不代表门面又导出了 15 个模块。目标字母见下节。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| bootstrap | `bootstrap → buffer, arena, vec` | 含 source | 还满足 scratch 条件；不建立全局运行时 | present | exported | unspecified | manifest,H,I,U | WS-FEATURES | SAFE-FACADE |
| composition | `composition → buddy, slab, classes, quota, route` | 含 source | 不选 sync，不自动构造管线 | present | exported | unspecified | manifest,H,I,U | WS-FEATURES | SAFE-FACADE |
| window | `slab-window → slab, source, slab/window` | 支持 slab 的目标 | 增加 WindowSlab，而不是替换 Slab | present | exported | unspecified | manifest,H,tests | WS-FEATURES | SAFE-FACADE |
| book | `shared-book → quota, quota/shared-book` | Q | 增加 SharedBook，普通 Quota 不变 | present | exported | unspecified | manifest,H,I | WS-FEATURES | SAFE-FACADE |
| qshard | `sharded-quota → quota, quota/sharded` | Q | 增加 ShardedQuota 和 QuotaLane | present | exported | unspecified | manifest,H,I | WS-FEATURES | SAFE-FACADE |
| stats | `atomic-stats → stats, stats/atomic` | Q | 增加 AtomicStats，默认 Stats 不会因此获得跨线程共享能力 | present | exported | unspecified | manifest,H,I | WS-FEATURES | SAFE-FACADE |
| lanes | `quota-stats-lanes → sharded-quota, atomic-stats, stats/quota-lanes` | Q | 组合两层 lane；不合并收费和观测的边界 | present | exported | unspecified | manifest,H,I | WS-FEATURES | SAFE-FACADE |
| mutex | `blocking-mutex → sync, sync/parking-mutex` | M | Mutex 与 FairMutex；无自动降级 | present | exported | unspecified | manifest,H,sync | WS-FEATURES | SAFE-FACADE |
| pools | `sharded-pools → sharded-allocator, slab, shard/pools` | M | FixedPools、SlabPool、BuddyPool；内部 Buddy 不是门面 buddy | present | exported | unspecified | manifest,H,Hn,shard | WS-FEATURES | SAFE-FACADE |
| table | `shard-owner-table → sharded-allocator, shard/owner-table` | M | OwnerTable；同样依赖停车锁 | present | exported | experimental | manifest,H,shard | WS-FEATURES | SAFE-FACADE |
| thread | `thread-cache → cache, cache/thread-local` | C | ThreadCache、CacheConfig；内部 TLS 不导出门面 tls | present | exported | unspecified | manifest,H,Hn,cache | WS-FEATURES | SAFE-FACADE |
| retire | `managed-retire → thread-cache, cache/managed-retire` | C | ReapBudget 与交接入口；仍要显式启用实例策略，无自动后台清理 | present | exported | unspecified | manifest,H,cache | WS-FEATURES | SAFE-FACADE |
| chain | `hash-tpht → hash, hash/tpht-chained` | hash | ChainedMap、ChainedSet、TphtChained；不替换默认 Swiss | present | exported | experimental | manifest,hash,H | WS-FEATURES | SAFE-FACADE |
| simd | `hash-simd → hash, hash/simd` | hash | 现有 feature 转发 runtime-dispatch，仅在成功 Swiss 构造时尝试初始化；首组仍只在 x86_64 + 静态 SSE2、非 Miri 选 Block16 | present | exported | unspecified | manifest,simd,H,I,U | WS-FEATURES | SAFE-FACADE |
| hdiag | `hash-diagnostics → hash, hash/diagnostics` | hash | Diagnostics、Probe；不是 inspect-ext | present | exported | unspecified | manifest,hash,H | WS-FEATURES | SAFE-FACADE |
| chain.cfg | `hash::ChainedConfig` | hash-tpht 且 hash-diagnostics | 单开前者无该导出 | present | exported | experimental | hash,H,Hn | WS-FEATURES | SAFE-FACADE |
| retired | `remote-free` | 作为门面 feature 请求 | 已撤销，Cargo 选项不解析；不是空转发 | removed | compile-error | n/a | manifest | WS-FEATURES | n/a |
| missing | `collections、std、alloc、raw、lock、diagnostics、test-utils` | 作为门面 feature 请求 | 无这些键；叶包的 parking-mutex、thread-local 也不能直接当门面键 | absent | compile-error | n/a | manifest | WS-FEATURES | n/a |

### 弱转发

下表列出采用 `?/` 弱转发的开关，以及**门面直接选入的包**可以收到的增强。
前三列说的是开关，不是新的模块。没有对应依赖时，弱边本身不做事。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| inspect | `inspect-ext` | 强：core；弱：stats、quota、buddy、slab、arena、shard、hash、sync、cache、vm、numa | 同名转发。单开可用 core::diagnostic_metrics!，不会拉入 cache；锁、缓存额外项仍受目标限制 | present | exported | unspecified | manifest,edges,H,Hn | WS-FEATURES | SAFE-FACADE |
| events | `diagnostic-events` | 弱：buddy、slab、arena、hash | 同名转发再启用 core/diagnostic-events。单开门面此键不足以导入 core::EventCount；加 buddy 可导入 | present | exported | experimental | manifest,edges,H,Hn | WS-FEATURES | SAFE-FACADE |
| vm.diag | `vm-diagnostics` | 弱：vm/diagnostics | 单开不选 vm。与 vm 共选且满足 V 才有 PageIndexStats、VmActivity | present | exported | unspecified | manifest,edges,vm,Hn | WS-FEATURES | SAFE-FACADE |
| engine.diag | `engine-diagnostics` | 弱：buddy/diagnostics、slab/diagnostics | 不选引擎，不含 arena | present | exported | unspecified | manifest,edges | WS-FEATURES | SAFE-FACADE |
| serde | `serde` | 弱：vec、string、deque、binary-heap、btree、hash、box、thinvec、bitvec、indexmap、rangemap、cow、rc、arc、slotmap、indextree、graph | 同名转发到已选叶包。借用序列化，反序列化走显式 seed，不选默认分配器 | present | exported | unspecified | ADAPTER | WS-FEATURES | SAFE-FACADE |
| panic | `panic-api` | 弱：vec、string、deque、binary-heap、btree、hash、indexmap、rc、arc、box、cow、thinvec、bitvec、slotmap、indextree、graph、rangemap | 另启用 Core 的 panic-report；仅增强已选择的叶包；Arc 另需 ptr 原子。启用门面 PanicClone；不增加新分配域。 | present | exported | unspecified | manifest,PANGATE,tests | WS-FEATURES | SAFE-FACADE |

实际隔离消费图：`string,panic-api,serde` 只给 String 增强，内部 Vec 不带这两个开关。
`sharded-pools,engine-diagnostics` 下仅 Slab 得到 diagnostics；改用
`sharded-pools,inspect-ext`，Shard 自己再次转发，于是 Buddy、Slab 和 Sync 都得到
inspect-ext。换到应用自身的依赖图后应重新查 `cargo tree`。

<a id="target-matrix"></a>
## 目标矩阵

- H = `x86_64-unknown-linux-gnu`，I = `i686-unknown-linux-gnu`，U = `thumbv6m-none-eabi`。
  `✓` 表示消费端导入通过；`缺` 表示编译到消费者才因缺名字失败；`错` 表示依赖编译失败。
  I、U 仅交叉检查。每行单独启用列出的特性，不能按列纵向合并为一套可用配置。
- V：Linux 或 Android 的 x86_64/aarch64，或 Windows x86_64。
  Q：ptr 原子，且为 Linux x86/x86_64/aarch64、Android aarch64 或 Windows x86_64。
- T：8 位、32 位原子及 Linux、Android 或 Windows。C：还需 ptr 原子，
  且为 Linux x86_64/aarch64、Android aarch64 或 Windows x86_64。
- M：64 位指针、小端、空 target_abi、ptr 与 32 位原子；Linux x86_64/aarch64 GNU 或 musl，
  Android aarch64 空 target_env，或 Windows x86_64 PC GNU/MSVC。

| 开关 | 消费端 `allocx::` 之后的名字 | H | I | U |
| --- | --- | --- | --- | --- |
| vm | vm | ✓ | ✓ | ✓ |
| vm；或 vm,inspect-ext | vm::VmSource | ✓ | 缺 | 缺 |
| vm,inspect-ext | vm::diag::LONGEST | ✓ | ✓ | ✓ |
| numa | numa::NumaVmSource | ✓ | 错 | 错 |
| arc | arc::Arc | ✓ | ✓ | 缺 |
| sync | sync::SpinLock | ✓ | ✓ | 缺 |
| blocking-mutex | sync::Mutex | ✓ | 错 | 错 |
| tls | tls::LocalKey | ✓ | ✓ | 错 |
| cache | cache::Cache | ✓ | ✓ | ✓ |
| thread-cache；或 managed-retire | cache::ThreadCache | ✓ | 错 | 错 |
| shared-book | quota::SharedBook | ✓ | ✓ | 缺 |
| sharded-quota | quota::ShardedQuota | ✓ | ✓ | 缺 |
| atomic-stats | stats::AtomicStats | ✓ | ✓ | 缺 |
| quota-stats-lanes | stats::AtomicStats、quota::QuotaLane | ✓ | ✓ | 缺 |
| sharded-allocator | shard | ✓ | ✓ | ✓ |
| sharded-pools | shard::FixedPools | ✓ | 错 | 错 |
| shard-owner-table | shard::OwnerTable | ✓ | 错 | 错 |
| inspect-ext | core::diagnostics::AtomicEvent | ✓ | ✓ | 缺 |
| bootstrap | scratch::ScratchVec | ✓ | ✓ | ✓ |
| hash-simd | hash::HashSet | ✓ | ✓ | ✓ |
| composition | buddy、classes、route、slab、quota、source | ✓ | ✓ | ✓ |

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| vm.api | `vm::VmSource` | vm + V | 类型可见；不证明实际提交、NUMA 策略支持或物理驻留 | present | exported | unspecified | vm,H | WS-TARGETS | SAFE-FACADE |
| vm.empty | `vm::VmSource` | vm + 非 V；I/U 复核 | 单开 vm 仅有模块，无主 API。消费端 E0432，加 inspect-ext 仍无该类型 | present | not-exported | unspecified | vm,I,U,In,Un | WS-TARGETS | SAFE-FACADE |
| vm.desc | `vm::diag::LONGEST` | vm,inspect-ext | 描述符单独可导入，不表示能租页或读取活动计数 | present | exported | unspecified | vm,H,I,U | WS-TARGETS | SAFE-FACADE |
| numa.error | `numa::NumaVmSource` | numa；I/U | NUMA 先无条件导入受限 VM 类型，叶包 E0432；不是可运行的 Unsupported 或自动降级 | present | compile-error | unspecified | numa,In,Un | WS-TARGETS | SAFE-FACADE |
| arc.none | `arc` | arc；无 ptr 原子 | 依赖和模块均未选入；U 消费端缺名字 | present | not-exported | unspecified | manifest,lib,Un | WS-TARGETS | SAFE-FACADE |
| spin | `sync::SpinLock` | sync + 8 位原子 | H/I 能导入；不由此获得停车锁 | present | exported | unspecified | sync,H,I | WS-TARGETS | SAFE-FACADE |
| spin.none | `sync::SpinLock` | sync；无 8 位原子 | U 只见 sync 模块 | present | not-exported | unspecified | sync,Un | WS-TARGETS | SAFE-FACADE |
| park.error | `sync::Mutex` | blocking-mutex；非 M | 依赖显式拒绝停车锁，不是少一个导出 | present | compile-error | unspecified | sync,In,Un | WS-TARGETS | SAFE-FACADE |
| pool.error | `shard::FixedPools` | sharded-pools；I/U | 传递进入不支持的 parking-mutex，基础 shard 不受此限制 | present | compile-error | unspecified | shard,sync,In,Un | WS-TARGETS | SAFE-FACADE |
| table.error | `shard::OwnerTable` | shard-owner-table；I/U | 同样在锁依赖失败 | present | compile-error | experimental | shard,sync,In,Un | WS-TARGETS | SAFE-FACADE |
| tls.error | `tls::LocalKey` | tls；非 T | TLS 显式拒绝；I 支持独立 TLS，U 不支持 | present | compile-error | unspecified | tls,I,Un | WS-TARGETS | SAFE-FACADE |
| thread.error | `cache::ThreadCache` | thread-cache 或 managed-retire；I/U | 线程缓存的目标检查拒绝，独立 Cache 仍可导入 | present | compile-error | unspecified | cache,I,U,In,Un | WS-TARGETS | SAFE-FACADE |
| book.none | `quota::SharedBook` | shared-book；非 Q | U 叶项隐藏，不是构建失败 | present | not-exported | unspecified | quota,Un | WS-TARGETS | SAFE-FACADE |
| lanes.none | `quota::{ShardedQuota,QuotaLane}` | sharded-quota；非 Q | U 隐藏分片额度相关项 | present | not-exported | unspecified | quota,Un | WS-TARGETS | SAFE-FACADE |
| stats.none | `stats::AtomicStats` | atomic-stats；非 Q | U 隐藏原子统计；组合 quota-stats-lanes 也不能恢复 | present | not-exported | unspecified | stats,Un | WS-TARGETS | SAFE-FACADE |
| atomic | `core::diagnostics::AtomicEvent` | inspect-ext + ptr 原子 | 原子事件可导入，不代表事件采集已打开 | present | exported | unspecified | core,H,I | WS-TARGETS | SAFE-FACADE |
| atomic.none | `core::diagnostics::AtomicEvent` | inspect-ext；无 ptr 原子 | U 缺该类型，不是关闭全部诊断 | present | not-exported | unspecified | core,Un | WS-TARGETS | SAFE-FACADE |

## 临时向量

`arena,vec` 是充分条件，`bootstrap` 不是必要条件。根与 `scratch::` 提供同一
`try_with_vec` 和 `ScratchVec`。回调只借到短时的可变视图，不能取走 Vec、分配器、
帧或把内部切片作为结果返回。返回独立外部引用或弹出的值则可以。业务错误可以是
`Ok(ScopeOutcome::Rewound(Err(...)))`；不是入帧错误。保留 `ScopeOutcome` 类型
也不证明每个分支都能由只持视图的安全调用者触发。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| scratch | `try_with_vec、scratch::try_with_vec` | arena + vec | S: ExtentSource，P: TailPolicy，独占 Arena；入帧失败返回 AllocError，不调回调；成功返回 ScopeOutcome<R> | present | exported | unspecified | lib,H,tests | WS-FACADE | SAFE-FACADE |
| scratch.none | `scratch、ScratchVec、try_with_vec` | 缺 arena 或 vec | 单开其中一项不导出临时适配 | present | not-exported | unspecified | lib,Hn | WS-FACADE | SAFE-FACADE |
| scratch.size | `ScratchVec::{len,is_empty,capacity}` | arena + vec | 只读初始化长度与容量；容量不是初始化证明 | present | exported | unspecified | lib,tests | WS-FACADE | SAFE-FACADE |
| scratch.reserve | `ScratchVec::try_reserve` | arena + vec | 按额外项预留，ReserveError 保留原内容 | present | exported | unspecified | lib,tests | WS-FACADE | SAFE-FACADE |
| scratch.push | `ScratchVec::try_push` | arena + vec | 成功转移元素；失败以 PushError<T> 返还原值 | present | exported | unspecified | lib,tests | WS-FACADE | SAFE-FACADE |
| scratch.panic | `ScratchVec::{reserve,push}` | arena + vec + panic-api | 单次委托；失败不交还输入，作用域、借用边界及正常展开时的回收规则不变。 | present | exported | unspecified | PANGATE,PANSCOPE | WS-FACADE,COLL-ADAPTER | SAFE-FACADE |
| scratch.pop | `ScratchVec::pop` | arena + vec | 空返回 None，否则所有权交给调用方 | present | exported | unspecified | lib,tests | WS-FACADE | SAFE-FACADE |
| scratch.read | `ScratchVec::as_slice` | arena + vec | 只读已初始化前缀，借用不逃逸 | present | exported | unspecified | lib,tests | WS-FACADE | SAFE-FACADE |
| scratch.write | `ScratchVec::as_mut_slice` | arena + vec | 独占借用元素，不能替换 owner | present | exported | unspecified | lib,tests | WS-FACADE | SAFE-FACADE |
| scratch.clear | `ScratchVec::clear` | arena + vec | 清元素而保留容量；不吞析构 panic | present | exported | unspecified | lib,tests | WS-FACADE | SAFE-FACADE |
| integration | `integration_paths:layered` | 开发态 Linux x86_64/aarch64；arena,quota,vec,vm | 单 worker 的组合 resize 和四条拒绝边界，非库 API；预检十行，不代表已计时 | present | exported | unspecified | integration,smoke | WS-BENCH | SAFE-FACADE |

视图持有的 Vec 在作用域检查活块前先析构，包括提前返回和通常的 unwind。
遗忘借用不能遗忘库持有的 owner；这不同于在普通 Scope 中遗忘整个 owner。
不保证每个已弹出的值都被析构，也不保证用户析构不 panic。裸地址离开回调不携带继续访问许可。

集成基准的清单在 `forbidden_features` 中写的是 `diagnostics`，并非门面的实际开关；
[入口](../../crates/allocx/benches/integration_paths.rs#L31-L39)另行拒绝 `vm-diagnostics`、
`diagnostic-events`、`inspect-ext` 和 `panic-api`。不能只靠这条清单推断准入结果。

## 复核方法与证据

源码按 `344263e` 锚定。实测在 `0b31a08`（引入包内 Core 编译输入的候选基础树），
Rust 1.100.1、Linux H；不是对后续合并树的自动背书。下表 source 为仓库相对路径。
`tests` 包含门面 68 个集成用例和 1 个文档用例；同命令另有 3 个辅助包用例。
`link` 检查 [无堆夹具](../../tests/no-alloc-link/Cargo.toml) 的 default、panic-api 和 inspect-ext
三种宿主链接及符号，**夹具默认已经选了多个组件**。它不是执行测试，不覆盖所有配置，
也不能证明任意第三方回调不分配。`deps` 的依赖检查没有把 VM 单独列入首个 normal 循环。

**消费端导入实验**：在仓库外新建仅依赖门面的 edition 2024 库，`allocx` 路径指向
`crates/allocx`、`default-features = false`。每轮写 `#![no_std]` 和
`pub use allocx::<待测路径>;`，切换 `--target`，用 `--features allocx/键1,allocx/键2`
逐键选择；无键则省略。例：

```rust
#![no_std]
pub use allocx::vm::VmSource;
```

```sh
cargo check --offline --lib --target i686-unknown-linux-gnu --features allocx/vm
```

这里预期 **消费者** E0432。将路径换成 `vm::diag::LONGEST` 并追加 `allocx/inspect-ext`
则通过；选 `allocx/numa` 导入 `numa::NumaVmSource` 则在 **依赖** 内失败。
表中 compile-fail 的 pass 表示得到预期拒绝，不表示可用。前述矩阵拆开“或”后每目标
23 例；H 另逐一单开 48 键检查模块或 Core、默认反查 26 个可选模块，并检查别名、
scratch 和转发组合。共 162 次：H 77 正、39 负；I 15 正、8 负；U 7 正、16 负。
`edges` 对每条弱边分别检查单开与再选对应门面组件两种消费图，不凭全开图倒推。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPABI | `scripts/check-fallible-traits.sh` | compile | x86_64-unknown-linux-gnu | `sh scripts/check-compile-fail.sh` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPLINK | `tests/no-alloc-link/src/main.rs` | compile | x86_64-unknown-linux-gnu | `sh scripts/check-no-alloc-link.sh` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| ADAPTER | `crates/allocx/src/lib.rs` | compile | x86_64-unknown-linux-gnu | `bash scripts/check-no-alloc-link.sh` | ebc8f0f6ad5842285b74cad7c56de95494f59c19 | pass |
| PREFIX-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| PREFIX | `crates/allocx/tests/live_block_grant.rs`；`crates/allocx-core/tests/live_slot.rs`；`crates/allocx-vec/tests/ranges.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-core -p allocx-vec -p allocx --all-features --test typed --test live_slot --test live_block_grant --test ranges --test vec` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| manifest | `Cargo.toml:1-112, crates/allocx/Cargo.toml:1-99` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| typed-src | crates/allocx-core/src/lib.rs:40-50 | source-only | 基础 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| lib | `crates/allocx/src/lib.rs:1-230` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| core | `crates/allocx-core/src/lib.rs:15-95` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| via | `crates/allocx-core/src/capabilities.rs:34-62` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| vm | `crates/allocx-vm/src/lib.rs:70-128` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| numa | `crates/allocx-numa/src/lib.rs:19-23` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| sync | `crates/allocx-sync/src/lib.rs:13-132` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| tls | `crates/allocx-tls/src/lib.rs:26-36` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| cache | `crates/allocx-cache/src/lib.rs:8-83` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| quota | `crates/allocx-quota/src/lib.rs:28-58` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| stats | `crates/allocx-stats/src/lib.rs:5-31` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| shard | `crates/allocx-shard/Cargo.toml:13-30` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| hash | `crates/allocx-hash/src/lib.rs:91-115` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| simd | `crates/allocx-hash/src/swiss.rs` | source-only | 按 cfg | `n/a` | 5c31ee1400afcf1628b21586d3ed3fc2c810dc92 | unknown |
| integration | `crates/allocx/Cargo.toml:101-131, crates/allocx/benches/integration_paths.rs:4-75` | source-only | 按 cfg | `n/a` | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| build | `crates/allocx/src/lib.rs:3-6` | compile | H | `cargo check --offline --locked -p allocx --no-default-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| tests | `crates/allocx/tests/arena_tail.rs:428-489, crates/allocx/tests/capabilities.rs:313-345` | native | H | `cargo test --offline --locked -p allocx -p allocx-bench --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| link | `scripts/check-no-alloc-link.sh:44, tests/no-alloc-link/Cargo.toml:7-13` | compile | H | `CARGO_NET_OFFLINE=true sh scripts/check-no-alloc-link.sh` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| deps | `scripts/check-dependencies.sh:4-58` | compile | H、U | `CARGO_NET_OFFLINE=true sh scripts/check-dependencies.sh` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| edges | `crates/allocx/Cargo.toml:49-99` | compile | H | `cargo tree --offline -e normal --prefix none --format '{p} ... {f}' --features <所选键>` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| H | `crates/allocx/src/lib.rs:6-144` | compile | x86_64-unknown-linux-gnu | `cargo check --offline --lib --target x86_64-unknown-linux-gnu [--features <所选键>]` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Hn | `crates/allocx/src/lib.rs:6-144` | compile-fail | x86_64-unknown-linux-gnu | `cargo check --offline --lib --target x86_64-unknown-linux-gnu [--features <所选键>]` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| I | `crates/allocx/src/lib.rs:6-144` | compile | i686-unknown-linux-gnu | `cargo check --offline --lib --target i686-unknown-linux-gnu [--features <所选键>]` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| In | `crates/allocx/src/lib.rs:6-144` | compile-fail | i686-unknown-linux-gnu | `cargo check --offline --lib --target i686-unknown-linux-gnu [--features <所选键>]` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| U | `crates/allocx/src/lib.rs:6-144` | compile | thumbv6m-none-eabi | `cargo check --offline --lib --target thumbv6m-none-eabi [--features <所选键>]` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| Un | `crates/allocx/src/lib.rs:6-144` | compile-fail | thumbv6m-none-eabi | `cargo check --offline --lib --target thumbv6m-none-eabi [--features <所选键>]` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| smoke | `crates/allocx/benches/integration_paths.rs:27-54` | native | H | `python3 scripts/bench.py run -p allocx --bench integration_paths --variant layered --part resize --size smoke --lanes verify --out <new>` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| PANGATE | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PANSCOPE | `crates/allocx/tests/arena_tail.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --features bootstrap,panic-api --test arena_tail scratch_panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| REGEX | crates/allocx/src/lib.rs；crates/allocx/Cargo.toml | source-only | 源码 | n/a | de7a22fb7c4e3a46c828274872473bdb21649308 | unknown |

本页安全列如列出 `SAFE-FACADE`，指[组件论证与缺口](../safety/core.md#SAFE-FACADE)，不是单项安全签收。

## AX-1010 的诊断边界和验证

启用 `panic-api` 后，直接调用 `Vec::push` 等包装器时，诊断包含实际的操作名与原因。调用者不应解析文本；需要原错误或被拒值时，继续使用对应的可恢复 API。`PanicClone` 是有意的源不兼容点，见[迁移和第三方错误投影](../decisions/AX-1010-panic-reports.md)。

- `cargo test --locked -p allocx-core --features panic-report --test panic_report` 用固定长度 sink 检查完整报告、缓冲区不足、源错误中的首末原因和中间类别。x86_64/i686 下报告占 72/56 字节，原因占 56/48 字节；这些数字不是 ABI 承诺。
- `sh scripts/check-fallible-traits.sh` 检查 62 个入口的 feature 有/无、18 组消费者选择、已映射/未映射错误以及真正的 abort 子进程。既有 Drop 先 panic 时仅观察到用户错误；正常拒绝则包含库原因和直接调用位置。
- `sh scripts/check-no-alloc-link.sh` 在无全局分配器的可执行文件中保留真实拒绝和固定缓冲格式化路径；其余三种模式不链接报告实现。它不保证用户错误投影、析构函数、panic hook 或宿主的 panic 实现不分配。

同机固定基线 `daf8089` 的一次成功路径保护：Rust 1.100.1，x86_64 Linux、release、ThinLTO、单 codegen unit。外部调用者对预留好的 `Vec<u8, &dyn Release>` 连续 push 4096 次；CPU14，五个种子各十二对，随机交叉，20 ms 预热、每臂至少 60 ms。候选/基线中位数 1.00001，按种子和配对重抽样的 95% 区间 [0.99984, 1.00016]；同版 A/A [0.99970, 1.00027]、B/B [0.99950, 1.00005]。未触发扩容的分支指令相同。代价主要在拒绝侧：包含该调用者的整个探针二进制 .text 265862 → 268614 B、.rodata 26141 → 26845 B，增加了原因/类别格式化代码及静态文本。该数据只保护这一种已预留的调用形态，不代表所有容器等速或所有程序体积增量相同。
