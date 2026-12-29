# 从一块存储追到安全证据

这里解释现行代码靠什么守住边界，以及哪些论证还不够。它不新增契约，也不替代安全签收。先读 [Core 不变量](../../crates/allocx-core/src/invariants.md)，再按要核查的操作找责任方。具体 feature、目标、命令和证据版本见[各包状态](../status/README.md)，规范入口在[作用域表](../spec/README.md)。

| 要回答的问题 | 安全说明 |
| --- | --- |
| 谁能触及字节？同址改容后按哪笔请求归还？ | [Core、门面与测试夹具](core.md) |
| 标准 fitting 布局交回来后，谁保有真正的请求与活票？ | [标准分配器桥](interop.md#SAFE-INTEROP) |
| 退出作用域、空页或根归还前，谁还持有原始指针？ | [来源、目录、Arena、Buddy、Slab](engines.md) |
| 哪些页已确认可写、隔离或失权？ | [VM 与 NUMA](vm-numa.md) |
| 按什么找回分配端点？什么时候可以重用地址？ | [分级、回退、分片](routes.md) |
| 何时能退款？哪些观测不是同一时刻？ | [预算、观测与统计](accounting.md) |
| 等待者何时能离栈？持锁是否保证端点稳定？ | [锁与同步包装](synchronization.md) |
| 谁能退出、解绑和排空缓存？ | [TLS、FLS 与缓存](contexts.md) |
| 移动、拼接或中断时谁负责剩余值？ | [线性序列、链表与堆](sequence.md) |
| 何时销毁值、何时归还控制块？ | [Box、Cow、Rc 与 Arc](owners.md) |
| 区间覆盖的原件、残片和待析构值在何时交接？ | [事务边界](ordered.md#SAFE-RANGEMAP) |
| 跳过一段树范围后能否唯一地产生引用？ | [B 树与 B+ 树](ordered.md) |
| 哪些完整组可以加载，谁能授权专用指令？ | [SIMD 探测、切片与静态表](simd.md#SAFE-SIMD) |
| 重哈希时，第一次搬走旧值前还会不会调用用户代码？ | [Swiss 与 Chained](hash.md) |
| 有序条目与目录两张票谁先准备、第二张拒绝时期待什么？ | [IndexMap 与 IndexSet](indexmap.md#SAFE-INDEXMAP) |
| 拥有者的归还票与值放在同一块时，谁能安全续签？ | [ThinVec](thinvec.md#SAFE-THINVEC) |
| 搜索途中预算耗尽是否泄漏部分捕获？| [Regex 的资源、优先级及提交边界](regex.md#SAFE-REGEX) |
| 稠密位序列能使用余量中的哪些位、最终按什么归还？ | [BitVec 的整字授权与尾位](bitvec.md#SAFE-BITVEC) |
| 槽位重用时旧键是否复活，容量是否改变还票请求？ | [直接 SlotMap](slotmap.md#SAFE-SLOTMAP) |
| 有序森林的挂接、提升和析构如何保留结构一致性？ | [IndexTree](indextree.md#SAFE-INDEXTREE) |
| 自环如何只退一份权值，遍历何时可以只记槽位置？ | [Graph 的两个角色与冻结遍历](graph.md#SAFE-GRAPH) |

[审查模板与逐位置索引](review.md)列出可复核入口。`SAFE-*` 是审查责任的地址，不是“证明已通过”的标签。除非指明实测，正文按源码解释；测试链接表示可查的场景，不代表当前配置已跑过。工具、内嵌模型、平台原生证据不能相互替代。

**仍需专项复核**：[B+ 范围跳步](ordered.md#SAFE-BPLUS)的物理边界、[LIFO 门控候选](synchronization.md#SAFE-LOCK)的来源边界须按实现复核；旧表示缺少证明并非已证实的 UB。不可依赖异步强杀后的清理、析构一定运行、整个观测树原子一致或归还等同物理回收。[未决清单](../governance/open-issues.md)保留这些限制及验收责任。
