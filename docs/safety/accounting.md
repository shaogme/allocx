# 计量：什么证据足以退账

<a id="SAFE-QUOTA"></a>
## 一个动作可以横跨多个确认点

Quota 的默认实例不存可访问账，签发前把上限裁到 r，所以从请求总量读取访问总量。启用 E 的实例才保留独立上限、待决和已用量。内层可以重入，成功和回滚必须重新读取现场。即使 r=g，仅看这个等式也不能跳过已开启的 E。

[AX-1005 候选](../decisions/AX-1005-live-grants.md)把 E 作为独立可选的可访问字节硬限，与精确请求 Q、活块数同时预留正差。普通块也占 E；尚未启用 E 的 Quota 不向客户发放余量。改容最多接受旧 g 加可用余额，失败或前置展开只撤本次增量；用当前状态按最终实际 g 结算，不能整份覆写旧快照。请求增加可能伴随 g 减小，反之亦然。Overlap 的共存和临时申请仍按完整请求，不可代替 E；栈次序决定能否观察到替换时两份并存。

[预算轴](../spec/budgets.md#BUDGET-AXES)属于各自的资源持有者，不是七个互不重叠的物理区间。先确定完整分配端点与当前请求，再查哪个 owner 负责哪项结算。[端口与票](../spec/budgets.md)都不代替 [C5](../../crates/allocx-core/src/invariants.md#C5) 所需的活块证明。

| 计量位置 | 准入、提交 | 失败或释放 |
| --- | --- | --- |
| [Quota](../../crates/allocx-quota/src/lib.rs#L197-L316) | 客户请求 Q，同时扣字节和块数的预留，成功才转入已提交。统一改容只收净增长。 | 内层回调可合法重入；结算读取当前状态而非覆盖旧快照。未提交预留随正常错误或可展开路径撤回；释放、缩小等内层接收后再减。Q 不是峰值上限。 |
| [Overlap](../../crates/allocx-quota/src/overlap.rs#L51-L164) | O 为完整端点占用及块数。统一改容校验后为完整新请求预占 S，复制期间新旧 O 可并存。 | 替换失败仍持有旧块和旧费用。只有不安全标记 `NoStageResize` 另证成败均不换块、不用暂存，独立原地路径才能仅预扣差额。同址结果不是证明。 |
| [分片额度](../../crates/allocx-quota/src/sharded.rs#L146-L265) | 同一根的各 lane 共享上限和归还域；[底账](../../crates/allocx-quota/src/sharded/ledger.rs#L160-L438)将字节、块数打包，一次成功 CAS 才能取走整笔。额度从本片、全局到在途再到已用，不可重复花。 | 局部不足才看全局，最多一次全片收拢后重试，允许保守拒绝。失败退全局；归还先还真实块，再按水位转闲额。坏账阻止新准入，不反悔已交付块。 |

显式 [ShardedQuota 的访问账](../../crates/allocx-quota/src/sharded/access.rs)单独保存根门、上限与唯一闲额 F，不给块加头或保存来源 lane。旧票为 (r₀,g₀)，新目标 (r₁,c)。门内先算 hE = min(max(c−g₀,0),F) 和 c′ = min(c,g₀)+hE；若 c′ < r₁ 拒绝，不取任何 Q/K。否则在同一门内取走 (max(r₁−r₀,0), 新块数, hE)，旧收费保持。离开门才向完整下游签发、续签或退役。成功退 max(r₀−r₁,0) 与 max(g₀,c′)−g₁，失败只撤自己的预留，绝不覆盖另一调用的账。Q 的未用预留退全局，正常退款按归还 lane 水位处理；E 无 lane 缓存。完整旧票由后端接收后才退 r、1、g，不能再凭地址操作新代。异常信用只隔离，不借 poison 拒绝有效退役。

写观察区间包含下游调用及成功/失败结算；门只保护账务。所有可投机读取的字段仍为 SeqCst 原子。一次验证通过才公布 Q/K/E，Busy 不等于超额。门不涵盖载荷交接，不能证明 Send、路由或范围；数据的来源、唯一性及跨线程同步仍见 [Core 安全义务](../../crates/allocx-core/src/invariants.md)。[联合 Loom 夹具](../../tests/quota-access-loom/README.md)在两个 lane 和有界抢占下同时调度门、余额和 Observer；[真实引擎和跨线程归还](../../crates/allocx/tests/sharded_access.rs)是独立证据。默认 E=0 没有这份门和访问账。

[固定账本](../../crates/allocx-quota/src/ledger.rs#L181-L333)以注册槽、代次和切面区分 owner，不能回绕换代、跨 owner 代退或将带债槽重新分配。整向量都满足限额才登记 pending。先登记、后调资源端；[Pending](../../crates/allocx-quota/src/book.rs#L186-L269) 在可能留有结果的动作前标为已开始。结算一次拆成已确认、未知及取消余量。未开始的票 Drop 取消；已开始但效果不明则隔离，**不是全额退款**。遗忘票据不触发这两种清理。已持有但证据丢失也要隔离，后续凭同一资源的确证恢复或归还。错误清理不能影响其他活块。

- [租约](engines.md#SAFE-SOURCE)按实际整段 R，不按载荷；R 的来源绑定不因暂时解绑而从租约改成页。固定目录等 M 需等解绑；[缓存](contexts.md#SAFE-CACHE)的私有前缀贯穿客户、留存和在途，交接登记不卸账。
- [VM](vm-numa.md#SAFE-VM) 的 C 在确认丢页后才退，V 在确认整段解除后退。未知解除不能冲销原有债。租约 L → C 里的 C 是页状态，**不是一次新的 C 轴借记**。
- [Hash](hash.md#SAFE-HASH) 的临时索引可同时计入 S 和 M，不能相加解释为 RSS。外层未经过同一端口的分支不受该端口限制。

[Book 内部可变借用](../../crates/allocx-quota/src/book.rs#L91-L151)只在私有门内有效。本地门要求无并发和不可重入；[共享门](../../crates/allocx-quota/src/gate.rs#L58-L110)成功 Acquire CAS 后才可解引用 `UnsafeCell`，观察到 0 并不够。Release 退出后才做遍历、下游调用或 OS 动作。暂停的持门读者仍可能拖住写者；这不是下面的无等待观察协议。[BudgetSnapshot](../../crates/allocx-quota/src/metrics.rs#L83-L159) 的七轴与状态是同一份只读捕获，使用 `axis(...)` 或如 `reservation().held`；另调 `owner(i)`、另一个账本或历史诊断都不是同一时刻。核查 [budgets](../../crates/allocx-quota/tests/budgets.rs)、[sharded](../../crates/allocx-quota/tests/sharded.rs)及[有界模型](../../crates/allocx-quota/src/book.rs#L353)，不推断公平或任意调度必完成。

<a id="SAFE-OBSERVE"></a>
## 单次验证：先取样，后决定能否使用

[Observe](../../crates/allocx-observe/src/lib.rs#L87-L189) 不靠裸指针；它要求全部被观测字段同样遵守原子访问与排序协议。写者必须在第一次可能改变观测结果前登记，覆盖下游、跨片转移和回滚。登记破坏读标记，退出不能把旧标记复原。读者先独占此次尝试，逐片只对空闲片布标，再读取样本，最后逐片验证并清除。全通过才存在从最后一次布标到首次验证的共同无写区间。

验证失败丢掉样本，不能在回调里提前发布结果。部分布标或展开由守卫清理，禁用状态不能靠计数回绕解除。暂停读者不要求写者等它清标，但可能妨碍其他读取。未登记写、非原子共享数据或外部副作用超出证明；[Loom 用例](../../crates/allocx-observe/src/lib.rs#L191)不为任意采样器兜底。

<a id="SAFE-STATS"></a>
## 统计不决定准入

AX-1005 的可访问量、授权余量和可访问峰值单列，原统计仍按 R。仅据成功操作的一份完整记录更新同根计数；并发读取只作诊断，缺失、禁用峰值或饱和不能当作可用额度。

[Stats](../../crates/allocx-stats/src/lib.rs#L225-L318) 与 [AtomicStats](../../crates/allocx-stats/src/atomic.rs#L385-L530) 均把指针、请求与映射交给真实端点。成功后才提交业务增减，失败按操作分类，维护错误可带进度。原子版不替内层加锁；跨 lane 归还须在同一实例内，不能按单片余额判断客户是否有权归还。只有通过观察验证的聚合才可解释；本地模式没有全局峰值，开启的峰值也是逻辑更新顺序上的值。到达最大值与下一次增量被截断有别，饱和或未知时不能借数值反推可用量。

[Inspect 写入](../../crates/allocx-core/src/inspect.rs#L507-L728)依赖调用方固定缓冲，先发父节点再引用已发布索引；节点、计数器、扩展截断分开处理，未提交整批不能暴露半成品。有锁路径按许可限制扫描。检查[精度、覆盖和时间窗](../spec/inspection.md)后才比较指标；不同节点可以异时，父子可重复覆盖，采样不能填作精确值。核查 [原子计数](../../crates/allocx-stats/tests/atomic.rs)、[诊断缓冲](../../crates/allocx-core/tests/diagnostics.rs)；数值、未截断标志或采样成功均无释放授权。

访问峰值与请求峰值分别计算。本地 Stats::new 保留精确请求统计并透明转发上限，不提供访问快照；显式选用 Stats::with_access_tracking 时，以当前余量与请求量相加，余量为零时原请求峰值已覆盖该事件。AtomicStats 的 Off 模式在 lane 中累计请求和超额的模字残值；Exact 模式的两组全局 live 字以自己的 fetch_add 前值求峰值，避免再写一遍 lane 总量。每次改变都推进回绕残值；溢出只将对应峰值标记为永久饱和。所有活量只在同一次观察验证通过后解释，分片释放不依赖释放 lane 的余额。
