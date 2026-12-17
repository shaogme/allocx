# AX-1004：存储和已初始化前缀一起移交

**Proposed，待维护者裁决。** 这里记录已实现的候选方案，不代替批准。现行
[CORE-OWNERSHIP](../spec/core.md#CORE-OWNERSHIP) 仍描述旧版 InitGuard；
[状态表](../status/allocx-core.md) 记录此分支已删除该入口。合入破坏性变更前，
请维护者确认迁移可接受并按[治理流程](../governance/README.md)同步切换。
本提案不改 C1–C11、分配端点或环形存储的义务。

## 为什么不再交接一个整数

旧式独立 guard 的计数不能证明与接收者的指针、容量、端点对应。
若解除 guard 后到写入容器长度之间新增一次可失败回调，已写前缀可能无人清理；
过早发布两份长度又可能导致重复析构。这个反例说明维护风险，不是说旧版已经发生 UB。
单给 guard 增加生命周期只解决寿命；把所有容器的多段活值编码放入 Core 则扩大证明面。

## 拟替换条款中的第三行

保留 BlockGuard、RawBuffer、环形同容量及展开限制。以以下责任取代 InitGuard：

- `typed::Prefix<T,A>` 同时持有存储和唯一的已初始化前缀。不接收外来指针、
  长度或借用槽。写完才发布、先退休再析构，满载保留输入。改容保存整个前缀；
  失败保留旧请求和内容，成功即使原址也以新请求为准。
- `into_remainder` 移交整块及所有活值；`take_tail` 仅借块并接管指定后缀，
  遗忘时父前缀无需修复。两种游标均从前向后清理未消费项；
  本体从后向前清理。单次展开不得重试已退休项，不保证处理全部余项。
- 两侧预留完成后交换值，不交换块。下标、容量和表示范围不合法时，底层操作拒绝，
  两侧均未修改。增长策略由容器选择；Core 提供可复用的纯计算，不给非序列客户改变默认授权。

## 破坏面与迁移

持有分配器的调用者在申请前改用 `Prefix::try_with_capacity_recovering_allocator`，
按次调用 `try_push_reserved`，直接移动 owner 或消费游标。见
[独立 no_std 示例](../../tests/core-raw-contract/src/lib.rs)。
栈槽与借用存储不匹配本接口，必须继续由其实际 owner 跟踪和清理，不能伪造分配域或
通过类型转换接入。本次不提供兼容别名。

Box、Vec、Drain、IntoIter 不再显式实现 Drop，由字段清理；
依赖显式 Drop bound 的下游须移除该 bound。原有元素与端点的线程界限保留。
不承诺布局或 ABI。不得直接替换共享票、环形队列、散列表、逐字段移动的树节点。
评审请同时检查 [Core](../safety/core.md#SAFE-CORE)、
[Box](../safety/owners.md#SAFE-BOX) 与 [Vec](../safety/sequence.md#SAFE-VEC)。
