# IndexMap / IndexSet：条目一份，目录不是所有者

<a id="SAFE-INDEXMAP"></a>
## 双票准备、无回调提交

从 [Core C1–C11](../../crates/allocx-core/src/invariants.md) 追下去。IndexSet 是单位值 Map，
不再维护第二套证明。

| 实现 | 局部责任 |
| --- | --- |
| [directory.rs](../../crates/allocx-indexmap/src/directory.rs) | 精确目录票覆盖校验过的 layout：控制字节与对齐的 `MaybeUninit<usize>` 不相交。先原始 fill 初始化 control；每个活 control 必须已写 rank。已删除、EMPTY 位不读 rank。`search` 的位掩码来自[共享控制组](../../crates/allocx-hash/src/grouped.rs)，定宽 SIMD 的精确位含义另见 [SAFE-SIMD](simd.md#SAFE-SIMD)。 |
| [store.rs](../../crates/allocx-indexmap/src/store.rs) | 唯一 Prefix 保存活 K/V 与端点。同一个 A 为目录发票，目录不持同域假设的 A 副本。临时 `Pending` 独占整个 Store；先构建目录，后续签 Prefix。拒绝或分配器提交前展开时，guard 只还候选目录，原票无变化。成功后无用户代码、无新分配，交换并归还旧目录。归还不得用授权字节数作为请求。 |
| [map.rs](../../crates/allocx-indexmap/src/map.rs)、[iter.rs](../../crates/allocx-indexmap/src/iter.rs) | 查找用输入 hash 与等价回调；已有 slot 修补只用整数及缓存 hash。命中替换退回旧值、多余键。删除时选定槽后先进行目录和前缀两侧的无回调修改，再交接值。可变迭代复用互斥的 slice 元素借用，只暴露值。 |
| [set.rs](../../crates/allocx-indexmap/src/set.rs) | 单位值同分工；按值迭代先释放目录，typed Remainder 接管剩余键值与原条目票。 |

**权责与来源。** 成功续签后从当前票重新借用，即使地址未变。完整条目才能进入 Prefix；尾部
不足一条的字节不可读。只有两侧完成且值与 rank 都已初始化，活标记才对外发布。用户 Hash/Eq
错误或内部可变性破坏键身份只影响逻辑结果：不能控制被当作 slot 的原始指针、初始化标记或重复的
拥有关系。共享视图只读；端点、借入对象和 payload 各自的 Send/Sync 条件仍由实际泛型类型决定。

**错误与展开。** 以普通 `Err` 和 C8 的提交前展开证明旧活块、引用可重取范围和已提交记账不变，
不撤销诊断或用户回调副作用。清空先使可见目录与 Prefix 都为空，再析构脱离的 Tail；析构
panic 后剩余的用户值可以漏析构，不重试已退休的值。拥有迭代提前丢弃时正常释放剩余项；
遗忘拥有者可能泄漏，不能据此 trim 或复用。容器析构先归还目录，再由 Prefix 收回条目票。
不将 Rust 的安全借用撤销与 OS 强制终止混在一起。

[定向故障注入](../../crates/allocx-indexmap/tests/transaction.rs)覆盖两笔拒绝及提交前展开；
[实后端测试](../../crates/allocx-indexmap/tests/grants.rs)分别检查同槽、换址与两种字节账。
这些测试是证据入口，不取代逐路径前提审查。
