# AX-1005：多出的字节要有授权，归还仍认精确请求

**Proposed，候选实现，不是批准记录。** 本案沿用 [AX-1004](AX-1004-typed-prefix.md)
的连续活前缀模型。两个提案都涉及 CORE-OWNERSHIP，均指向当前已生效的头。
如先采用 AX-1004，须先对本案重新指定上游版本并按新正文复核，不能把两次替换盲目叠加。
拟议变更见[登记表](../governance/registry.toml)，当前实现的安全义务同时见 [Core 包内 C1–C11](../../crates/allocx-core/src/invariants.md)。
变更范围包含通用发放与归还。这里记录候选实现的差异，不覆盖已经批准的规范。

## 为什么要换协议

Buddy 的 3,072 B 请求可以独占 4,096 B。已有的同阶原地改容能把请求逐次
提高到 4,080 B，但依旧要先经过改容、预算和选路。显式授权让 128 个 24 B
值在初次申请后就能连续写到 170 个，无须改动请求。再扩到 171 个时必须复制
4,080 B，且仍然按 3,072 B 归还旧块。这不能用普通 resize 的旧请求边界表达。

拒绝三种捷径：按地址查询不能证明唯一 owner 或授权范围；把实际容量当成
归还布局会改变账目和路由；把余量自动给所有 Release 实现会误借私有头、
临近槽或仍会被回收的页。这里不采用“任一适配布局均可释放”的契约。

## 提议的增量规则

1. **发放。** `Allocate` 在自有域签发唯一的 `LiveBlock(p,R,g)`。
   精确请求 R 的字节数 r 非零，`r ≤ g ≤ ceiling ≤ isize::MAX`。
   整段可独占访问、未必初始化。指针直接来自有效来源；观测到的地址和内部碎片
   不授予权限。`R.exact()` 是普通入口；`R.with_ceiling(c)` 才允许余量，端点始终可只给 r。
   `Allocate` 不等于可以归还；`Release` 消耗完整记录，不以 g=r 切换协议。
2. **替换。** 在修改前核对每个源区间位于旧 g，目标位于新 r，空段起点也检查；
   每侧各自不相交。旧、新地址相同时也替换整份授权，失效旧视图；失败或允许的
   前置展开保留完整旧记录、数据与收费。不可逆提交后无新拒绝点。移动时按未初始化
   字节复制表示，只有一个 owner 持有值。返回消耗记录、无分配、不展开。
3. **引擎。** Buddy 只授权所取阶的整块（计入最小阶与对齐），Slab 只到
   slot_size，不含步长填充。两者能从完整来源重新派生、满足新对齐和几何、
   所有非空映射原地不动才直接续签；否则先取得替代。Slab 诊断仍按 r 更新。
4. **额度。** Q 限精确请求与活块数。Quota 默认把授权裁至 r；显式设置 E
   后所有入口共同占用 E，普通块按 r，授权块按 g。每次先保留 Q 的正差、
   块数和裁后上界的正差；裁后上界为 `min(ceiling, g_old + E 可用余额)`。
   成功以实际长度结清，多留部分退回，失败仅撤本次的待决量。
   Overlap 仍收新旧共存的请求 O 和完整替代请求 S，不是 E 或 RSS。
   Quota 在外时只看客户净差，在内时可能限制两份并存授权。
5. **组合。** 依 R 选类、选侧；只在不可变表项或侧相同时直传改容。分片
   home 只在新申请时求值。普通固定窗裁至 r；受控池的 GrantWindows 检查完整
   区间。动态表一律登记实际的非零 g，同址判重，按全桶尺寸
   收元数据。登记失败在解锁后撤候选，疑似重复隔离不再释放。先摘原记录，
   再在实际片归还；不得查当前线程。分片改容必须允许新旧同时登记。
   锁只包住一次完整操作。域证明不替代协议、来源和活性证明。
6. **观测。** Stats 与 AtomicStats 的既有 live / peak 按精确请求；另看
   `access_snapshot` 的可访问总量、余量和峰值。单线程默认 `Stats::new`
   透明转发授权上限但不存访问统计；需要访问快照改用 `Stats::with_access_tracking`
   构造 `Stats<A, 1>`。关闭峰值或饱和不冒充零。
   同一根的 lane 用同一次成功快照，跨层不要相加。诊断不能决定准入。
