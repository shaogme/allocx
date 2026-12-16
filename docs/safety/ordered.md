# 有序树：移动的是条目、子树还是一条索引

[排序语义](../spec/ordered.md)允许算法依赖一致全序给出正确答案；**内存安全不能依赖用户的安全回调永远守序**。对两棵树，拥有边都从唯一的根向下。节点种类决定布局和精确分配请求；对齐允许的标签只在原指针上变换，访问与释放前清标签。可复制的定位对象不是第二份所有权。Set 沿用对应 Map 的存储证明。

<a id="SAFE-BTREE"></a>
## B 树：内节点也有真实的键值

[节点](../../crates/allocx-btree/src/node.rs#L261-L420)按已初始化键值前缀和真实子边计数，不能读取暂存的空壳。高对齐、ZST 也按逻辑槽分别转移。查找先得到经过物理上界约束的间隙，比较 panic 不能让一半节点已转移。新插入的[预留与分裂](../../crates/allocx-btree/src/ops.rs#L124-L351)先计算连续满链及可能的新根；最后一次预留失败时回收未挂接空壳、交回输入，不改变旧树。等价替换不要求新节点；Entry 命中与直接插入对多余输入键的处置不同。

[删除与修复](../../crates/allocx-btree/src/ops.rs#L352-L436)若命中内部项，追前驱时要把相应子边计入路径。借位、合并会移动父节点的真实条目及子边；先撤销旧所有权、修正有效前缀和路径，再回收空壳、缩根和交出条目。过滤或双端访问须避免重复给出搬走的槽。共享游标跨线程依赖键值可共享；独占游标移动和分享分别看 Send 与 Sync，[树自身](../../crates/allocx-btree/src/map.rs#L782-L786)还要检查端点。不能从标记 trait 推出引用位置正确。

核查 [预留故障](../../crates/allocx-btree/tests/reservations.rs)、[前后游标](../../crates/allocx-btree/tests/cursors.rs) 和 [部分克隆](../../crates/allocx-btree/tests/clone_prefix.rs)。普通合法顺序、分叉路径和少量节点形状不能证明所有错误比较下的物理边界。

<a id="SAFE-BPLUS"></a>
## B+ 树：只有叶保存 payload

[叶的顺序目录与物理槽](../../crates/allocx-bplus/src/node.rs#L307-L405)要保持活项一一对应，内部边拥有子树；前后叶链接与分隔定位不再拥有一份值。不能沿叶链和子树分别析构同一批条目。[预留池](../../crates/allocx-bplus/src/node.rs#L917-L975)取节点前验证数量和种类；[插入](../../crates/allocx-bplus/src/ops/prepared_insertion.rs#L123)搬叶槽后修目录、相邻链接和父分隔，升上去的是定位信息。删除和合并先修子树首键依赖，确保不再持有指向待退叶的有效分隔，再退壳。空的半成品内部节点不能机械地按普通节点“长度加一”遍历子边。

### 未闭合：BPLUS-RANGE

[端点选择](../../crates/allocx-bplus/src/iter/cursor.rs#L135-L211)涉及用户比较；[正反跳步](../../crates/allocx-bplus/src/iter/cursor.rs#L241-L281)在同叶上直接计算后端减前端再加一。`da24e653068566af1e054639124b410814bfefe0` 仅有 debug 下的减法下溢记录。`344263e` 这段代码未变。[size_hint 的受检计算](../../crates/allocx-bplus/src/iter/cursor.rs#L298-L325)不保护另外两条跳步路径。**尚未证明异常比较下的边界与引用唯一性；没有据此确认 release 越界或 UB。**

签收前应逐一证明：两端落在活叶的有效前缀内；同叶满足物理顺序，跨叶按有效邻接能有界相遇；步数为零、恰好耗尽、双端互耗时都不反向越过或重复产出；最后[共享投影](../../crates/allocx-bplus/src/iter.rs#L307-L317)和[可变投影](../../crates/allocx-bplus/src/iter.rs#L466-L476)前，逻辑位置仍对应唯一活槽。尤其可变迭代器须考虑此前交出去的引用仍活。先用不含解引用的纯位置模型核对，再决定实现修正与回归；不要在未证明的路径上尝试实际越界。Map、Set 与各迭代形式分别审查，不能以排序法则或性能样例替代。

### 两树共有的失败边界

| 操作 | 最后一次可失败操作与提交 | 清理不能越过的边界 |
| --- | --- | --- |
| [B 树批建](../../crates/allocx-btree/src/build.rs#L97) / [B+ 批建](../../crates/allocx-bplus/src/build.rs#L100) | 先只读检查缺项、重复、倒序，然后预留整个形状才取走输入。拆分也须先算实际两侧数量并为各自端点预留。 | 错误只释放空壳。摘根后填充依赖已核对的真实数量，不能把此后的防御分支解释成一次可回滚的普通预留。逐项追加则逐次提交。 |
| [B 树合并](../../crates/allocx-btree/src/merge.rs) / [B+ 合并](../../crates/allocx-bplus/src/merge.rs) | 目标域先完成比较决策、数量核对、冲突暂存与输出预留。此前失败不摘根；随后按决策移动，不再比较。 | 先发布目标及空源，再处置重复项。左键右值保留，剩余冲突项的析构 panic 不撤销提交。旧壳各归原域，不是链表的同域接链。 |
| [B 树存储](../../crates/allocx-btree/src/ops/storage.rs#L109) / [B+ 存储](../../crates/allocx-bplus/src/storage.rs#L187) | 克隆按形状构造，键和值都完成才登记该项；中断只触及已建前缀、已接孩子和保留壳。clear 先摘根并清长度与高度。 | 值克隆展开时局部键也需清理。单次元素析构展开后不能重试该项；对 B+ 仍需查清所有可达节点壳的归还，不能把允许遗留 payload 解释为允许遗留壳。 |

分别审查[经典树重建](../../crates/allocx-btree/tests/rebuild.rs)、[B+ 重建](../../crates/allocx-bplus/tests/rebuild.rs)及[叶插入移动](../../crates/allocx-bplus/tests/bplus/insert_moves.rs)。这些证据不覆盖用户回调的外部副作用、双重 panic 或上述未决跳步。
