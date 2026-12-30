# Core：字节请求、操作能力与失败恢复

分配器交付字节，容器负责值。公共安全义务只在 [Core 包内](../../crates/allocx-core/src/invariants.md#C1) 定义。
应用接口时还要看对应方法的 `# Safety`；[Core 状态表](../status/allocx-core.md) 和
[Testkit 状态表](../status/allocx-testkit.md) 分别列生产接口与测试替身。

> 迁移提示：[AX-1004](../decisions/AX-1004-typed-prefix.md) 尚未采用。此分支已用 `typed::Prefix` 取代下文所述的独立 `InitGuard`，调用前请核对[实现状态](../status/allocx-core.md)。[AX-1005 候选](../decisions/AX-1005-live-grants.md) 增加显式授权、单票 RawBuffer，以及布局有效但超过调用方上限的独立错误；它们不表示下列条款已获修订。

> **本分支实现，不是规范切换：** 历史条款中的 `Zeroed` 是原接口名称；该 trait 已移除。本分支在 `Allocate::try_allocate_zeroed(goal)` 上保证整段实际授权为零，现行条款描述的请求内保证是其子集。 详见 [AX-1009](../decisions/AX-1009-core-issuance.md) 和[组件状态](../status/allocx-core.md)。

<a id="CORE-REQUEST"></a>
## 请求以字节为单位

边界是一个有效的 `Layout` 经 `AllocRequest::try_new` 验证后的结果，见 [C1](../../crates/allocx-core/src/invariants.md#C1)。
零字节返回 `ZeroSize`，零容量、零大小元素及其逻辑个数由有类型的一侧处理。
后端不支持某种有效布局时可拒绝，不得降低对齐或缩短请求。后端预留的多余字节不增加调用者的访问范围。
容量无法表示与分配器拒绝是两类结果：前者用 `ReserveError::CapacityOverflow`，后者以 `Alloc` 保留原始摘要。

<a id="CORE-ERROR"></a>
## 有限错误摘要

同一操作可能沿多条路径失败。`later.with_prior(earlier)` 按时间保留最早和最终原因，
合并类别位，饱和累计次数；超过两个原因、计数溢出或输入已经截断时标记截断。
`kind()` 表示末因，不能靠它重建完整路径或单独决定重试。

| 类别 | 应区分的情形 |
| --- | --- |
| `Exhausted` / `UnsupportedLayout` | 当前资源不够 / 布局不在支持域 |
| `QuotaExceeded` / `MetadataExhausted` | 显式策略拒绝 / 记账或索引等必需资源耗尽 |
| `WouldBlock` / `CorruptState` | 非阻塞尝试未改变分配状态 / 检测到内部不一致，不能当普通耗尽重试 |
| `Backend` | 无更具体分类的后端失败；同时携带命名空间与有限数值码 |

错误分类须允许扩展，格式化文本和数值表示都不是 ABI。后端不得将指针或秘密编码进诊断码。
错误类型本身不承诺全操作回滚；逐操作核对 [C4](../../crates/allocx-core/src/invariants.md#C4)
及调用者保有的资源。状态损坏可停止新准入、隔离无法安全回收的存储，不得藉此跳过有效活块的安全处理。

<a id="CORE-CAPABILITY"></a>
## 只要求操作用到的能力

`Allocate` 允许安全发出请求，成功只得到原始存储，见 [C2](../../crates/allocx-core/src/invariants.md#C2)、
[C3](../../crates/allocx-core/src/invariants.md#C3) 和 [C7](../../crates/allocx-core/src/invariants.md#C7)。
`Zeroed` 只保证请求内的零字节。需要逐块归还或通用改容才要求 `Release`；
它不隐含原地改容、独占维护、可观测性、并发或全域重置。

`Allocate` 和 `Release` 不要求 `Clone`、`Default`、`Send` 或 `Sync`。
转发能力时，外层必须保有实现该能力所需的访问权。共享借用不能凭空取得独占维护权；
`Send` 与 `Sync` 分别核验，支持并发时另见 [C10](../../crates/allocx-core/src/invariants.md#C10)。
实现者不能把普通安全 trait 的语义承诺、观测结果或预算许可当作裸指针操作的前提。

<a id="CORE-RESIZE"></a>
## 统一改容不是一次试探

按 [C8](../../crates/allocx-core/src/invariants.md#C8) 区分三条路径：

1. `Release::try_resize` 是完整操作。包装器在调用内层前判定路由、账务和映射是否兼容。
   转发完整操作后，不能把其 `UnsupportedLayout` 当作内部快路未命中而重新分配。
2. `try_resize_via_allocate_copy_release` 通过当前接收者完成替换。先验证映射，再分配不相交的新块，
   完成全部复制后才归还旧块。它不递归调用统一入口。要退回此路径，必须在改变原所有权之前决定。
   原地重排不能实现同时映射时，不得用逐段覆盖改变结果。
3. `InPlaceResize` 是独立能力，只保留新旧范围相交的已初始化前缀，成功不换地址或来源。
   它不表达环形重排，也不保证增长成功。

外层必须把内层已返回的完整失败摘要原样传出。调用显式替换路径时，不为描述映射另行申请元数据。
`ResizeRange` 只描述字节。源集合、目标集合各自检查非空段互斥；跨集合可以重叠，
空段的起点也不能超过相应末端。`validate_resize_ranges` 只证明算术与区间关系。
改容后不得从未映射区读取已初始化值。值的完整表示、对齐、遗漏值处理及提交后当前请求见
[包内移动规则](../../crates/allocx-core/src/invariants.md#moving-initialized-values) 和
[端点规则](domain.md#DOMAIN-ENDPOINT)。

<a id="CORE-OWNERSHIP"></a>
## 存储、初始化前缀与借用分开交接

| 主体 | 接管的责任 | 交接边界 |
| --- | --- | --- |
| `BlockGuard` | 借用分配端点，持有一块存储 | 消耗为裸部件才移交归还义务，不连同端点一起转移 |
| `RawBuffer` | 句柄、容量和实际存在的块 | 转交给它的不是元素析构责任；改容时由上层描述全部活值 |
| `InitGuard` | 已写入的逻辑前缀 | 满时退回值；`disarm` 移交前缀，存储仍由原 owner 管理 |

容量相同的环形操作即使返回成功也不改变布局。例如容量 8、起点 6、长度 4，
仍按槽 6、7、0、1 解释，调用者不能直接把起点写成 0。清理过程中用户析构发生 panic，
不能按普通分配错误声称全部回滚或余项全部销毁。详细前提见
[包内存储边界](../../crates/allocx-core/src/invariants.md#separating-storage-from-its-contents)。

<a id="CORE-RECOVERY"></a>
## 可恢复不等于所有输入都返还

选择接口时按下表确定 `Err` 后谁持有什么。普通错误不包括用户比较、复制、迭代或析构触发的 panic。

| 操作 | 普通失败时调用者仍能取回的内容 |
| --- | --- |
| `TryClone` / `TryCloneIn` | 源仍可用，不留下额外 owner；显式目标句柄可被消耗。成功的复制可共享存储，仍须保持适用的相等、顺序与哈希语义 |
| `TryMapIn` | 目标外层一次规划并预留，先失败不调用回调；之后按源逻辑序每项调用一次，任意目标元素类型；`MapBuildError::Element { index, cause }` 保留失败位置和原因并清理已建目标，目标句柄可消费。不是克隆、不承诺回滚回调副作用。 |
| `TryDefaultIn` / `TryDefault` | 已有 NewIn 的空构造以 Infallible 表示无可返回错误；Box/Rc/Arc 默认载荷构造失败交回已构造的 T、原 A 与 ReserveError。未要求 AllocatorAware；仅在所选 A: Default 时提供默认句柄入口。 |
| `TryNewIn` / `TryFromBorrowedIn` | 单值构造返原值和句柄；借入构造不改借入源并返句柄 |
| `TryWithCapacityIn` / `TryReserve` | 前者可消耗新句柄；后者保留已有内容和容量。容量按元素计，字符串按字节计 |
| 单项 push / 按位置 insert | 拒绝项仍归调用者；区分位置非法与预留失败 |
| `TryExtend` | 已提交前缀留在原容器，替换也算提交；返失败项，借入的迭代器位于其后，首个 `None` 停止 |
| `TryFromIterIn` | 通过 `RecoverBuild` 取回含句柄的部分容器、失败项和剩余迭代器。仅首次取项前预留失败可没有失败项 |
| `TryDowngrade` / `TryUpgrade` | 溢出不产生新票；升级时过期为 `Ok(None)`，不是溢出 |

`_in` 使用提供的句柄；只有明确请求默认构造且类型满足约束时才用该类型的默认实例。
`ViaClone` 明确选择标准复制策略，错误类型为空不代表不会 panic。

<a id="CORE-TRIM"></a>
## 归还给谁，就在哪一层计完成量

`release` 结束客户的块所有权，依据 [C5](../../crates/allocx-core/src/invariants.md#C5)、
[C6](../../crates/allocx-core/src/invariants.md#C6)；它不报告物理回收。
`Trim` 按 [C9](../../crates/allocx-core/src/invariants.md#C9) 在独占访问下工作：
零目标不做事，成功可不足目标，按交给下一来源的字节与归还次数报告。
失败用 `TrimError` 分别交代已完成量和停止原因，不能把已完成量冲回。
[来源维护](source.md#SOURCE-MAINTENANCE) 不由此自动触发，也不能据此推断 RSS。

<a id="CORE-CONFORMANCE"></a>
## 可重复验证的边界

合规检查须区分声明支持的布局与某次能否拿到资源。使用干净实例，保存种子、操作数、
活块和布局边界，把实际检查、跳过和失败分列。跳过不是通过。
各可选能力只在具有该能力的实例上验证。替身能重放某条失败路径，不保证被包装端点的
优化入口也走了同一路径；记录时须说明测到的是完整转发还是默认替换。
测试工具及其宿主资源不能成为生产分配路径的前提。

| 复核对象 | 不得被单次成功替代的检查 |
| --- | --- |
| 申请与归还 | 对齐边界、同时活块、句柄移动、资源耗尽与重复归还周期。注入转发前失败后，再核旧内容和所有权 |
| 改容 | 默认替换和覆盖分别验证。覆盖增长、收缩、对齐变化、空段和多段映射；同址路径还需检验跨段覆盖次序。只读应保留的已初始化部分 |
| 可选能力 | 原地路径核地址与前缀；回收核活块与失败已完成量；观察核实际提供的字段和溢出，不把未知计为实测 |
| 追踪 | 预先留出有界事件区，空间用尽停止并标记，不改变归还语义。一次统一改容记一个操作，不据事件号或段数重建指针 |
