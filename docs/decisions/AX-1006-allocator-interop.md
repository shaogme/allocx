# AX-1006：标准分配器互操作保留完整活块记录

**Proposed，候选实现；未获维护者签收。** 依赖当前 [AX-1005 候选](AX-1005-live-grants.md) 的活票实现，但不替它签收、不改 Core 的 C1–C11，不增加第二套释放协议。若 AX-1005 被重订，须一起重审票的携带方式。

## 要交付什么

Rust 1.100.0 已稳定运行时 [Allocator](https://doc.rust-lang.org/core/alloc/trait.Allocator.html) 与部分 [Vec/Box 入口](https://blog.rust-lang.org/2026/11/12/Rust-1.100.0/)；[GlobalAlloc](https://doc.rust-lang.org/core/alloc/trait.GlobalAlloc.html) 是另一条原布局接口。新增只依赖 Core 的 `allocx-interop` 和可选门面 `interop`，不选用标准全局堆、不引入 `std`/`alloc` 和新 MSRV。

- 以 `FromAllocator` 或 `FromGlobalAlloc` 显式借用外部分配器。允许只签发；启用 `Release` 需要由拥有该边界的人核实归还不分配（标准 trait 单独不给这个承诺）。保留原布局、端点和来源。两种导入现均使用 allocate-copy-release 的完整映射，未宣称原生 realloc 或原地。
- 以 `StdOps` 认证整个端点（包括锁、回调和失败路径均不展开），用 `LocalStdBridge<E,N>` 的有限槽持有原票；同根的 `StdView` 可交给稳定的 Rust Allocator 消费者。默认 exact；显式 bounded 可公布整段经批准的余量。只支持局部访问，不能跨线程兑付同一根。
- 标准客户填入 fitting，不等于归还依据。如请求 17/8，公布长度 24，标准 deallocate(24/8) 合法，仍须按 AX 的原 17/8 和真实授权 24 结算。保留票的同时保留完整 Domain、Quota 和实际后端路由。桥的线性查找与 O(N) 调用方元数据为显式成本；没有隐藏堆。
- 标准 Regrow 按客户提供的 fitting 前缀搬迁。对外成功后的新记录复用原槽；普通失败报告不变，既不重复探测也不漏掉旧票。零大小仅在桥外表示，无客户块或收费。

## 否决与后续

禁止从地址、物理桶长、原始指针加适配布局或仅用 `ExactOnly` 构造新活票；禁用对任意 `Release` 的 blanket 标准实现。全局注册、进程启动/退出及重入、共享桥、无表 exact 所有权编码、内嵌块头、原生前缀改容和零拷贝容器互转均不在本候选。若续做，单独建立所需的 provenances、错误与平台证据，不从狭义接口支持推导全局兼容。

[实现状态](../status/allocx-interop.md)列出可达的 API 和证据，[安全论证](../safety/interop.md#SAFE-INTEROP)说明准入、票与换代。工作区和现行规范不变。