7. **序列。** 一种 `Vec<T,A>` 持有 `Prefix<T,A>`，后者在一个 RawBuffer 中保有唯一的当前票。len 才界定活值。请求元素数 r/s 用于几何增长，完整可写元素数为 floor(g/s)；ZST 的请求字节、授权字节和请求容量都是 0，可用逻辑容量为 usize::MAX。
   初始已知容量、借入复制及克隆默认为 Minimum + AllowExcess，流式预留/插入为 Doubling + AllowExcess。即使旧块容纳了 170 个 24 B 元素，上次只请求 128 个，下一次几何目标是 256，不是 340；移动时复制全部 4,080 B。
   GrantPolicy 可选 Exact、AllowExcess 或 Bounded。先检 len + additional，再检现有授权够不够；足够时连过低的本次 ceiling 也不使旧票降权。如需增长，先选几何大小，再按字节限额预检，限额小于所选请求则报 GrantCeilingTooSmall，不重试也不产生端点调用。ExactOnly 封住整个端点链的新签发与续签；归还原样透传。
8. **缩容与转接。** `try_shrink_request` 从不增 r；可减时以旧 g 作上限。`try_shrink_exact` 收紧至 len·s：r 如果不足，必须允许其增大或拒绝并保留旧票；虽无完整空槽，碎尾也可触发收窄。两者在无活值时退非空块。消费前缀、迭代器、UTF-8 转换和堆接管同一 owner；与其他域交换的是值，不是票。`try_exchange_range` 只让增长侧预留，随后无拒绝点。克隆按源 len 为目标从零规划；可失败的逐项复制由 `try_clone_by_in` 报原预留错误或失败下标。

## 迁移和取舍

| 旧调用 / 假设 | 候选实现 |
| --- | --- |
| `try_allocate(R)`、独立的带上限分配 | `try_allocate(R.exact())` 或 `try_allocate(R.with_ceiling(c)?)`，成功只返回一份不可复制的记录 |
| `release(p, R)`、独立的授权归还 | 同域 `release(current)`；不能仅改归还行，必须从申请点保存记录 |
| `try_resize(p, old, new, map)` | `try_resize(&mut current, new.exact(), map)`；只回传成败。原位续签也要重新取得指针 |
| 直接点名默认替换方法 | 业务方只调用 `try_resize`；仅实现端点时可在守住本层预算与路由后用 `replace_via_copy`，不能跳过外层策略 |
| 字节 owner / 借用守卫 | `OwnedBlock<A>` 与 `BlockGuard<'a,A>` 共用生命周期，`into_raw_parts()` 同时交还完整句柄和票 |
| `GrantedVec`、`try_with_capacity_limit_in` | `Vec::try_with_capacity_with_policy_in(n,a,ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes }))`；不保存策略 |
| `Vec` 默认整段生命周期 exact | `Vec::new_in(ExactOnly::new(a))`；仅本次新票精确用 `try_reserve_with(n,ReservePolicy::EXACT)`，不会收窄已足够的旧票 |
| `capacity/request/granted_len` | `usable_capacity/allocation_request/granted_bytes`；另有 `requested_capacity/requested_bytes/spare_capacity` |
| `try_shrink_to_fit`、`try_splice` | 按意图选 `try_shrink_request/try_shrink_exact`；即时交换用 `try_exchange_range` |
| `try_clone_granted_in`、`try_clone_with_in` | `try_clone_in` 默认接受目标的显式授权；策略克隆 `try_clone_with_policy_in`，回调克隆 `try_clone_by_in` |
| 一个指针等于一块存储 | `try_into_exact` 对 g>r 返还原票；仅在 g=r 时消去冗余长度。固定布局还可把 `ExactBase` 与不可变布局见证分存，复原要证明唯一所有权、来源和精确布局 |

实现者用 `LiveBlock::issue` 或在 `LiveSlot` 中发布同一记录，只签发自己可证明
完整独占的字节；借来的用户切片、地址重查或估算的后端容量均不够。
端点入口 `Allocate::try_allocate_zeroed` 接受 goal：`R.exact()` 只要精确块，显式上限仍只保证实际 g 全零。零比特不保证类型有效。
带头和缓存仅在初始化时已确定的双向布局映射中转换唯一的精确票。线程缓存的客户票退休后，
上游紧凑凭据在固定槽、原 class 和原域之间移动；固定布局链表、树边、引用计数控制块使用同一编码，不增加每边头。
所有同一 Cargo 图内直接操作 Core 记录的包须一起升级；不是向后兼容的补丁。


先让所有旧活块由原端点按旧协议退役；也可构造新 owner 后逐值转移，不能就地
重解释旧记录。已移除旧类型级模式，显式命名旧类型、指定旧交换泛型参数、
依赖旧类型名、手算动态桶尺寸或模式匹配具体池类型的调用方须复核。
普通 Vec 没有额外授权字段，但不保证 ABI；Quota 默认不存 E，显式选择 `Quota<A, 1>` 才增加独立账页，
AtomicStats 在精确峰值模式直接复用两个峰值记录内的 live 字。多出的容量不承诺实际内存降低。

