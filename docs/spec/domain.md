# 分配域：什么能证明跨 owner 归还

> 实现备注：[ExactOnly](../decisions/AX-1005-live-grants.md) 限制本次签发，不提供 DomainMember。消耗式进出该薄包装时移交的是同一完整句柄和原票，不从地址推断两个域可互换。此候选不改变现行同域证明。

[Core 状态表](../status/allocx-core.md) 给出可达句柄、动态派发边界与反例。
本页只处理块在两个 owner 间原样交接；逐值搬迁到新存储是另一种操作。

> **本分支实现，不是规范切换：** 本分支实现了只含类型标签的 `TaggedDomainRef`，不为外部策略包装开放证明权。 详见 [AX-1009](../decisions/AX-1009-core-issuance.md) 和[组件状态](../status/allocx-core.md)。

<a id="DOMAIN-ENDPOINT"></a>
## 先组合，再锚定

域的边界是客户实际调用的完整端点。先叠加路由、记账、缓存和同步，再用 `Domain`
锚定最外层。如一笔分配经过外层限额，直接把块交给内层，纵使物理内存回到同一池，
也会绕过外层结算。共同上游、相等配置、共用账本或克隆出来的句柄都不足以证明可交换。

[共享前提 C5](../../crates/allocx-core/src/invariants.md#C5) 也约束别名和维护接口：
安全的共享调用若能替换原端点，就不能靠加一把锁取得转发资格。
判断某个 guard 是否能替换被保护的 owner，见[锁与端点](locking.md#LOCK-ENDPOINT)。
`DomainRef` 借用的是该锚而不是端点的副本。拥有根可以移动，不代表借用句柄可以跨线程；
跨线程传递这种共享借用要求端点具备 `Sync`。经同一锚转发
[完整改容](core.md#CORE-RESIZE) 时保留整次操作，不能暗换为内层的另一条结算路径。

<a id="DOMAIN-PROOF"></a>
## 正面证明只对借到的两个句柄成立

`prove_same_domain` 只接受受封印的 `DomainMember`。比较两个同时存活的锚的非零大小标记，
不询问后端，不依靠端点数据地址、类型或虚表。即使端点零大小，两个独立锚也不能混同。
同一锚的成员及其引用可保留证明能力，擦除为 `dyn DomainMember` 也可；
只拿到 `dyn Release` 则缺少成员证明。

`Some(SameDomain)` 只排除了端点不同这一障碍，不是可缓存的域编号，也不保证改容成功。
`None` 表示没有证明，不是对物理兼容性的否定。不能拿历史比较、数值地址或别的成员对代替当前证明。

<a id="DOMAIN-TRANSFER"></a>
## 转接以实际 owner 为准

交接前，独占双方，检查它们实际保存的句柄、当前请求和目标表示兼容性。
不能用开放的 `AllocatorAware` 报告代替这一步。预检尚未成功，不得让接收者承担释放责任。决定原样转接后，在不会展开的提交区内交接；
提交后只有接收者负责后续操作，并继续维持所借锚的生存期。
其余安全义务见 [包内交接规则](../../crates/allocx-core/src/invariants.md#tracking-a-block-across-resize-and-transfer)
和 [C11](../../crates/allocx-core/src/invariants.md#C11)。

原样交接本身不重复借记，也不提前退款；原端点的在途义务不能靠改变句柄、线程或分片清除。
没有块转移的空操作是否需要比较锚，由具体容器接口决定。
如果另行分配并移入值，两边仍各自向原端点归还各自的存储，不能把这种成功当作同域证明。
