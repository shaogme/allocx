# AX-1007：统一有序集合门面

**Proposed，规范未变更。** 本实现候选在 `allocx-btree` 中提供两种编译期后端。B+ 默认；`Classic` 显式选择经典 B 树，二者可并存。发布采用这一默认值前，维护者分别核对[范围物理证明](../safety/ordered.md#SAFE-BPLUS)、实测栈边界和同轨空间/性能结果。候选不修改现行排序、恢复和资源义务，不宣布 AX-1001 或正式性能门槛已获批准。

| 原用法 | 迁移 |
| --- | --- |
| `allocx_bplus::BPlusTreeMap<K,V,A>` / `BPlusTreeSet<K,A>` | `allocx_btree::BTreeMap<K,V,A>` / `BTreeSet<K,A>` |
| `allocx::bplus` 和 `bplus` feature | `allocx::btree` 和 `btree` feature；旧 feature 不再存在 |
| 旧 `allocx_btree::BTreeMap<K,V,A>` / `BTreeSet<K,A>` 保持经典树 | 增加末尾标记 `Classic`，调用 `with_backend_in`，批建用 `try_from_sorted_slots_with_backend_in`，流式用 `try_from_iter_with_backend_in` 或 `TryFromIterIn` |
| 旧无类型注解构造 | `BTreeMap::new_in(a)` / `BTreeSet::new_in(a)` 是 B+ 专用入口；泛型调用 `NewIn` 或带标记类型的显式构造 |
| 手写返回类型 | `Entry`、持集合的恢复包、游标保留后端参数；与引擎无关的输入错误不需加参数。节点布局和游标大小不是 ABI |
| 两套诊断快照 | `TreeStructure` 是单树结构；`internal_payload` 在 B+ 为 `None`。经典搜索回调及两种进程级计数仍分别暴露 |

普通构建既不需要诊断、`panic-api` 或选择后端的 feature，也不会选择全局分配器。跨后端比较/只读集合代数按内容；跨分配器 `try_append` 仍在同一后端按预留与提交协议重建，不转接裸根。精确分配、归还请求不因抽象而改变。B+ 与经典树的存储、迭代投影及操作证据分别审查。
