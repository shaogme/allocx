# 标准分配器桥：在同一根兑付一张活票

<a id="SAFE-INTEROP"></a>
## AX-1006 候选的审查边界

[Core C1–C11](../../crates/allocx-core/src/invariants.md#C1)、[完整域](../spec/domain.md#DOMAIN-ENDPOINT) 和 [AX-1006](../decisions/AX-1006-allocator-interop.md) 并读。这是候选的安全论证，不给任意端点无条件导出资格。

1. **导入。** `FromAllocator` 对 Rust `Allocator` 的成功结果取原始指针及元数据长度，不制造已初始化切片；发放的授权为返回长度和 ceiling 的较小者。标准零签发直接调用相同实例的 `allocate_zeroed`，其私有返回切片 h 可能已全零；即使 h 大于 c，allocx 也只签发 min(h,c)，不从受限票越界写零。legacy 直调指定静态 `GlobalAlloc`，普通及零请求分别调用 `alloc` 和 `alloc_zeroed`，都只交付实际请求。配对归还都消费当前真票，传原 Layout；无外部 C6 证明时没有 Release。示例不把 System 或 Global 的类型名当证明：实现或运行环境可能在归还中建立 TLS 等内部元数据。功能证据使用预置存储与可审查的归还路径。采用 Core 默认替换，复制的源可以在旧授权中，目的必须在新请求内，不转译任意映射为原生 realloc。标准的拒绝不冒充耗尽。
2. **导出。** `StdOps::certify` 的调用者保证完整路径不可展开，覆盖合法请求和拒绝分支。仅有 Release 不够：Core 允许申请和改容尚未提交时展开。实际 std 分配器值 `StdView` 只借根，没有端点析构；根不暴露可替换内层的共享接口。局部借用与每槽 `RefCell` 不引入线程同步承诺。只比较地址定位保留的真票，不从整数创建指针。归还/改容的 unsafe 调用者仍须提交同一根、同一代有效基址、相同的对齐和 fitting 布局；内部查询不能替代这一责任。
3. **换代。** 普通和零签发都先占槽再申请；零签发通过完整端点一次，直接登记已全零的活票，不再补写一次。checkout 摘除旧地址的可见记录，保留原槽及唯一 T；槽借用不跨端点调用。改容调用完整外层一次；若失败，按原槽归还未改动的票；若成功且是 grow_zeroed，才清新视图的 `f..g'`，最后登记新票。同址仍需新视图。归还不以外部 fitting 改写分片归属、请求字节或 E，完成只按预留槽，不按旧地址清除。合法调用不会找不到记录，未见录的 deallocate 不属于有效 unsafe 前提，不能当成地址诊断接口。
4. **零和析构。** 标准零字节使用布局对应的对齐空表示，不占槽；不会被当成普通请求。没有字节不意味着不析构 ZST 元素。根不回收遗忘的客户；显式解绑只在没有活票和在途操作时成功，失败原样返回。桥只负责字节，不替 Box/Vec 析构值。
5. **剩余风险。** 尚未实现共享表、全局启动/退出、源级 usable-size、对外无表恢复或内联头。固定表额外元数据要由调用者预估；O(N) 查找不能代替实时性证据。不能用标准 API 稳定性代替 MSRV、平台运行、实际无堆链接或故障测试。

源码：[导入](../../crates/allocx-interop/src/import.rs)、[导出](../../crates/allocx-interop/src/export.rs)、[槽位](../../crates/allocx-interop/src/tickets.rs)、[正反例](../../crates/allocx-interop/tests/interop.rs)。
