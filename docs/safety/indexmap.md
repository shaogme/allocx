# IndexMap / IndexSet：条目一份，目录不是所有者

<a id="SAFE-INDEXMAP"></a>
## 双票准备、无回调提交

从 [Core C1–C11](../../crates/allocx-core/src/invariants.md) 追下去。IndexSet 是单位值 Map，
不再维护第二套证明。

| 实现 | 局部责任 |
| --- | --- |
| [directory.rs](../../crates/allocx-indexmap/src/directory.rs) | 精确目录票覆盖校验过的 layout：控制字节与对齐的 `MaybeUninit<usize>` 不相交。先原始 fill 初始化 control；每个活 control 必须已写 rank。已删除、EMPTY 位不读 rank。`search` 的位掩码来自[共享控制组](../../crates/allocx-hash/src/grouped.rs)，定宽 SIMD 的精确位含义另见 [SAFE-SIMD](simd.md#SAFE-SIMD)。 |
| [store.rs](../../crates/allocx-indexmap/src/store.rs) | 唯一 Prefix 保存活 K/V 与端点。同一个 A 为目录发票，目录不持同域假设的 A 副本。保留、原地重建和更换目录是不同的动作。仅替换时由 Pending 独占整个 Store，先领候选目录并初始化 control，再尝试续签 Prefix。拒绝或提交前展开只还候选目录，旧标记也不被清空。最后一次成功续签以后，重新借用当前前缀，以缓存整数散列重填，无用户回调或新申请；更换目录才交换并归还旧票。归还不得用授权字节数作为请求。 |
| [map.rs](../../crates/allocx-indexmap/src/map.rs)、[iter.rs](../../crates/allocx-indexmap/src/iter.rs) | 查找用输入 hash 与等价回调；已有 slot 修补只用整数及缓存 hash。命中替换退回旧值、多余键。删除时选定槽后先进行目录和前缀两侧的无回调修改，再交接值。可变迭代复用互斥的 slice 元素借用，只暴露值。 |
| [set.rs](../../crates/allocx-indexmap/src/set.rs) | 单位值同分工；按值迭代先释放目录，typed Remainder 接管剩余键值与原条目票。 |

**权责与来源。** 成功续签后从当前票重新借用，即使地址未变。完整条目才能进入 Prefix；尾部
不足一条的字节不可读。只有两侧完成且值与 rank 都已初始化，活标记才对外发布。用户 Hash/Eq
错误或内部可变性破坏键身份只影响逻辑结果：不能控制被当作 slot 的原始指针、初始化标记或重复的
拥有关系。共享视图只读；端点、借入对象和 payload 各自的 Send/Sync 条件仍由实际泛型类型决定。

**重填、保留和交接。** 目录用整组的 EMPTY 判断终止，单个 DELETED 不是终点。
组数为二次幂，三角步序在一个周期内访问每组（若两个不同序号之差产生相等三角偏移，
则两倍偏移差中的两个因子奇偶相反，偶因子须被两倍组数整除，周期内做不到）。
干净的可接纳上限小于物理槽数，故重新放置当前前缀及预备的尾项时一定存在终止组。
本组所有匹配 lane 都检查过后才允许因 EMPTY 停止。墓碑计数只在擦除、复用、reset 时更新；
共享查找期间不变，计数为零时写入探测也只需检查 tag 和 EMPTY。计数非零时仍记住最早的 DELETED，
但不得在它处停止。新目录或 reset 后的重填只从 EMPTY 掩码取槽，先写 rank 再写 tag，不变更墓碑计数；
普通插入仍须区分复用的 DELETED 与 EMPTY。
Keep 的空位凭据是私有整数，条目搬迁不改变目录；换目录或重建时必须重查。
`Entry` 的借用使调用方不能在提交之间单独重排 map；Occupied 只允许用同次匹配的输入
替换代表。键自改违反哈希语义但不承担内存安全责任。

保留阶段以“保留／拒绝／未访问”三个区间管理完整条目。谓词展开时本项仍属于未访问段；
guard 保持其顺序，重建幸存项的目录并解绑被拒绝的尾段，然后才运行用户析构。若这一析构
在已有展开中再度 panic，语言允许进程终止。范围 drain 同样先转移所有权，不依赖 Drain::drop
恢复表；遗忘 Drain 最多泄漏剩余用户值，不会留下悬空 rank 或再次析构它们。

**有界后缀定位。** 对保序删除，短后缀可先按各条目的缓存 hash 与旧 rank 查明物理槽，再逐个改秩；
定位期间不写秩。若所有条目累计满 16 次组探测仍有槽未找到，本轮不发布任何局部修正，走一次全目录
扫描；没有“先减一半又全部减一次”的中间态。扫描每八个 control 取清除高位的活 lane：
`from_le_bytes` 在大端/小端都令低编号 lane 对应低字节，未初始化的空位 rank 从不借为已初始化值。
有界定位依赖对目录的独占借用，不把算法的 10 项阈值或 128 槽门槛当作公共接口承诺。

**错误与展开。** 以普通 `Err` 和 C8 的提交前展开证明旧活块、引用可重取范围和已提交记账不变，
不撤销诊断或用户回调副作用。清空先使可见目录与 Prefix 都为空，再析构脱离的 Tail；析构
panic 后剩余的用户值可以漏析构，不重试已退休的值。拥有迭代提前丢弃时正常释放剩余项；
遗忘拥有者可能泄漏，不能据此 trim 或复用。容器析构先归还目录，再由 Prefix 收回条目票。
不将 Rust 的安全借用撤销与 OS 强制终止混在一起。

[定向故障注入](../../crates/allocx-indexmap/tests/transaction.rs)覆盖两笔拒绝及提交前展开；
[实后端测试](../../crates/allocx-indexmap/tests/grants.rs)分别检查同槽、换址与两种字节账。
这些测试是证据入口，不取代逐路径前提审查。