Fallback、缓存、分片配额、Arena/Scope 均签发精确记录。Source/VM 的 extent 契约保持独立，
可替换锁仍无法提供稳定端点。
String、Heap 与 Deque 默认继续精确签发，显式带策略的入口及消费转换可保留授权。Cow 切片物化沿用 Vec，字符串物化沿用 String，借入态不申请。Box、共享头、树、哈希主布局继续精确，均从申请点保票。
Box 采用单值 `typed::OwnedValue`，以 T 的静态布局为见证，仅存持有端点和一个精确基址令牌，ZST 不占真实块。

## 在同一个槽签发和归还

跨 `dyn Release` 边界时，按值返回大票之后又按值归还，调用方可能必须把
成功载荷复制到另一处。现在可用 `LiveSlot` 保存同一代的唯一票，不改 r、g
或端点身份，也不向裸指针增加归还权限。

- 空槽没有可见请求或长度。新请求与可选上限分开传；`None` 意为精确，不是
  不限。支持直发的端点先暂存 r 与 g，完成可能拒绝的工作后只发布带来源的
  指针。拒绝或提交前展开仍为空；暂存不免除后端清理任何尚未移交的资源。
- `slot.try_allocate_with(endpoint, goal)` 在调用端点前检查空态。原始
  `Allocate::try_allocate_into` 要求调用者证明独占空槽和合法上限；
  `Release::release_from` 要求唯一活槽、原发行域和原精确请求。
  归还清掉本代指针后按原请求释放，且不得分配或展开。若槽在两次操作间移动，
  移动的是同一份票，不把槽地址变成分配域身份。
- `as_record_mut` 独占借用已发布的记录，可用同一改容契约续签；成功后重新
  借用，失败不影响旧票。`OwnedBlock`（包括 `BlockGuard`）负责自动归还；
  原始槽和原始值票一样，直接丢弃不会替端点释放资源。
- Buddy、Slab、Arena 和 Scope 直发并原槽退还；托管基准的 HostSystem 也走
  此入口且只给精确大小。引用、DomainRef、Quota、Stats、ByLayout 和分配器锁
  可转发同一槽，仍执行各自的预算、诊断或选路。未实现原槽方法的端点使用
  默认值式适配，例如 ThreadCache、分片、Overlap 及带所有者头的 Fallback。
  这些端点仍满足同一所有权规则，但不承诺不搬票；已有值式入口可保留。


安全审查始于 [Core](../safety/core.md#SAFE-CORE)、[引擎](../safety/engines.md#SAFE-BUDDY)、
[预算](../safety/accounting.md#SAFE-QUOTA)、[路由](../safety/routes.md#SAFE-SHARD)、
[同步](../safety/synchronization.md#SAFE-SYNC) 与 [Vec](../safety/sequence.md#SAFE-VEC)。
[回归入口](../../crates/allocx/tests/live_block_grant.rs) 和
[基准说明](../../crates/allocx/benches/README.md) 分别回答“能否正确使用”和“哪些轨迹有益”。

## 序列追加：默认请求与显式授权

String、VecDeque 与 BinaryHeap 的普通流式增长采用 `ReservePolicy::GROW_EXACT`（Doubling + Exact），普通容量构造采用 `EXACT`（Minimum + Exact）。这不改变 Vec 的 `GROW` 默认。各容器的 `*_with` 追加方法仅为本次新签发选择策略；即使本次要求 Exact 或 Bounded(0)，也不会收窄已足够的旧票。三个容器移除 `capacity()`；原调用观察可写字节或完整元素数时改为 `usable_capacity()`，计算精确账务/归还布局时查 `requested_bytes()` / `allocation_request()`。不要用任意一种容量推断物理保留。

[字符串](../status/allocx-string.md)逐片段提交 UTF-8；[环形队列](../status/allocx-deque.md)只按旧授权内的完整槽取模，一次预留后可分两段写整片；[堆](../status/allocx-binary-heap.md)单推先预留后比较，整批先完成比较，再在唯一可能签发的交换点使用策略。三者不增加对象字段、不重放迭代器或比较。非恒等环映射、header 后的载荷与固定 Hash 布局仍分别受 [C8](../../crates/allocx-core/src/invariants.md#C8) 和各自边界约束。

后续迁移：上述回调克隆拼写为本决策历史入口，现行接口由 [逐项映射](../spec/collection-common.md#COLL-HANDLE) 规定：
`TryMapIn::try_map_with_policy_in` 与 `MapBuildError` 取代 `try_clone_by_in` 和 `CloneBuildError`，
允许改变目标元素类型，不作克隆相等语义承诺；普通 clone 的策略不变。
