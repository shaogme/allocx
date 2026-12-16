# Core：谁有资格交出一块存储

<a id="SAFE-CORE"></a>
## 两方各自要拿出的证据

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

1. [Allocate、Release 与引用转发](../../crates/allocx-core/src/contracts.rs#L38-L225)依赖实际实例移动后仍维持端点。`Zeroed` 只是成功后按请求写零的安全适配。`&A` 和 `&mut A` 不能绕开内层改容策略。[DomainRef](../../crates/allocx-core/src/domain.rs#L38-L171)借用活锚，封闭的成员链取非零大小标记；同一上游外的两个锚不混用。证明只覆盖借到的那对句柄，不授予对某个块的权限。沿[链表转接](sequence.md#SAFE-DEQUE)检查谁实际持有节点。
2. [映射校验](../../crates/allocx-core/src/lib.rs#L161-L194)检查两组区间内部各自不交、端点不溢出、空段也不越界。它不知道 `T` 是否完整、对齐、已初始化，不能把填充字节当作有效值读取。默认复制 helper 最后可失败的是新申请；成功后向不相交替代块复制再还旧块。覆盖实现若原址成功，旧请求也立即失效；[InPlaceResize](../../crates/allocx-core/src/contracts.rs#L231-L274)还需保留原来源，增长尾不是活值。失败仍按旧请求处理，未迁移值的处置由调用方证明。[Trim](../../crates/allocx-core/src/contracts.rs#L329-L341)的错误则可以带已完成量，不是改容回滚。
3. [BlockGuard、RawBuffer](../../crates/allocx-core/src/ownership.rs#L24-L334)分别经消费守卫、更新指针与容量及请求来交接。只观察裸部件不会解除责任。原始缓冲区不析构元素，容量相同也不自动把环变成前缀。其 Send / Sync 分别同时约束元素与端点。[InitGuard](../../crates/allocx-core/src/ownership.rs#L340-L403)要求独占可写槽，写成后才增计数；满则返值，解除时交出前缀。中断按倒序先减后析构，若发生 panic，未处理值可泄漏。ZST 也按逻辑值分别移交，不靠地址区分。

另两项不安全扩展 [BudgetPort 与 BudgetHold](../../crates/allocx-core/src/budget.rs#L114-L172)的调用不得分配、回调或展开；转发和不计量实现不产生另一份额度。具体结算见[账本](accounting.md#SAFE-QUOTA)。开放的能力 trait、错误摘要和 Inspect 记录都不能为裸指针背书。

核查 [contracts](../../crates/allocx-core/tests/contracts.rs)、[ownership](../../crates/allocx-core/tests/ownership.rs)与[域样例](../../crates/allocx/tests/domain.rs)。用安全校验器测试坏布局，不用无效块调用 unsafe 方法。默认实现和样例不能验证任意第三方覆盖。

<a id="SAFE-FACADE"></a>
## 门面：只借出操作，不交出临时 owner

[门面](../../crates/allocx/src/lib.rs#L1-L133)禁止本库 unsafe，重导出不改变下层要求。克隆适配只有复制成功才产生第二个 owner，变为 panic 的错误不是回滚凭据。[临时向量](../../crates/allocx/src/lib.rs#L143-L230)在独占 Arena 的帧内创建，回调只借带生存期约束的视图；返回值不能借出其切片，但可带走已经弹出的值。入帧失败不调用回调。局部 owner 先清理，再由[作用域检查](engines.md#SAFE-ARENA)决定能否回卷。遗忘视图的借用不等于遗忘 owner，返回裸地址也不延长活期。核查 [arena_tail](../../crates/allocx/tests/arena_tail.rs)与各 feature 的编译负例；不能从一次门面导入推断跨平台可用或所有析构完成。

<a id="SAFE-TESTKIT"></a>
## Testkit：夹具自身仍负有实现义务

[模型](../../crates/allocx-testkit/src/model.rs#L60-L398)在固定 backing 上用互斥记录证明区间不交，从真实基址派生偏移。移动前先找不交空位，原地改容先查相邻范围，成功再切记录。失败保留原记录；记录未清或毒化时不能推断可以释放整块。[故障注入](../../crates/allocx-testkit/src/fault.rs#L60-L101)在进入内层之前拒绝，[轨迹包装](../../crates/allocx-testkit/src/trace.rs#L222-L291)不能为记一次 release 临时申请空间。轨迹容量耗尽不使块操作失效。

[一致性探针](../../crates/allocx-testkit/src/conformance.rs#L298-L469)对**已信任**的实现按合法请求写入和比较；只在成功后切换归还记录。等字节填充可能掩盖错位，另需不同模式的交叉映射。夹具并不是运行不可信 unsafe 实现的隔离环境，也不能模拟所有 OS 进展或线程交错。
