# Core：谁有资格交出一块存储

<a id="SAFE-CORE"></a>
## 两方各自要拿出的证据

实现者只有在控制完整分配时才可签发 [LiveBlock](../../crates/allocx-core/src/live.rs)。记录本身不自动归还、不可复制、不可单独跨线程发送。外层 owner 才有资格同时证明端点和活值允许发送。压缩是消耗式的：g>r 返回原票；g=r 才能拆成唯一 ExactBase 和不可变布局见证。底层令牌不是一个指针查询接口；把借用视图当作新令牌或按类型猜测不同布局均不合法。

**[AX-1005 候选](../decisions/AX-1005-live-grants.md)**。[字节 owner](../../crates/allocx-core/src/live.rs)持有唯一原始记录及不可替换的端点。精确请求为 R，授权字节 g 仅用于访问和源范围，不能代替 R。记录指针必须自始覆盖 g，不能从切片借出的较窄指针扩权。安全写入口只给与借用同寿命的未初始化字节；发送和共享均受端点约束，拿到地址不代表有权读写。

按原请求对齐；复制前同时验证两侧独立不相交、源位于旧 g、目标位于新 R，空段也检查起点。一般搬迁先完整取得新授权，再按未初始化字节复制、替换和归还，无回调或失败点；原地续签也终止旧授权。可失败或展开时必须仍由原记录持有原数据。前缀不存模式，始终保有一个 LiveSlot。独占改容期间临时呈给端点的记录不是第二份可独立释放的责任。原始导出必须连同端点一起移交，接收方须保留该域直至票退休，不可只留下地址。

编号只由 [Core 包内不变量](../../crates/allocx-core/src/invariants.md)定义。读下表时，从容器最近一次成功的分配或改容向下追，而不是从某个裸地址向上猜。调用不安全方法前由调用方举证；对安全方法，库不能把这些证明转嫁给业务回调。

| 依据 | 持有者保留什么 | 实现方在哪个边界核对 |
| --- | --- | --- |
| [C1](../../crates/allocx-core/src/invariants.md#C1) | 元素个数、对齐、零大小类型的逻辑个数 | 每次加头、补齐、转页或计算偏移后重新查布局 |
| [C2](../../crates/allocx-core/src/invariants.md#C2) | 当前可用区间及借用结束点 | 返回块之前确认可写；[预留地址不够](vm-numa.md#SAFE-VM) |
| [C3](../../crates/allocx-core/src/invariants.md#C3) | 唯一 owner、交接前后的活值清单 | 核对多个来源间的重叠及元数据所在区，不只看单一后端 |
| [C4](../../crates/allocx-core/src/invariants.md#C4) | 旧记录和失败时仍需处理的输入 | 未发布的替代块由谁守护；诊断和后端状态可能已有进展 |
| [C5](../../crates/allocx-core/src/invariants.md#C5) | 实际句柄、最新请求、独占访问 | [域锚](../spec/domain.md#DOMAIN-PROOF)之外还要排除[可替换 guard](synchronization.md#SAFE-SYNC) |
| [C6](../../crates/allocx-core/src/invariants.md#C6) | 取走归还责任后不再访问 | 在释放路径排除分配、展开、重复交还；不能要求所有 owner 必经 Drop |
| [C7](../../crates/allocx-core/src/invariants.md#C7) | 已初始化槽、有效类型、别名范围 | 原始字节与有效值分开管理；写零不使任意 `T` 有效 |
| [C8](../../crates/allocx-core/src/invariants.md#C8) | 每个完整对象的源和目标位置 | 同址覆盖也要保留原源值；两次独立的重叠复制未必能交换两段 |
| [C9](../../crates/allocx-core/src/invariants.md#C9) | 所有未归还的租约，包括遗忘者 | [引擎](engines.md)先证明整个回收单位空闲；独占句柄本身不够 |
| [C10](../../crates/allocx-core/src/invariants.md#C10) | 交接前后何时能读写数据 | 单列状态发布和 payload 同步，不能靠地址索引或票数代替 |
| [C11](../../crates/allocx-core/src/invariants.md#C11) | 仍有效的原始指针和偏移 | 使用对应分配派生的指针；同一整数地址可能已属于另一代对象 |

### 请求、值、句柄分三步提交

1. [Allocate、Release 与引用转发](../../crates/allocx-core/src/contracts.rs#L38-L225)依赖实际实例移动后仍维持端点。`Allocate::try_allocate_zeroed` 可覆盖，但须保证实际 g 全部为零；默认只清已签发的私有前缀，错误不产生新块。`&A` 和 `&mut A` 不能绕开内层改容策略。[DomainRef 与 TaggedDomainRef](../../crates/allocx-core/src/domain.rs)借用活锚，封闭的成员链只取锚内非零大小标记；标签不持有值，不参与分派，也不能给任意包装补发域证明；同一上游外的两个锚不混用。证明只覆盖借到的那对句柄，不授予对某个块的权限。沿[链表转接](sequence.md#SAFE-DEQUE)检查谁实际持有节点。
2. [映射校验](../../crates/allocx-core/src/lib.rs#L167-L202)检查两组区间内部各自不交、端点不溢出、空段也不越界。它不知道 `T` 是否完整、对齐、已初始化，不能把填充字节当作有效值读取。默认复制 helper 最后可失败的是新申请；成功后向不相交替代块复制再还旧块。覆盖实现若原址成功，旧请求也立即失效；[InPlaceResize](../../crates/allocx-core/src/contracts.rs#L231-L274)还需保留原来源，增长尾不是活值。失败仍按旧请求处理，未迁移值的处置由调用方证明。[Trim](../../crates/allocx-core/src/contracts.rs#L329-L341)的错误则可以带已完成量，不是改容回滚。
3. [BlockGuard、RawBuffer](../../crates/allocx-core/src/ownership.rs)分别经消费守卫、更新完整记录来交接。只观察裸部件不会解除责任。原始缓冲区不析构元素，已有容量足够的预留不会连续化。明确调用带策略的环重排时，非空且头不为零，即便布局相同也要执行完整映射。其 Send / Sync 分别同时约束元素与端点。

[连续前缀实现](../../crates/allocx-core/src/prefix.rs)只从[受控存储](../../crates/allocx-core/src/ownership.rs)建立，不从外部收取活值计数。以下是候选实现的核查点，规范修订见 [AX-1004](../decisions/AX-1004-typed-prefix.md)。

| 裸操作（prefix.rs） | 前提、提交和异常边界 | 不允许的反例 |
| --- | --- | --- |
| 切片 153、160；改容 168 | 只投影有效前缀；空和 ZST 保持非空对齐指针。独借时没有活游标，按全部活值改容；失败保旧，成功不再使用旧指针和请求。 | 把容量、padding 或忘掉的尾项当成有效值。 |
| 写入 187、217、238 | 先检位置与余量；允许重叠的后移，借来 Copy 的源与目的不交。无回调、无失败地写后发布。 | 未写完先增长度；把 size_hint 当作容量保证。 |
| 取出 196、260；清理 204 | pop 先退休再读，保序移出在无回调区闭合空洞。truncate 先减后析构，展开仍有合法前缀，普通 Drop 时字段归还块。 | 读取空槽或重试已经展开的析构。 |
| 两域交换 306 | 先检两侧长度与容量，两块独立，只有本体后缀可能自交。先腾位置再搬入，先搬出再缩短，最后一起提交两份长度。ZST 只改计数。 | 换句柄、交换到一半调用用户代码、移动后才检查索引。 |
| 完整移交 341 | 抑制原析构，仅读出唯一非平凡字段，构造新 owner 前无展开点。增添字段时必须重审。 | 新旧两份同时归还，或在两者之间记录日志。 |
| 尾部 360、373、386；消费 399、412、425 | 先推进唯一双端区间再读或析构。前者只借存储，遗忘后父长度已提交；后者持块，单次展开仍归还。 | 用 Drop 修复父长度、从父前缀读出已移交元素。 |

以下为 AX-1004 历史快照，不是统一活块后的计数。与 `5a1c834` 相比，Box 和 Vec 的库实现分别从 9 和 25 处降到 0，两者均禁止 unsafe。Core 删除旧独立守卫的 3 处，新增上表的 17 处，三包合计 98 → 78（按 Rust 生产源码匹配 `unsafe \{|unsafe impl|unsafe fn` 的行计数）。这不是安全评分：以前要分别证明 Box 的布尔状态、Vec 的长度和独立守卫的计数与裸块相符，现在统一验证一个前缀不变量；消费游标独占块、尾部游标只借块和跨域值交换仍须分别验证。

AX-1005 中，Box 改由 [OwnedValue](../../crates/allocx-core/src/value.rs) 保存一份固定布局精确令牌，值与空槽的展开边界分别见[单值所有权](owners.md#SAFE-BOX)。

前缀、尾部和消费游标与 RawBuffer 一样同时约束元素和端点的发送与共享能力；ZST 每个逻辑值各有一次责任。析构展开可漏余项，不承诺双重 panic 或遗忘时清理。反例见 [typed](../../crates/allocx-core/tests/typed.rs) 以及源码中的借用和线程编译负例。

另两项不安全扩展 [BudgetPort 与 HoldDriver](../../crates/allocx-core/src/budget.rs)的调用不得分配、回调或展开；转发和不计量实现不产生另一份额度。具体结算见[账本](accounting.md#SAFE-QUOTA)。开放的能力 trait、错误摘要和 Inspect 记录都不能为裸指针背书。

核查 [contracts](../../crates/allocx-core/tests/contracts.rs)、[ownership](../../crates/allocx-core/tests/ownership.rs)与[域样例](../../crates/allocx/tests/domain.rs)。用安全校验器测试坏布局，不用无效块调用 unsafe 方法。默认实现和样例不能验证任意第三方覆盖。

<a id="SAFE-FACADE"></a>
## 门面：只借出操作，不交出临时 owner

[门面](../../crates/allocx/src/lib.rs#L1-L133)禁止本库 unsafe，重导出不改变下层要求。克隆适配只有复制成功才产生第二个 owner，变为 panic 的错误不是回滚凭据。[临时向量](../../crates/allocx/src/lib.rs#L143-L230)在独占 Arena 的帧内创建，回调只借带生存期约束的视图；返回值不能借出其切片，但可带走已经弹出的值。入帧失败不调用回调。局部 owner 先清理，再由[作用域检查](engines.md#SAFE-ARENA)决定能否回卷。遗忘视图的借用不等于遗忘 owner，返回裸地址也不延长活期。核查 [arena_tail](../../crates/allocx/tests/arena_tail.rs)与各 feature 的编译负例；不能从一次门面导入推断跨平台可用或所有析构完成。

<a id="SAFE-TESTKIT"></a>
## Testkit：夹具自身仍负有实现义务

[授权记录器](../../crates/allocx-testkit/src/grants.rs)在取得块前预占固定槽，记录每份票的指针、R 和 g，不区分协议；另记录输入上限和成功代次，用于观测而非签发。失败注入只在移交前执行，不能把重复登记、记录不匹配或错误注入当作真实非法释放试验。

[模型](../../crates/allocx-testkit/src/model.rs#L60-L398)在固定 backing 上用互斥记录证明区间不交，从真实基址派生偏移。移动前先找不交空位，原地改容先查相邻范围，成功再切记录。失败保留原记录；记录未清或毒化时不能推断可以释放整块。[故障注入](../../crates/allocx-testkit/src/fault.rs#L60-L101)在进入内层之前拒绝，[轨迹包装](../../crates/allocx-testkit/src/trace.rs#L222-L291)不能为记一次 release 临时申请空间。轨迹容量耗尽不使块操作失效。

[一致性探针](../../crates/allocx-testkit/src/conformance.rs#L298-L469)对**已信任**的实现按合法请求写入和比较；只在成功后切换归还记录。等字节填充可能掩盖错位，另需不同模式的交叉映射。夹具并不是运行不可信 unsafe 实现的隔离环境，也不能模拟所有 OS 进展或线程交错。
